import tempfile
import unittest
from pathlib import Path

from src.parsers import gencad_parser

CAD = """$HEADER
GENCAD 1.4
UNITS USER 1000
$ENDHEADER
$SHAPES
SHAPE R2
PIN 1 PAD 0.000 0.000 TOP 0.00 0
PIN 2 PAD 100.000 0.000 TOP 0.00 0
$ENDSHAPES
$COMPONENTS
COMPONENT RT
PLACE 500.000 500.000
LAYER TOP
ROTATION 0.00
SHAPE R2 0 0
COMPONENT RB
PLACE 500.000 500.000
LAYER BOTTOM
ROTATION 90.00
SHAPE R2 MIRRORY FLIP
$ENDCOMPONENTS
"""


class GencadMirrorTests(unittest.TestCase):
    def test_bottom_mirrory_mirrors_pins_before_rotation(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "a.cad"
            p.write_text(CAD)
            m = gencad_parser.parse(p)
        top = m.shapes[m.components["RT"].shape]
        self.assertEqual([x for _, x, _ in top.pins], [0.0, 100.0])
        bot = m.shapes[m.components["RB"].shape]
        self.assertEqual([x for _, x, _ in bot.pins], [0.0, -100.0])
        self.assertNotEqual(m.components["RB"].shape, m.components["RT"].shape)


if __name__ == "__main__":
    unittest.main()
