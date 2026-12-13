from src.units import pin_min_distance, pin_pitch


def _row(n, step, y=0.0, x0=0.0):
    return [(str(i), x0 + i * step, y) for i in range(n)]


def test_dense_rows_with_far_pins_use_the_row_spacing():
    pins = _row(40, 10.0) + _row(40, 10.0, y=500.0) + [
        ("A", 100.0, 250.0), ("B", 300.0, 250.0), ("C", 200.0, 350.0)]
    pitch = pin_pitch(pins)
    assert abs(pin_min_distance(pins, pitch) - 10.0) < 1e-9


def test_matches_brute_force_on_irregular_grid():
    import itertools, math, random
    rnd = random.Random(3)
    pins = [(str(i), rnd.uniform(0, 500), rnd.uniform(0, 300))
            for i in range(120)]
    pitch = pin_pitch(pins)
    eps = max(max(p[1] for p in pins) - min(p[1] for p in pins),
              max(p[2] for p in pins) - min(p[2] for p in pins)) * 0.001
    brute = min(d for d in (math.dist(a[1:], b[1:])
                            for a, b in itertools.combinations(pins, 2))
                if d > eps)
    assert abs(pin_min_distance(pins, pitch) - brute) < 1e-9


def test_degenerate():
    assert pin_min_distance([("1", 0, 0)], 5.0) is None
    assert pin_min_distance(_row(3, 1.0), None) is None


def test_tight_rows_below_one_percent_of_extent_still_count():
    # DIMM-like: 120 pads 0.5 units apart on a 60-unit row (0.8 %).
    pins = _row(120, 0.5) + _row(120, 0.5, y=6.0)
    pitch = pin_pitch(pins)
    assert abs(pin_min_distance(pins, pitch) - 0.5) < 1e-9
