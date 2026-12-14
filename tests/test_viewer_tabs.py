"""ViewerApp tab logic: open / dedupe / close / switch / forwarded files.

The handlers are plain methods, so they are called on a small fake `self`
(same approach as test_desktop_mirror); no display is needed.
"""

import os
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

from src import viewer
from src.tab_bar import TabModel
from src.viewer import ViewerApp, _path_key


class _Tab:
    _counter = 0

    def __init__(self, name, mode_log=None):
        _Tab._counter += 1
        self.tk_path = f".!boardtab{_Tab._counter}"
        self.name = name
        self.board_path = Path(name)
        self.path_key = _path_key(self.board_path)
        self.active = None
        self.raised = False
        self.shut = False
        self.log = mode_log if mode_log is not None else []
        self.canvas = SimpleNamespace(focus_set=lambda: self.log.append(
            ("focus", name)))

    def __str__(self):
        return self.tk_path

    def set_active(self, flag):
        self.active = flag

    def tkraise(self):
        self.raised = True

    def grid(self, *a, **k):
        self.log.append(("grid", self.name))

    def grid_remove(self):
        self.log.append(("grid_remove", self.name))

    def _push_menu_state(self):
        self.log.append(("menu", self.name))

    def shutdown(self):
        self.shut = True


class _HomeStub(_Tab, viewer.HomeTab):
    """A fake tab that passes isinstance(..., HomeTab)."""


class _Bar:
    """Real TabModel behind the TabBar API the app uses."""

    def __init__(self):
        self.model = TabModel()

    def keys(self):
        return self.model.keys

    def select_tab(self, key):
        self.model.select(key)

    def remove_tab(self, key):
        return self.model.remove(key)

    def step(self, delta):
        return self.model.step(delta)


class _App:
    """Fake ViewerApp wired to the real unbound methods under test."""

    select_tab = ViewerApp.select_tab
    close_tab = ViewerApp.close_tab
    _find_tab = ViewerApp._find_tab
    open_board_path = ViewerApp.open_board_path
    _close_current = ViewerApp._close_current
    _cycle_tab = ViewerApp._cycle_tab
    _begin_shutdown = ViewerApp._begin_shutdown
    _poll_single_instance = ViewerApp._poll_single_instance
    _open_forwarded = ViewerApp._open_forwarded
    _on_board_drop = ViewerApp._on_board_drop
    _on_tab_bar_select = ViewerApp._on_tab_bar_select
    _on_focus_in = ViewerApp._on_focus_in
    _refocus_current = ViewerApp._refocus_current
    _title_for = staticmethod(ViewerApp._title_for)
    BOARD_EXTS = ViewerApp.BOARD_EXTS

    def __init__(self, mode="raise"):
        self.current_tab = None
        self.tab_bar = _Bar()
        self._tab_switch_mode = mode
        self._single_instance = None
        self._poll_job = None
        self._opening = False
        self.titles = []
        self.quit_called = 0
        self.fronted = 0
        self.after_calls = []
        self.recent_rebuilds = 0

    def title(self, text):
        self.titles.append(text)

    home_shown = 0

    def _make_home(self):
        home = _Tab("Recent Files")
        home.__class__ = _HomeStub
        self.tab_bar.model.add(home, "Recent Files")
        return home

    def _show_home(self):
        self.home_shown += 1
        self.select_tab(self._make_home())

    def _quit_app(self):
        self.quit_called += 1

    def _bring_to_front(self):
        self.fronted += 1

    def after(self, ms, fn):
        self.after_calls.append((ms, fn))
        return "job"

    def after_cancel(self, job):
        self.cancelled = job

    def after_idle(self, fn):
        self.idle = getattr(self, "idle", []) + [fn]

    def _rebuild_recent_menu(self):
        self.recent_rebuilds += 1

    def _load_with_key_prompt(self, path, *, fmt, initial_error=None):
        return self._prompt_result

    def add_board_tab(self, board, path):
        tab = _Tab(str(path))
        tab.board = board
        self.tab_bar.model.add(tab, tab.name)
        self.select_tab(tab)
        return tab

    def _parse_drop_data(self, data):
        return [Path(p) for p in data.split("|")]

    # helper for tests
    def seed(self, *names):
        tabs = [_Tab(n) for n in names]
        for t in tabs:
            self.tab_bar.model.add(t, t.name, after_current=False)
        return tabs


