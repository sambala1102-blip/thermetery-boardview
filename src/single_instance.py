# SPDX-License-Identifier: LGPL-3.0-or-later
# Copyright (C) 2026 Thermetery Technology LLC

"""
One viewer window per user: later launches hand their files to it.

When a board is double-clicked in Explorer, Windows starts a new process
(`ThermeteryBoardviewer.exe "<file>"`). With this module the new process
checks whether a viewer is already running for the same user and, if so,
sends it the file path over a named pipe and exits; the running viewer
opens the file in a new tab and raises its window.

How the election works: every process first tries to create the listening
pipe. On Windows `multiprocessing.connection` creates it with
FILE_FLAG_FIRST_PIPE_INSTANCE, so exactly one process can succeed -- that
one is the primary. Everyone else fails to listen, connects as a client,
forwards its paths and quits. A short retry loop covers the race where the
primary has not finished creating the pipe yet (several files opened at
once start several processes at the same moment).

Messages are JSON bytes (never pickle), capped in size, and the pipe is
named per user and protected by an HMAC handshake. If the pipe cannot be
used at all, `claim()` reports "primary without a listener" and the viewer
simply runs as a normal standalone window.

The feature is only enabled on Windows (and can be switched off with the
`BOARDVIEW_SINGLE_INSTANCE=0` environment variable); the class itself is
platform independent so it can be tested with a Unix socket.
"""

import getpass
import hashlib
import json
import os
import queue
import sys
import threading
import time
from multiprocessing import AuthenticationError
from multiprocessing.connection import Client, Listener
from typing import List, Optional

_PROTOCOL = 1
_MAX_MESSAGE_BYTES = 64 * 1024
_MAX_PATHS = 64
_ACK = b"ok"
# Private wake-up token for close(); see SingleInstance.close().
_STOP = b"__thermetery_boardviewer_stop__"


def enabled() -> bool:
    """Single-window mode is on for Windows unless explicitly disabled."""
    if sys.platform != "win32":
        return False
    return os.environ.get("BOARDVIEW_SINGLE_INSTANCE", "1").strip() != "0"


def encode_message(paths: List[str]) -> bytes:
    return json.dumps({"v": _PROTOCOL, "open": list(paths)}).encode("utf-8")


def decode_message(data: bytes) -> Optional[List[str]]:
    """Paths from a message, or None when it is malformed. An empty list
    is valid and means "just bring the window to the front"."""
    try:
        obj = json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return None
    if not isinstance(obj, dict) or obj.get("v") != _PROTOCOL:
        return None
    items = obj.get("open")
    if not isinstance(items, list) or len(items) > _MAX_PATHS:
        return None
    out: List[str] = []
    for item in items:
        if (not isinstance(item, str) or not item or "\0" in item
                or len(item) > 32767):
            return None
        out.append(item)
    return out


def allow_foreground_window() -> None:
    """Let the already-running viewer take the foreground. Windows only
    lets the process that currently owns input (here: the one just
    launched from Explorer) hand that right to another process."""
    if sys.platform != "win32":
        return
    try:
        import ctypes
        from ctypes import wintypes
        asfw_any = wintypes.DWORD(0xFFFFFFFF)
        ctypes.windll.user32.AllowSetForegroundWindow(asfw_any)
    except Exception:
        pass


