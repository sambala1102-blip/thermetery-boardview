// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Windows clipboard (CF_UNICODETEXT) through plain FFI; no extra crate.

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn GetClipboardData(fmt: u32) -> *mut c_void;
        fn SetClipboardData(fmt: u32, h: *mut c_void) -> *mut c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(h: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(h: *mut c_void) -> i32;
        fn GlobalSize(h: *mut c_void) -> usize;
        fn GlobalFree(h: *mut c_void) -> *mut c_void;
    }

    fn open() -> bool {
        for _ in 0..10 {
            // SAFETY: plain Win32 call, null owner window is allowed.
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    pub fn get() -> Option<String> {
        if !open() {
            return None;
        }
        let mut out = None;
        // SAFETY: the clipboard is open; the handle is locked while read and
        // never read beyond GlobalSize bytes.
        unsafe {
            let h = GetClipboardData(CF_UNICODETEXT);
            if !h.is_null() {
                let size = GlobalSize(h) / 2;
                let p = GlobalLock(h) as *const u16;
                if !p.is_null() {
                    let mut v: Vec<u16> = Vec::new();
                    for i in 0..size {
                        let c = *p.add(i);
                        if c == 0 {
                            break;
                        }
                        v.push(c);
                    }
                    out = Some(String::from_utf16_lossy(&v));
                    GlobalUnlock(h);
                }
            }
            CloseClipboard();
        }
        out
    }

    pub fn set(text: &str) {
        let mut w: Vec<u16> = Vec::with_capacity(text.len() + 2);
        let mut prev = '\0';
        for c in text.chars() {
            if c == '\n' && prev != '\r' {
                w.push(b'\r' as u16);
            }
            let mut b = [0u16; 2];
            w.extend_from_slice(c.encode_utf16(&mut b));
            prev = c;
        }
        w.push(0);
        if !open() {
            return;
        }
        // SAFETY: the allocation is filled before ownership passes to the
        // clipboard; on failure it is freed here.
        unsafe {
            EmptyClipboard();
            let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
            if !h.is_null() {
                let p = GlobalLock(h) as *mut u16;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                    GlobalUnlock(h);
                    if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                        GlobalFree(h);
                    }
                } else {
                    GlobalFree(h);
                }
            }
            CloseClipboard();
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::Mutex;
    static MEM: Mutex<String> = Mutex::new(String::new());
    pub fn get() -> Option<String> {
        MEM.lock().ok().map(|m| m.clone())
    }
    pub fn set(text: &str) {
        if let Ok(mut m) = MEM.lock() {
            *m = text.to_string();
        }
    }
}

pub fn get_text() -> Option<String> {
    imp::get()
}

pub fn set_text(text: &str) {
    imp::set(text)
}
