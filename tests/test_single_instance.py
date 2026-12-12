"""One-window-per-user: election, forwarding and message validation.

Runs the real `SingleInstance` over a real local endpoint: a named pipe on
Windows, a Unix socket elsewhere. The election/forwarding code is identical
on both; only the address and family differ.
"""

import json
import os
import shutil
import sys
import tempfile
import threading
import unittest
import uuid
from multiprocessing.connection import Client
from unittest import mock

from src import single_instance
from src.single_instance import SingleInstance, decode_message, encode_message

KEY = b"0123456789abcdef"


def _endpoint(tmp_dir):
    if sys.platform == "win32":
        return r"\\.\pipe\boardview-test-" + uuid.uuid4().hex, "AF_PIPE"
    return os.path.join(tmp_dir, "bv.sock"), "AF_UNIX"


class _Base(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.mkdtemp(prefix="bv")
        self.address, self.family = _endpoint(self._tmp)
        self._made = []

    def tearDown(self):
        for inst in self._made:
            inst.close()
        shutil.rmtree(self._tmp, ignore_errors=True)

    def make(self, key=KEY):
        inst = SingleInstance(self.address, self.family, key)
        self._made.append(inst)
        return inst

    def wait_for(self, inst, timeout=5.0):
        """poll() until something arrives (the receive thread is async)."""
        got = []
        done = threading.Event()

        def run():
            end = threading.Event()
            for _ in range(int(timeout / 0.02)):
                paths = inst.poll()
                if paths is not None:
                    got.extend(paths)
                    done.set()
                    return
                end.wait(0.02)

        run()
        return got if done.is_set() else None


class MessageTests(unittest.TestCase):
    def test_round_trip(self):
        paths = [r"C:\boards\a b.tvw", "/tmp/x.brd", "ünï.fz"]
        self.assertEqual(decode_message(encode_message(paths)), paths)

    def test_empty_list_is_a_valid_bring_to_front(self):
        self.assertEqual(decode_message(encode_message([])), [])

    def test_malformed_messages_are_rejected(self):
        bad = [
            b"", b"not json", b"\xff\xfe", b"[]", b"{}",
            json.dumps({"v": 2, "open": []}).encode(),          # wrong version
            json.dumps({"v": 1}).encode(),                       # no list
            json.dumps({"v": 1, "open": "a.tvw"}).encode(),      # not a list
            json.dumps({"v": 1, "open": [1]}).encode(),          # not a str
            json.dumps({"v": 1, "open": [""]}).encode(),         # empty path
            json.dumps({"v": 1, "open": ["a\0b"]}).encode(),     # NUL byte
            json.dumps({"v": 1, "open": ["x"] * 65}).encode(),   # too many
        ]
        for data in bad:
            self.assertIsNone(decode_message(data), data)

    def test_enabled_only_on_windows_and_can_be_switched_off(self):
        with mock.patch.object(single_instance.sys, "platform", "linux"):
            self.assertFalse(single_instance.enabled())
        with mock.patch.object(single_instance.sys, "platform", "win32"):
            with mock.patch.dict(os.environ, {}, clear=False):
                os.environ.pop("BOARDVIEW_SINGLE_INSTANCE", None)
                self.assertTrue(single_instance.enabled())
            with mock.patch.dict(os.environ,
                                 {"BOARDVIEW_SINGLE_INSTANCE": "0"}):
                self.assertFalse(single_instance.enabled())

    def test_pipe_name_and_key_are_per_user(self):
        with mock.patch.object(single_instance.getpass, "getuser",
                               return_value="alice"):
            a = SingleInstance.for_current_user()
        with mock.patch.object(single_instance.getpass, "getuser",
                               return_value="bob"):
            b = SingleInstance.for_current_user()
        self.assertNotEqual(a.address, b.address)
        self.assertNotEqual(a.authkey, b.authkey)
        self.assertTrue(a.address.startswith("\\\\.\\pipe\\"))
        self.assertEqual(a.family, "AF_PIPE")


class ElectionTests(_Base):
    def test_first_claim_becomes_primary(self):
        first = self.make()
        self.assertTrue(first.claim([]))
        self.assertTrue(first.active)
        self.assertIsNone(first.poll())

    def test_second_launch_forwards_paths_and_must_exit(self):
        primary = self.make()
        self.assertTrue(primary.claim([]))
        second = self.make()
        self.assertFalse(second.claim(["/boards/a.tvw", "/boards/b.fz"]))
        self.assertFalse(second.active)
        self.assertEqual(self.wait_for(primary),
                         ["/boards/a.tvw", "/boards/b.fz"])
        self.assertIsNone(primary.poll())          # consumed

    def test_launch_without_a_file_just_asks_to_raise_the_window(self):
        primary = self.make()
        primary.claim([])
        self.assertFalse(self.make().claim([]))
        self.assertEqual(self.wait_for(primary), [])

    def test_messages_arrive_in_order_and_merge(self):
        primary = self.make()
        primary.claim([])
        for name in ("1.tvw", "2.tvw", "3.tvw"):
            self.assertFalse(self.make().claim([name]))
        merged = []
        deadline = 0
        while len(merged) < 3 and deadline < 250:
            part = primary.poll()
            if part:
                merged.extend(part)
            deadline += 1
            threading.Event().wait(0.02)
        self.assertEqual(merged, ["1.tvw", "2.tvw", "3.tvw"])

    def test_many_simultaneous_launches_elect_exactly_one_primary(self):
        # "Select 5 files, press Enter": Windows starts 5 processes at the
        # same moment. One must win; the other four forward their file.
        n = 5
        instances = [self.make() for _ in range(n)]
        results = [None] * n
        barrier = threading.Barrier(n)

        def launch(i):
            barrier.wait()
            results[i] = instances[i].claim(
                [f"/boards/{i}.tvw"], attempts=100, delay=0.02)

        threads = [threading.Thread(target=launch, args=(i,))
                   for i in range(n)]
        for t in threads:
            t.start()
        for t in threads:
            t.join(30)
        self.assertEqual(results.count(True), 1, results)
        self.assertEqual(results.count(False), n - 1, results)
        primary = instances[results.index(True)]
        expected = {f"/boards/{i}.tvw" for i in range(n) if not results[i]}
        got = set()
        for _ in range(250):
            part = primary.poll()
            if part:
                got.update(part)
            if got == expected:
                break
            threading.Event().wait(0.02)
        self.assertEqual(got, expected)

    def test_after_the_primary_closes_the_next_launch_takes_over(self):
        first = self.make()
        first.claim([])
        first.close()
        self.assertFalse(first.active)
        second = self.make()
        self.assertTrue(second.claim(["/boards/new.tvw"]))
        self.assertTrue(second.active)

    def test_wrong_key_is_refused_and_falls_back_to_standalone(self):
        primary = self.make()
        primary.claim([])
        stranger = self.make(key=b"\x00" * 16)
        # Cannot listen (address taken) and cannot authenticate: it must
        # not hang and must not deliver anything; it just runs standalone.
        self.assertTrue(stranger.claim(["/boards/evil.tvw"],
                                       attempts=2, delay=0.01))
        self.assertFalse(stranger.active)
        threading.Event().wait(0.2)
        self.assertIsNone(primary.poll())

    def test_unresponsive_primary_does_not_hang_a_launch_forever(self):
        inst = self.make()
        started = threading.Event()

        def stuck(paths):
            started.set()
            threading.Event().wait(5)       # a handshake that never ends
            return True

        inst._forward = stuck
        self.assertFalse(inst._forward_with_timeout(["a.tvw"], timeout=0.2))
        self.assertTrue(started.is_set())

    def test_close_stops_the_accept_thread_before_returning(self):
        inst = self.make()
        inst.claim([])
        thread = inst._thread
        self.assertTrue(thread.is_alive())
        inst.close()
        self.assertFalse(thread.is_alive())
        # The wake-up token must never surface as a file to open.
        self.assertIsNone(inst.poll())

    def test_stop_token_is_ignored_unless_the_viewer_is_closing(self):
        primary = self.make()
        primary.claim([])
        try:
            with Client(self.address, family=self.family, authkey=KEY) as c:
                c.send_bytes(single_instance._STOP)
        except OSError:
            pass
        threading.Event().wait(0.3)
        self.assertTrue(primary._thread.is_alive())     # still serving
        self.assertIsNone(primary.poll())
        self.assertFalse(self.make().claim(["/boards/still-works.tvw"]))
        self.assertEqual(self.wait_for(primary), ["/boards/still-works.tvw"])

    def test_pipe_is_free_for_the_next_launch_right_after_close(self):
        first = self.make()
        first.claim([])
        first.close()
        second = self.make()
        self.assertTrue(second.claim([], attempts=1))
        self.assertTrue(second.active)

    def test_close_is_idempotent(self):
        inst = self.make()
        inst.claim([])
        inst.close()
        inst.close()


class RobustnessTests(_Base):
    def _raw(self):
        return Client(self.address, family=self.family, authkey=KEY)

    def test_garbage_and_oversized_messages_do_not_stop_the_server(self):
        primary = self.make()
        primary.claim([])
        with self._raw() as conn:
            conn.send_bytes(b"this is not json")
        try:
            with self._raw() as conn:
                conn.send_bytes(
                    b"x" * (single_instance._MAX_MESSAGE_BYTES + 100))
        except OSError:
            pass    # the server may hang up before we finish sending
        with self._raw() as conn:
            conn.send_bytes(json.dumps({"v": 1, "open": [1, 2]}).encode())
        threading.Event().wait(0.3)
        self.assertIsNone(primary.poll())               # nothing accepted
        # ... and a valid launch still gets through afterwards.
        self.assertFalse(self.make().claim(["/boards/ok.tvw"]))
        self.assertEqual(self.wait_for(primary), ["/boards/ok.tvw"])

    def test_silent_client_does_not_block_other_launches_forever(self):
        primary = self.make()
        primary.claim([])
        silent = self._raw()               # connects, never sends
        try:
            self.assertFalse(self.make().claim(["/boards/late.tvw"],
                                               attempts=400, delay=0.05))
            self.assertEqual(self.wait_for(primary, timeout=15),
                             ["/boards/late.tvw"])
        finally:
            silent.close()


if __name__ == "__main__":
    unittest.main()
