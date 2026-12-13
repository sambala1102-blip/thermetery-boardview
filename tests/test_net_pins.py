from types import SimpleNamespace as NS

from src.board_canvas import CanvasCommon


def _board(n):
    shapes = {"S": NS(pins=[("1", 0.0, 0.0), ("2", 10.0, 0.0)])}
    comps = {f"C{i}": NS(shape="S", layer="TOP", x=float(i * 100), y=5.0,
                         rotation=0.0) for i in range(n)}
    comps["B1"] = NS(shape="S", layer="BOTTOM", x=0.0, y=0.0, rotation=0.0)
    sigs = {"GND": [(f"C{i}", "1") for i in range(n)] + [("B1", "1")]}
    return NS(components=comps, shapes=shapes, signals=sigs)


def _canvas(board, net="GND", layer="TOP"):
    c = CanvasCommon.__new__(CanvasCommon)
    c.board, c._selected_net, c._view_layer, c.zoom = board, net, layer, 1.0
    return c


def test_all_pins_returned_without_cap():
    c = _canvas(_board(5000))
    xs, ys = c._net_pin_points()
    assert len(xs) == len(ys) == 5000


def test_layer_filter_and_cache():
    c = _canvas(_board(3))
    xs, _ = c._net_pin_points()
    assert len(xs) == 3
    assert c._net_pin_points()[0] is xs            # cached
    c._view_layer = "BOTTOM"
    assert len(c._net_pin_points()[0]) == 1


def test_no_net():
    assert _canvas(_board(3), net=None)._net_pin_points() == ([], [])
    assert _canvas(_board(3), net="XX")._net_pin_points() == ([], [])


def test_rotation():
    b = _board(1)
    b.components["C0"].rotation = 90.0
    b.signals["GND"] = [("C0", "2")]
    xs, ys = _canvas(b)._net_pin_points()
    assert abs(xs[0] - 0.0) < 1e-6 and abs(ys[0] - 15.0) < 1e-6


def test_net_components_unique_and_layer_filtered():
    b = _board(4)
    b.signals["GND"].append(("C0", "2"))            # duplicate comp
    c = _canvas(b)
    refs = [x for x in c._net_components()]
    assert len(refs) == 4 and len({id(x) for x in refs}) == 4
    c._view_layer = "BOTTOM"
    assert len(c._net_components()) == 1


def test_net_pin_groups_by_footprint():
    b = _board(3)
    b.shapes["T"] = NS(pins=[("1", 0.0, 0.0)])
    b.components["X"] = NS(shape="T", layer="TOP", x=7.0, y=7.0, rotation=0.0)
    b.signals["GND"].append(("X", "1"))
    c = _canvas(b)
    c.units_per_mm = lambda: 1.0
    groups = c._net_pin_groups()
    assert sorted(len(g[1]) for g in groups) == [1, 3]


def test_pad_name_px_uses_longest_pin_name():
    from types import SimpleNamespace as NS
    c = _canvas(_board(1))
    short = NS(pins=[("1", 0, 0), ("2", 5, 0)])
    long_ = NS(pins=[("1", 0, 0), ("259", 5, 0)])
    a = c._pad_name_px(short, 8.0)
    b = c._pad_name_px(long_, 8.0)
    assert a is not None and b is not None and b < a
    assert c._pad_name_px(short, 3.0) is None      # ring too small


def test_pin_net_lookup_maps_every_pin():
    c = _canvas(_board(3))
    m = c._pin_net_lookup()
    assert m[("C1", "1")] == "GND" and m[("B1", "1")] == "GND"


def test_blank_click_clears_everything_and_notifies():
    c = _canvas(_board(3))
    events = []
    c._selected_refdes, c._selected_pin = "C1", "1"
    c._highlight = {"C0", "C2"}
    c._on_select = lambda r: events.append(("sel", r))
    c._on_pin_select = lambda p: events.append(("pin", p))
    c.set_blank_click_callback(lambda: events.append("blank"))
    c._schedule_redraw = lambda: events.append("redraw")
    c._blank_click()
    assert (c._selected_refdes, c._selected_pin, c._selected_net) == (None, None, None)
    assert c._highlight == set()
    assert events == ["redraw", ("sel", None), ("pin", None), "blank"]


def test_groups_empty_after_net_cleared():
    obj = NS(
        _net_pin_points=lambda: ([], []),
        _net_pin_cache=("k", [1.0], [2.0], [(1.0, [1.0], [2.0])]),
    )
    assert CanvasCommon._net_pin_groups(obj) == []
