"""Scrambled .bdv container and scrambled legacy .brd."""
import tempfile
from pathlib import Path

from src.parsers import boardview, bdv_parser

PINS = """ ZQR-B  eM-Test Expert (R)
 Part Pins List     0/2 Selected Parts      25-May-2011 10:51
                                           INCH units

Part        T/B
Pin   Name      X         Y     Layer  Net                                        Nail(s)

Part U1     (B)

   1     1       0.1000      0.2000      2    GND                1
   2     2       0.1000      0.3000      2    +3V                9

Part R1     (T)

   1     1       0.5000      0.2000      1    GND                1
   2     2       0.5000      0.3000      1    +3V                9
"""


def _scramble(text):
    out = []
    for n, line in enumerate(text.split("\n")):
        key = (0xA0 + n + 129 * ((n + 1) // 127)) & 0xFF
        out.append(bytes((key - ord(ch)) & 0xFF for ch in line))
    return b"\r\n".join(out)


def test_bdv_roundtrip_and_layers():
    plain = "<<format.asc>>\n INCH units\n<<pins.asc>>\n" + PINS
    # pad past the 127-line key wrap so the periodic key is exercised
    plain += "\n" * 300
    with tempfile.TemporaryDirectory() as d:
        p = Path(d) / "b.bdv"
        p.write_bytes(_scramble(plain))
        m = boardview.parse(p)
    assert set(m.components) == {"U1", "R1"}
    assert m.components["U1"].layer == "BOTTOM"
    assert m.components["R1"].layer == "TOP"
    assert sorted(m.signals) == ["+3V", "GND"]


def test_bdv_key_wraps_every_127_lines():
    text = "\n".join(f"line {i}" for i in range(400))
    data = _scramble(text)
    assert bdv_parser.decode(data) == text


def test_scrambled_brd_is_decoded():
    plain = (b"str_length: 0\r\nvar_data: 4 1 2 0\r\nFormat:\r\n0 0\r\n10 0\r\n"
             b"10 10\r\n0 10\r\nParts:\r\nU1 5 2\r\nPins:\r\n"
             b"1 1 1 1 GND\r\n2 2 1 1 VCC\r\nNails:\r\n")

    def enc(c):
        # inverse of ~(((c >> 6) & 3) | (c << 2)) over all byte values
        for x in range(256):
            if (~(((x >> 6) & 3) | ((x << 2) & 0xFF))) & 0xFF == c:
                return x
        raise AssertionError(c)

    data = bytes(c if c in (13, 10) else enc(c) for c in plain)
    with tempfile.TemporaryDirectory() as d:
        p = Path(d) / "a.brd"
        p.write_bytes(data)
        m = boardview.parse(p)
    assert "U1" in m.components


def test_brd2_pins_mirrored_about_board_are_repaired():
    text = (
        "1\r\nBRDOUT: 4 100 1000\r\n0 0\r\n100 0\r\n100 1000\r\n0 1000\r\n\r\n"
        "NETS: 2\r\n1 GND\r\n2 VCC\r\n\r\n"
        "PARTS: 2\r\n"
        "U1 10 10 40 30 0 1\r\n"      # pins right where the box is
        "CN1 10 100 40 130 2 1\r\n"   # box right, pins stored y -> H - y
        "\r\nPINS: 4\r\n"
        "15 15 1 1\r\n25 25 2 1\r\n"
        "15 880 1 1\r\n25 890 2 1\r\n"
        "\r\nNAILS: 0\r\n"
    )
    with tempfile.TemporaryDirectory() as d:
        p = Path(d) / "m.brd"
        p.write_bytes(text.encode())
        m = boardview.parse(p)
    cn = m.shapes[m.components["CN1"].shape]
    cy = m.components["CN1"].y
    assert all(abs(y) < 30 for _n, _x, y in cn.pins), cn.pins
    assert cy == 115.0
    u1 = m.shapes[m.components["U1"].shape]
    assert [round(y) for _n, _x, y in u1.pins] == [-5, 5]