class PathKeyTests(unittest.TestCase):
    def test_relative_and_absolute_are_the_same_file(self):
        rel = Path("boards") / "a.tvw"
        self.assertEqual(_path_key(rel), _path_key(Path(os.path.abspath(rel))))

    def test_different_files_differ(self):
        self.assertNotEqual(_path_key(Path("a.tvw")), _path_key(Path("b.tvw")))


class SelectTabTests(unittest.TestCase):
    def test_switch_hides_previous_and_shows_new(self):
        app = _App()
        a, b = app.seed("a.tvw", "b.tvw")
        app.select_tab(a)
        app.select_tab(b)
        self.assertIs(app.current_tab, b)
        self.assertIs(app.tab_bar.model.current, b)
        self.assertFalse(a.active)
        self.assertTrue(b.active)
        self.assertTrue(b.raised)
        self.assertTrue(app.titles[-1].startswith("Boardviewer — b.tvw"))
        self.assertIn(("menu", "b.tvw"), b.log)
        self.assertIn(("focus", "b.tvw"), b.log)   # not left in a hidden entry

    def test_selecting_the_current_tab_is_a_no_op(self):
        app = _App()
        (a,) = app.seed("a.tvw")
        app.select_tab(a)
        titles = len(app.titles)
        app.select_tab(a)
        self.assertEqual(len(app.titles), titles)

    def test_forget_mode_removes_hidden_tab_from_the_grid(self):
        app = _App(mode="forget")
        a, b = app.seed("a.tvw", "b.tvw")
        log = []
        a.log = b.log = log
        app.select_tab(a)
        app.select_tab(b)
        self.assertIn(("grid_remove", "a.tvw"), log)
        self.assertIn(("grid", "b.tvw"), log)

    def test_raise_mode_never_unmaps_a_tab(self):
        app = _App(mode="raise")
        a, b = app.seed("a.tvw", "b.tvw")
        app.select_tab(a)
        app.select_tab(b)
        self.assertNotIn(("grid_remove", "a.tvw"), a.log)

    def test_tab_bar_click_switches(self):
        app = _App()
        a, b = app.seed("a.tvw", "b.tvw")
        app.select_tab(a)
        app.tab_bar.model.select(b)            # the strip marks it first
        app._on_tab_bar_select(b)
        self.assertIs(app.current_tab, b)
        self.assertTrue(b.active)
        self.assertFalse(a.active)

    def test_ctrl_tab_cycles_and_breaks_the_event(self):
        app = _App()
        a, b, c = app.seed("a", "b", "c")
        app.select_tab(a)
        self.assertEqual(app._cycle_tab(1), "break")
        self.assertIs(app.current_tab, b)
        app._cycle_tab(-1)
        app._cycle_tab(-1)
        self.assertIs(app.current_tab, c)


class FocusGuardTests(unittest.TestCase):
    def test_focus_entering_a_hidden_tab_is_pulled_back(self):
        app = _App()
        a, b = app.seed("a", "b")
        app.select_tab(b)
        hidden_entry = SimpleNamespace(widget=f"{a.tk_path}.!frame.!entry")
        app._on_focus_in(hidden_entry)
        self.assertEqual(len(app.idle), 1)
        app.idle[0]()
        self.assertIn(("focus", "b"), b.log)

    def test_focus_in_the_shown_tab_or_the_window_chrome_is_left_alone(self):
        app = _App()
        a, b = app.seed("a", "b")
        app.select_tab(b)
        app._on_focus_in(SimpleNamespace(widget=f"{b.tk_path}.!entry"))
        app._on_focus_in(SimpleNamespace(widget=".!tabbar"))
        app._on_focus_in(SimpleNamespace(widget=a.tk_path + "x"))  # lookalike
        self.assertFalse(getattr(app, "idle", []))


