from pathlib import Path

path = Path("src/single_instance.py")
source = path.read_text(encoding="utf-8")
old = """        if listener is not None:
            try:
                listener.close()
            except Exception:
                pass
"""
new = """        if listener is not None:
            try:
                listener.close()
            except Exception:
                pass

        # On Windows, closing a named-pipe listener from another thread can
        # race with the server thread returning from accept().  Do not let a
        # new process attempt FILE_FLAG_FIRST_PIPE_INSTANCE until that thread
        # has had a chance to release its outstanding pipe instance.
        thread = self._thread
        if thread is not None and thread is not threading.current_thread():
            thread.join(timeout=2.0)
        self._thread = None
"""
if source.count(old) != 1:
    raise SystemExit("Expected close() block was not found exactly once; refusing to patch.")
path.write_text(source.replace(old, new), encoding="utf-8", newline="\n")
print("Applied single-instance listener shutdown patch.")
