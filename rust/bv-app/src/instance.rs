// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! One running window: a second launch (a double-clicked board file) hands
//! its file to the first one and exits.
//!
//! A named mutex decides who is first; a named pipe carries the paths. The
//! first instance acknowledges only once its window thread has taken the
//! request, so if it is hung the newcomer gives up and opens its own window.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;

/// Set while a system dialog is up: the window is busy but not hung.
pub static IN_DIALOG: AtomicBool = AtomicBool::new(false);

/// A request from a later launch. An empty list only asks to be shown.
/// Sending on `taken` tells that launch it may exit.
pub struct OpenRequest {
    pub paths: Vec<PathBuf>,
    pub taken: Sender<()>,
}

pub enum Claim {
    /// This is the only instance; pass this to `serve`.
    First(Server),
    /// Another instance took the files: exit.
    HandedOver,
    /// Another one exists but did not answer: run on our own.
    Alone,
}

#[cfg(windows)]
pub use windows::{claim, serve, Server};

#[cfg(not(windows))]
pub struct Server;

#[cfg(not(windows))]
pub fn claim(_paths: &[PathBuf]) -> Claim {
    Claim::Alone
}

#[cfg(not(windows))]
pub fn serve(_server: Server, _deliver: impl Fn(OpenRequest) -> bool + Send + 'static) {}

#[cfg(windows)]
mod windows {
    use super::{Claim, OpenRequest, IN_DIALOG};
    use std::ffi::OsString;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    type Handle = isize;
    const INVALID: Handle = -1;
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const PIPE_ACCESS_DUPLEX: u32 = 3;
    const FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const REJECT_REMOTE_CLIENTS: u32 = 8;
    const UNLIMITED_INSTANCES: u32 = 255;
    /// Longest request in bytes; far more than any real set of paths.
    const MAX_REQUEST: usize = 256 * 1024;
    /// How long a newcomer waits before opening its own window.
    const PATIENCE: Duration = Duration::from_secs(5);
    const ACK: u8 = 0x06;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(attrs: *const u8, owner: i32, name: *const u16) -> Handle;
        fn CloseHandle(h: Handle) -> i32;
        fn GetLastError() -> u32;
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_size: u32,
            in_size: u32,
            timeout_ms: u32,
            attrs: *const u8,
        ) -> Handle;
        fn ConnectNamedPipe(pipe: Handle, overlapped: *const u8) -> i32;
        fn FlushFileBuffers(h: Handle) -> i32;
        fn GetNamedPipeServerProcessId(pipe: Handle, pid: *mut u32) -> i32;
        fn GetCurrentProcessId() -> u32;
        fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn AllowSetForegroundWindow(pid: u32) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// Pipe names are machine-wide, so they carry the logon session.
    fn pipe_name() -> String {
        let mut session = 0;
        // SAFETY: plain calls with a valid out pointer.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
        format!(r"\\.\pipe\thermetery-boardview-rs-{session}")
    }

    fn new_pipe(first: bool) -> Option<File> {
        let name = wide(&pipe_name());
        let mode = PIPE_ACCESS_DUPLEX | if first { FIRST_PIPE_INSTANCE } else { 0 };
        // SAFETY: `name` is NUL-terminated and outlives the call.
        let h = unsafe {
            CreateNamedPipeW(name.as_ptr(), mode, REJECT_REMOTE_CLIENTS, UNLIMITED_INSTANCES, 4096, 4096, 0, std::ptr::null())
        };
        // SAFETY: a fresh handle that nothing else owns.
        (h != INVALID).then(|| unsafe { File::from_raw_handle(h as *mut _) })
    }

    /// The listening end, created before the window so that launches made a
    /// moment later already find it. The mutex lives as long as the process.
    pub struct Server {
        pipe: Option<File>,
    }

    pub fn claim(paths: &[PathBuf]) -> Claim {
        let name = wide(r"Local\ThermeteryBoardviewRs");
        // SAFETY: `name` is NUL-terminated.
        let (mutex, error) = unsafe {
            let m = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            (m, GetLastError())
        };
        if mutex == 0 {
            return Claim::Alone;
        }
        if error != ERROR_ALREADY_EXISTS {
            return Claim::First(Server { pipe: new_pipe(true) });
        }
        if hand_over(paths) {
            return Claim::HandedOver;
        }
        // Do not keep the name taken: once the silent instance is gone, the
        // next launch must be able to become the first.
        // SAFETY: the handle came from CreateMutexW above.
        unsafe { CloseHandle(mutex) };
        Claim::Alone
    }

    fn encode(paths: &[PathBuf]) -> Vec<u8> {
        let mut body = Vec::new();
        for p in paths {
            for u in p.as_os_str().encode_wide().chain(Some(0)) {
                body.extend_from_slice(&u.to_le_bytes());
            }
        }
        let mut out = (body.len() as u32).to_le_bytes().to_vec();
        out.extend(body);
        out
    }

    fn decode(body: &[u8]) -> Vec<PathBuf> {
        let units: Vec<u16> = body.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        units.split(|&u| u == 0).filter(|s| !s.is_empty()).map(|s| PathBuf::from(OsString::from_wide(s))).collect()
    }

    /// True once the first instance has confirmed it took the request.
    fn hand_over(paths: &[PathBuf]) -> bool {
        let request = encode(paths);
        let name = pipe_name();
        let start = Instant::now();
        let (done, result) = mpsc::channel();
        // Pipe reads cannot time out, so they happen on a thread we can leave.
        std::thread::spawn(move || {
            while start.elapsed() < PATIENCE {
                // Missing or busy: it is still starting, or serving another.
                let Ok(mut pipe) = std::fs::OpenOptions::new().read(true).write(true).open(&name) else {
                    std::thread::sleep(Duration::from_millis(30));
                    continue;
                };
                let mut pid = 0;
                // SAFETY: a connected client handle and a valid out pointer.
                unsafe {
                    if GetNamedPipeServerProcessId(pipe.as_raw_handle() as Handle, &mut pid) != 0 {
                        AllowSetForegroundWindow(pid);
                    }
                }
                let mut ack = [0u8];
                let ok = pipe.write_all(&request).is_ok() && pipe.read_exact(&mut ack).is_ok() && ack[0] == ACK;
                let _ = done.send(ok);
                return;
            }
        });
        result.recv_timeout(PATIENCE).unwrap_or(false)
    }

    fn read_request(pipe: &mut File) -> Option<Vec<PathBuf>> {
        let mut len = [0u8; 4];
        pipe.read_exact(&mut len).ok()?;
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX_REQUEST {
            return None;
        }
        let mut body = vec![0u8; len];
        pipe.read_exact(&mut body).ok()?;
        Some(decode(&body))
    }

    /// Take requests on a background thread. `deliver` posts one to the
    /// window thread and returns false if that is no longer possible.
    pub fn serve(server: Server, deliver: impl Fn(OpenRequest) -> bool + Send + 'static) {
        let Some(mut pipe) = server.pipe else { return };
        std::thread::spawn(move || loop {
            let handle = pipe.as_raw_handle() as Handle;
            // SAFETY: a pipe server handle that we own; blocking call.
            let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED };
            // The next instance exists before this one is served.
            let next = new_pipe(false);
            if connected {
                if let Some(paths) = read_request(&mut pipe) {
                    let (taken, wait) = mpsc::channel();
                    if deliver(OpenRequest { paths, taken })
                        && (IN_DIALOG.load(Ordering::SeqCst) || wait.recv_timeout(Duration::from_secs(4)).is_ok())
                    {
                        let _ = pipe.write_all(&[ACK]);
                        // SAFETY: as above.
                        unsafe { FlushFileBuffers(handle) };
                    }
                }
            }
            match next {
                Some(n) => pipe = n,
                None => return,
            }
        });
    }
}