class CloseTabTests(unittest.TestCase):
    def test_closing_the_last_board_shows_recent_files_not_quit(self):
        app = _App()
        (a,) = app.seed("a.tvw")
        app.select_tab(a)
        app.close_tab(a)
        self.assertEqual(app.quit_called, 0)
        self.assertEqual(app.home_shown, 1)
        self.assertTrue(a.shut)
        self.assertIsInstance(app.current_tab, viewer.HomeTab)
        self.assertEqual(len(app.tab_bar.keys()), 1)

    def test_recent_files_page_cannot_be_closed(self):
        app = _App()
        home = app._make_home()
        app.select_tab(home)
        app.close_tab(home)
        self.assertEqual(app.quit_called, 0)
        self.assertIn(home, app.tab_bar.model)

    def test_closing_current_shows_right_neighbour_and_frees_tab(self):
        app = _App()
        a, b, c = app.seed("a", "b", "c")
        app.select_tab(b)
        app.close_tab(b)
        self.assertIs(app.current_tab, c)
        self.assertTrue(c.active)
        self.assertTrue(b.shut)
        self.assertEqual(app.tab_bar.keys(), [a, c])
        self.assertEqual(app.quit_called, 0)

    def test_closing_a_background_tab_keeps_the_current_one(self):
        app = _App()
        a, b, c = app.seed("a", "b", "c")
        app.select_tab(c)
        app.close_tab(a)
        self.assertIs(app.current_tab, c)
        self.assertTrue(a.shut)
        self.assertFalse(c.shut)

    def test_closing_an_unknown_tab_is_ignored(self):
        app = _App()
        (a,) = app.seed("a")
        app.select_tab(a)
        app.close_tab(_Tab("ghost"))
        self.assertEqual(app.quit_called, 0)
        self.assertEqual(app.tab_bar.keys(), [a])

    def test_ctrl_w_closes_current_and_breaks_the_event(self):
        app = _App()
        a, b = app.seed("a", "b")
        app.select_tab(a)
        self.assertEqual(app._close_current(), "break")
        self.assertTrue(a.shut)
        self.assertIs(app.current_tab, b)


class OpenBoardTests(unittest.TestCase):
    def setUp(self):
        p1 = mock.patch.object(viewer, "_remember_board_opened")
        p2 = mock.patch.object(viewer, "surface_model_warnings")
        self.remember = p1.start()
        self.warn = p2.start()
        self.addCleanup(p1.stop)
        self.addCleanup(p2.stop)

    def test_new_file_opens_in_a_new_tab(self):
        app = _App()
        board = SimpleNamespace(key_required=False)
        with mock.patch.object(viewer, "parse_board", return_value=board):
            tab = app.open_board_path(Path("x.tvw"))
        self.assertIs(app.current_tab, tab)
        self.assertIs(tab.board, board)
        self.remember.assert_called_once()
        self.assertEqual(app.recent_rebuilds, 1)

    def test_already_open_file_just_switches_to_its_tab(self):
        app = _App()
        a, b = app.seed("a.tvw", "b.tvw")
        app.select_tab(b)
        with mock.patch.object(viewer, "parse_board") as parse:
            got = app.open_board_path(Path("a.tvw"))
        parse.assert_not_called()
        self.assertIs(got, a)
        self.assertIs(app.current_tab, a)
        self.assertEqual(len(app.tab_bar.keys()), 2)

    def test_parse_error_shows_a_message_and_adds_no_tab(self):
        app = _App()
        with mock.patch.object(viewer, "parse_board",
                               side_effect=ValueError("bad file")), \
                mock.patch.object(viewer.messagebox, "showerror") as err:
            self.assertIsNone(app.open_board_path(Path("bad.tvw")))
        err.assert_called_once()
        self.assertEqual(app.tab_bar.keys(), [])

    def test_missing_key_cancelled_adds_no_tab(self):
        app = _App()
        app._prompt_result = None
        with mock.patch.object(viewer, "parse_board",
                               side_effect=viewer.FZKeyError("no key")):
            self.assertIsNone(app.open_board_path(Path("x.fz")))
        self.assertEqual(app.tab_bar.keys(), [])

    def test_missing_key_then_supplied_opens_the_retried_board(self):
        app = _App()
        retried = SimpleNamespace(key_required=False)
        app._prompt_result = retried
        with mock.patch.object(viewer, "parse_board",
                               side_effect=viewer.FZKeyError("no key")):
            tab = app.open_board_path(Path("x.fz"))
        self.assertIs(tab.board, retried)

    def test_partial_xzz_board_is_upgraded_when_a_key_is_given(self):
        app = _App()
        partial = SimpleNamespace(key_required=True)
        full = SimpleNamespace(key_required=False)
        app._prompt_result = full
        with mock.patch.object(viewer, "parse_board", return_value=partial):
            tab = app.open_board_path(Path("x.pcb"))
        self.assertIs(tab.board, full)

    def test_partial_xzz_board_still_opens_when_key_is_declined(self):
        app = _App()
        partial = SimpleNamespace(key_required=True)
        app._prompt_result = None
        with mock.patch.object(viewer, "parse_board", return_value=partial):
            tab = app.open_board_path(Path("x.pcb"))
        self.assertIs(tab.board, partial)


