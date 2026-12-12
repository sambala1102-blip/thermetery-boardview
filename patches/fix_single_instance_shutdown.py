#!/usr/bin/env python3
"""Apply the Windows single-instance shutdown fix to the packaged source tree.

The V1.0 source archive is kept intact on main. This small, explicit patch is
applied by the packaging workflow before the test suite and Windows build.
"""
from pathlib import Path
import sys

if len(sys.argv) != 2:
    raise SystemExit("Usage: fix_single_instance_shutdown.py SOURCE_ROOT")

root = Path(sys.argv[1])
target = root / "src" / "single_instance.py"
if not target.is_file():
    raise SystemExit(f"Missing expected source file: {target}")

source = target.read_text(encoding="utf-8")
old = '''    def close(self) -> None:
        """Stop listening (idempotent). Called first thing when the viewer
        shuts down so a launch that happens during exit becomes the new
        primary instead of handing its file to a window that is closing."""
        self._closed.set()
        listener, self._listener = self._listener, None
        if listener is not None:
            try:
                listener.close()
            except Exception:
                pass
'''
new = '''    def close(self) -> None:
        """Stop listening and wait for the accept thread to release the pipe.

        Closing a Windows named-pipe listener while its daemon thread is
        blocked in accept() can leave the pipe name busy briefly. A new
        process may then fail its immediate re-election. Wake the accept
        loop with an authenticated, harmless message and join it before
        releasing the listener handle.
        """
        if self._closed.is_set():
            return
        self._closed.set()
        listener = self._listener
        if listener is None:
            return

        thread = self._thread
        if thread is not None and thread.is_alive():
            def wake_listener() -> None:
                try:
                    with Client(self.address, family=self.family,
                                authkey=self.authkey) as conn:
                        conn.send_bytes(encode_message([]))
                        if conn.poll(1.0):
                            conn.recv_bytes(len(_ACK) + 16)
                except (OSError, EOFError, AuthenticationError, ValueError):
                    pass

            wake = threading.Thread(
                target=wake_listener, name="single-instance-shutdown",
                daemon=True)
            wake.start()
            wake.join(timeout=2.0)
            thread.join(timeout=2.0)

        # Fallback for a broken or unresponsive accept loop.
        if thread is not None and thread.is_alive():
            try:
                listener.close()
            except Exception:
                pass
            thread.join(timeout=2.0)

        try:
            listener.close()
        except Exception:
            pass
        self._listener = None
'''
if source.count(old) != 1:
    raise SystemExit("Expected close() implementation not found exactly once; refusing to patch.")
target.write_text(source.replace(old, new), encoding="utf-8")
print("Patched src/single_instance.py: wake accept(), join server thread, then release listener.")
