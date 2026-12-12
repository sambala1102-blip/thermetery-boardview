"""Tab strip: the pure model and geometry helpers (no display needed)."""

import unittest

from src.tab_bar import TabModel, ellipsize, ensure_visible, layout_tabs


class TabModelTests(unittest.TestCase):
    def _model(self, *names):
        m = TabModel()
        for n in names:
            m.add(n, n.upper(), after_current=False)
        return m

    def test_add_inserts_right_of_current(self):
        m = self._model("a", "b", "c")
        m.select("a")
        m.add("x", "X")
        self.assertEqual(m.keys, ["a", "x", "b", "c"])
        m.select("c")
        m.add("y", "Y")
        self.assertEqual(m.keys, ["a", "x", "b", "c", "y"])

    def test_add_without_selection_appends(self):
        m = self._model("a")
        m.add("b", "B")
        self.assertEqual(m.keys, ["a", "b"])
        self.assertIsNone(m.current)

    def test_duplicate_key_rejected(self):
        m = self._model("a")
        with self.assertRaises(ValueError):
            m.add("a", "again")

    def test_removing_current_selects_right_neighbour(self):
        m = self._model("a", "b", "c")
        m.select("b")
        self.assertEqual(m.remove("b"), "c")
        self.assertEqual(m.current, "c")

    def test_removing_last_current_selects_left_neighbour(self):
        m = self._model("a", "b", "c")
        m.select("c")
        self.assertEqual(m.remove("c"), "b")

    def test_removing_other_tab_keeps_selection(self):
        m = self._model("a", "b", "c")
        m.select("b")
        self.assertEqual(m.remove("a"), "b")
        self.assertEqual(m.remove("c"), "b")

    def test_removing_the_only_tab_empties_the_model(self):
        m = self._model("a")
        m.select("a")
        self.assertIsNone(m.remove("a"))
        self.assertEqual(len(m), 0)
        self.assertIsNone(m.step(1))

    def test_step_wraps_both_ways(self):
        m = self._model("a", "b", "c")
        m.select("c")
        self.assertEqual(m.step(1), "a")
        m.select("a")
        self.assertEqual(m.step(-1), "c")

    def test_titles_and_membership(self):
        m = self._model("a")
        self.assertIn("a", m)
        self.assertNotIn("z", m)
        m.set_title("a", "New")
        self.assertEqual(m.title("a"), "New")
        with self.assertRaises(KeyError):
            m.select("z")


class GeometryTests(unittest.TestCase):
    def test_layout_shares_room_within_limits(self):
        self.assertEqual(layout_tabs(2, 1000, 90, 220), 220)   # capped
        self.assertEqual(layout_tabs(5, 600, 90, 220), 120)    # shared
        self.assertEqual(layout_tabs(20, 600, 90, 220), 90)    # floor
        self.assertEqual(layout_tabs(0, 600, 90, 220), 220)

    def test_ensure_visible_scrolls_minimally_and_clamps(self):
        # 10 tabs of 100 px in a 400 px strip (max offset 600).
        self.assertEqual(ensure_visible(0, 2, 100, 400, 10), 0)
        self.assertEqual(ensure_visible(0, 5, 100, 400, 10), 200)
        self.assertEqual(ensure_visible(500, 1, 100, 400, 10), 100)
        self.assertEqual(ensure_visible(0, 9, 100, 400, 10), 600)
        # Everything fits: never scrolled.
        self.assertEqual(ensure_visible(50, 1, 100, 400, 3), 0)

    def test_ellipsize(self):
        def measure(s):
            return 10 * len(s)

        self.assertEqual(ellipsize("short.tvw", 200, measure), "short.tvw")
        out = ellipsize("a_very_long_board_name.tvw", 100, measure)
        self.assertTrue(out.endswith("…"))
        self.assertLessEqual(measure(out), 100)
        self.assertGreater(len(out), 3)
        self.assertEqual(ellipsize("abc", 0, measure), "")
        self.assertEqual(ellipsize("abcdef", 5, measure), "")   # no room


if __name__ == "__main__":
    unittest.main()