class DropTests(unittest.TestCase):
    def test_every_dropped_board_gets_its_own_tab(self):
        app = _App()
        opened = []
        app.open_board_path = lambda p, key=None: opened.append(p)
        app._on_board_drop(SimpleNamespace(data="a.tvw|notes.txt|b.FZ"))
        self.assertEqual(opened, [Path("a.tvw"), Path("b.FZ")])

    def test_wrong_type_shows_the_hint(self):
        app = _App()
        app.open_board_path = mock.Mock()
        with mock.patch.object(viewer.messagebox, "showinfo") as info:
            app._on_board_drop(SimpleNamespace(data="notes.txt"))
        info.assert_called_once()
        app.open_board_path.assert_not_called()


class ForwardedFilesTests(unittest.TestCase):
    def _app_with(self, batches):
        app = _App()
        queue = list(batches)
        app._single_instance = SimpleNamespace(
            poll=lambda: queue.pop(0) if queue else None,
            close=mock.Mock())
        app.opened = []
        app.open_board_path = lambda p, key=None: app.opened.append(p)
        return app

    def test_forwarded_paths_open_and_raise_the_window(self):
        app = self._app_with([["C:/b/a.tvw", "C:/b/b.fz"]])
        app._poll_single_instance()
        self.assertEqual(app.opened, [Path("C:/b/a.tvw"), Path("C:/b/b.fz")])
        self.assertEqual(app.fronted, 1)
        self.assertEqual(len(app.after_calls), 1)       # keeps polling

    def test_launch_without_file_only_raises_the_window(self):
        app = self._app_with([[]])
        app._poll_single_instance()
        self.assertEqual(app.opened, [])
        self.assertEqual(app.fronted, 1)

    def test_one_failing_file_does_not_drop_the_rest_of_the_batch(self):
        app = self._app_with([["bad.tvw", "good.tvw"]])

        def open_path(p, key=None):
            if p.name == "bad.tvw":
                raise RuntimeError("canvas failed")
            app.opened.append(p)

        app.open_board_path = open_path
        with mock.patch.object(viewer.traceback, "print_exc"):
            app._poll_single_instance()
        self.assertEqual(app.opened, [Path("good.tvw")])
        self.assertFalse(app._opening)

    def test_pending_files_are_recovered_when_startup_is_cancelled(self):
        inst = SimpleNamespace(poll=lambda: ["a.tvw", "b.fz"])
        self.assertEqual(viewer._pending_forwarded(inst),
                         [Path("a.tvw"), Path("b.fz")])
        self.assertEqual(viewer._pending_forwarded(None), [])
        self.assertEqual(
            viewer._pending_forwarded(SimpleNamespace(poll=lambda: None)), [])

    def test_nothing_pending_does_nothing_but_keeps_polling(self):
        app = self._app_with([])
        app._poll_single_instance()
        self.assertEqual(app.fronted, 0)
        self.assertEqual(len(app.after_calls), 1)

    def test_no_reentry_while_a_file_is_being_opened(self):
        app = self._app_with([["a.tvw"]])
        app._opening = True               # e.g. a key dialog is open
        app._poll_single_instance()
        self.assertEqual(app.opened, [])
        self.assertEqual(len(app.after_calls), 1)
        app._opening = False
        app._poll_single_instance()       # message was kept, now handled
        self.assertEqual(app.opened, [Path("a.tvw")])

    def test_opening_flag_is_cleared_even_if_opening_raises(self):
        app = self._app_with([["a.tvw"]])

        def boom(p, key=None):
            raise RuntimeError("x")

        app.open_board_path = boom
        with mock.patch.object(viewer.traceback, "print_exc"):
            app._poll_single_instance()            # error is contained
        self.assertFalse(app._opening)
        self.assertEqual(len(app.after_calls), 1)       # still polling

    def test_shutdown_closes_the_listener_and_stops_polling(self):
        app = self._app_with([])
        instance = app._single_instance
        app._poll_job = "job"
        app._begin_shutdown()
        instance.close.assert_called_once()
        self.assertIsNone(app._single_instance)
        app._poll_single_instance()                     # must not reschedule
        self.assertEqual(app.after_calls, [])


if __name__ == "__main__":
    unittest.main()


def test_clamp_info_panel_width():
    from src.viewer import clamp_info_panel_width as f
    assert f(None, 1000) == 135
    assert f("abc", 1000) == 135
    assert f(50, 1000) == 90
    assert f(900, 1000) == 600
    assert f(300, 1000) == 300
