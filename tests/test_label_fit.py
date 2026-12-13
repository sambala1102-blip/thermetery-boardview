from src.board_canvas import fit_label_font, LABEL_MIN_PX, LABEL_MAX_PX


def test_hidden_when_too_small():
    assert fit_label_font("C123", 10, 10) is None
    assert fit_label_font("", 100, 100) is None


def test_scales_with_box_height():
    a = fit_label_font("R1", 200, 20)
    b = fit_label_font("R1", 200, 40)
    assert a is not None and b > a


def test_limited_by_width_and_capped():
    assert fit_label_font("U12345", 40, 100) is None or fit_label_font("U12345", 40, 100) < 12
    assert fit_label_font("U1", 1000, 1000) == LABEL_MAX_PX
    assert fit_label_font("U1", 1000, 1000) >= LABEL_MIN_PX


def test_oriented_prefers_rotation_for_tall_parts():
    from src.board_canvas import fit_label_oriented
    size, rot = fit_label_oriented("RC62", 20, 80)
    assert rot is True and size >= LABEL_MIN_PX
    size, rot = fit_label_oriented("RC62", 80, 20)
    assert rot is False
    assert fit_label_oriented("RC62", 4, 4) is None
