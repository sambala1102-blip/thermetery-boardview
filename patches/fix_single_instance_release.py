from pathlib import Path
import sys

root = Path(sys.argv[1])
target = root / "src" / "single_instance.py"
source = target.read_text(encoding="utf-8")

old_serve = '''                with conn:
                    if conn.poll(5.0):
                        paths = decode_message(
                            conn.recv_bytes(_MAX_MESSAGE_BYTES))
                        if paths is not None:
                            self._queue.put(paths)
                            conn.send_bytes(_ACK)
'''
new_serve = '''                with conn:
                    if conn.poll(5.0):
                        data = conn.recv_bytes(_MAX_MESSAGE_BYTES)
                        # Private control message used only to wake accept()
                        # during close(); it must never reach the UI queue.
                        if data == _STOP:
                            return
                        paths = decode_message(data)
                        if paths is not None:
                            self._queue.put(paths)
                            conn.send_bytes(_ACK)
'''
old_close = '''    def close(self) -> None:
        self._closed.set()
        listener, self._listener = self._listener, None
        if listener is not None:
            try:
                listener.close()
            except Exception:
                pass
'''
new_close = '''    def close(self) -> None:
        """Stop the accept loop and release the endpoint before returning."""
        self._closed.set()
        listener, self._listener = self._listener, None
        thread = self._thread

        # Closing a Windows named-pipe listener from another thread does not
        # reliably interrupt its pending accept immediately. Connect to our
        # own endpoint and send a private stop token so accept() wakes up.
        if listener is not None and thread is not None and thread.is_alive():
            try:
                with Client(self.address, family=self.family,
                            authkey=self.authkey) as conn:
                    conn.send_bytes(_STOP)
            except (OSError, EOFError, AuthenticationError):
                pass

        if thread is not None and thread is not threading.current_thread():
            # Give the accept loop time to consume the stop token and exit
            # before releasing the OS endpoint for the next process.
            thread.join(timeout=6.0)

        if listener is not None:
            try:
                listener.close()
            except Exception:
                pass
'''
if "_STOP = b" not in source:
    anchor = "_ACK = b\"ok\"\n"
    if anchor not in source:
        raise SystemExit("Cannot find ACK constant; source version differs.")
    source = source.replace(anchor, anchor + "_STOP = b\"__thermetery_boardviewer_stop__\"\n", 1)
if old_serve not in source:
    raise SystemExit("Cannot find _serve block; source version differs.")
# Source ZIP revisions may add bookkeeping to close(), so replace the
# method by its class-level boundary rather than matching one exact body.
import re

close_pattern = re.compile(
    r"(?ms)^    def close\(self\s*\)(?:\s*->[^:\n]+)?:\n.*?(?=^    def \w+\s*\(|^class \w+|\Z)"
)
match = close_pattern.search(source)
if not match:
    # Include a useful diagnostic rather than silently building with old code.
    signatures = re.findall(r"(?m)^    def \w+\([^\n]*", source)
    raise SystemExit("Cannot locate class-level close(self) method. Methods found: " + repr(signatures))
source = source[:match.start()] + new_close + "\n" + source[match.end():]
if old_serve not in source:
    raise SystemExit("Cannot find _serve block; source version differs.")
source = source.replace(old_serve, new_serve, 1)
compile(source, str(target), "exec")
target.write_text(source, encoding="utf-8", newline="\n")
print("PATCH_OK: single_instance.py close now wakes and joins the server thread")