class SingleInstance:
    """Primary/secondary election plus the primary's receive queue."""

    def __init__(self, address, family: Optional[str], authkey: bytes):
        self.address = address
        self.family = family
        self.authkey = authkey
        self._listener = None
        self._thread: Optional[threading.Thread] = None
        self._queue: "queue.Queue[List[str]]" = queue.Queue()
        self._closed = threading.Event()

    @classmethod
    def for_current_user(cls) -> "SingleInstance":
        """Pipe name and key derived from the Windows user name, so two
        users on the same machine never talk to each other's viewer."""
        try:
            user = getpass.getuser()
        except Exception:
            user = "user"
        tag = hashlib.sha256(
            ("thermetery-boardview:" + user).encode("utf-8")).hexdigest()
        return cls(r"\\.\pipe\ThermeteryBoardviewer-" + tag[:24], "AF_PIPE",
                   bytes.fromhex(tag[24:56]))

    # ---- election ----

    def claim(self, paths: List[str], *, attempts: int = 25,
              delay: float = 0.12) -> bool:
        """Try to become the primary.

        True  -> keep running (we are the primary, or the pipe is unusable
                 and we run standalone; `active` tells which).
        False -> an existing viewer accepted `paths`; the caller must exit.
        """
        for _ in range(attempts):
            try:
                self._listener = Listener(self.address, family=self.family,
                                          authkey=self.authkey)
            except OSError:
                self._listener = None      # someone else owns the pipe
            else:
                self._thread = threading.Thread(
                    target=self._serve, name="single-instance", daemon=True)
                self._thread.start()
                return True
            if self._forward_with_timeout(paths):
                return False
            time.sleep(delay)
        return True        # nothing worked: behave like a normal launch

    @property
    def active(self) -> bool:
        """True when this process is listening for other launches."""
        return self._listener is not None and not self._closed.is_set()

    def _forward_with_timeout(self, paths: List[str],
                              timeout: float = 8.0) -> bool:
        """`_forward` with an upper bound. The connection handshake has no
        timeout of its own, so a pipe owner that is alive but not serving
        it would otherwise hang this launch forever with no window."""
        result: List[bool] = []

        def run() -> None:
            result.append(self._forward(paths))

        worker = threading.Thread(target=run, name="single-instance-send",
                                  daemon=True)
        worker.start()
        worker.join(timeout)
        return bool(result and result[0])

    def _forward(self, paths: List[str]) -> bool:
        allow_foreground_window()
        try:
            conn = Client(self.address, family=self.family,
                          authkey=self.authkey)
        except (OSError, EOFError, AuthenticationError):
            return False
        try:
            with conn:
                conn.send_bytes(encode_message(paths))
                if conn.poll(5.0):
                    return conn.recv_bytes(len(_ACK) + 16) == _ACK
        except (OSError, EOFError, ValueError):
            pass
        return False

    # ---- primary side ----

    def _serve(self) -> None:
        listener = self._listener
        if listener is None:
            return
        while not self._closed.is_set():
            try:
                conn = listener.accept()
            except AuthenticationError:
                continue
            except Exception:
                if self._closed.is_set():
                    return
                time.sleep(0.05)       # avoid a hot loop on a broken pipe
                continue
            try:
                with conn:
                    if conn.poll(5.0):
                        data = conn.recv_bytes(_MAX_MESSAGE_BYTES)
                        # The wake-up token only counts while we are really
                        # closing; otherwise it is treated like any other
                        # malformed message (no ack, never queued).
                        if data == _STOP and self._closed.is_set():
                            return
                        paths = decode_message(data)
                        if paths is not None:
                            self._queue.put(paths)
                            conn.send_bytes(_ACK)
            except Exception:
                pass

    def poll(self) -> Optional[List[str]]:
        """Paths received since the last call (all messages merged, in
        arrival order), or None when nothing arrived. An empty list means
        a launch with no file: raise the window only."""
        got = False
        merged: List[str] = []
        while True:
            try:
                merged.extend(self._queue.get_nowait())
                got = True
            except queue.Empty:
                break
        return merged if got else None

    def close(self) -> None:
        """Stop listening and release the endpoint (idempotent). Called
        first thing when the viewer shuts down so a launch that happens
        during exit becomes the new primary instead of handing its file to
        a window that is closing.

        On Windows, closing a named-pipe listener from another thread does
        not reliably interrupt a pending accept(), so a thread that is
        still blocked there would keep the pipe name alive. We therefore
        connect to our own endpoint and send a private stop token to wake
        the accept loop, then wait briefly for the thread to leave before
        closing the listener."""
        self._closed.set()
        listener, self._listener = self._listener, None
        thread = self._thread

        waker = None
        if listener is not None and thread is not None and thread.is_alive():
            def _wake() -> None:
                try:
                    with Client(self.address, family=self.family,
                                authkey=self.authkey) as conn:
                        conn.send_bytes(_STOP)
                except (OSError, EOFError, AuthenticationError):
                    pass
            # Daemon thread: a busy/stalled serve loop can never block
            # shutdown on this connect.
            waker = threading.Thread(target=_wake, daemon=True)
            waker.start()
            waker.join(timeout=1.0)
        if thread is not None and thread is not threading.current_thread():
            thread.join(timeout=3.0)

        if listener is not None:
            try:
                listener.close()
            except Exception:
                pass
