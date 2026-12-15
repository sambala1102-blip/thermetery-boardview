#!/usr/bin/env python3
"""Compare the Rust parser output with the Python parser on one board file.

    python tools/rust_parity.py <board> [path/to/bv-dump]

Both sides are reduced to the same canonical form (components in order,
absolute pin positions, nets, outline, warnings) and compared with a
small numeric tolerance. Exit code 0 = identical.
"""
import json
import math
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))


def python_side(path: Path) -> dict:
    from src.parsers.boardview import parse  # noqa: E402
    model = parse(path)
    sig_of = {}
    for net, nodes in model.signals.items():
        for refdes, pin in nodes:
            sig_of[(refdes, pin)] = net
    from src.units import shape_outline_bbox, units_per_mm_for_span
    xs = [c.x for c in model.components.values()]
    ys = [c.y for c in model.components.values()]
    upm = (units_per_mm_for_span(max(max(xs) - min(xs), max(ys) - min(ys)))
           if xs else 39.37)
    comps = []
    for refdes, c in model.components.items():
        shape = model.shapes[c.shape]
        th = math.radians(getattr(c, "rotation", 0.0) or 0.0)
        co, si = math.cos(th), math.sin(th)
        pins = [[n, c.x + dx * co - dy * si, c.y + dx * si + dy * co,
                 sig_of.get((refdes, n))] for n, dx, dy in shape.pins]
        poly = None
        if shape.pins:
            x0, y0, x1, y1 = shape.bbox()
            if not ((x1 - x0) < 0.5 and (y1 - y0) < 0.5):
                x0, y0, x1, y1 = shape_outline_bbox(shape, upm,
                                                    bbox=(x0, y0, x1, y1))
                poly = [[c.x + rx * co - ry * si, c.y + rx * si + ry * co]
                        for rx, ry in ((x0, y0), (x1, y0), (x1, y1), (x0, y1))]
        from src.units import shape_pin_pitch, pin_min_distance
        pp = shape_pin_pitch(shape)
        out = pp
        if pp:
            try:
                closest = pin_min_distance(shape.pins, pp)
                if closest:
                    out = min(out, 1.4 * closest)
            except Exception:
                pass
            try:
                a, b, c2, d = shape_outline_bbox(shape, upm)
                short = min(c2 - a, d - b)
                if short > 0:
                    out = min(out, 0.97 * short)
            except Exception:
                out = pp
        comps.append({"pad_pitch": out or 0.0, "refdes": refdes, "device": c.device, "shape": c.shape, "x": c.x,
                      "y": c.y, "layer": c.layer, "poly": poly, "pins": pins})
    outline = [[a[0], a[1], b[0], b[1]]
               for a, b in getattr(model, "outline_segments", [])]
    return {"components": comps, "outline": outline,
            "warnings": list(getattr(model, "warnings", []))}


def close(a, b):
    return math.isclose(a, b, rel_tol=1e-9, abs_tol=1e-6)


def diff(py: dict, rs: dict) -> list:
    errs = []
    if len(py["components"]) != len(rs["components"]):
        errs.append(f"component count {len(py['components'])} != {len(rs['components'])}")
    for a, b in zip(py["components"], rs["components"]):
        r = a["refdes"]
        for k in ("refdes", "device", "layer", "shape"):
            if a[k] != b[k]:
                errs.append(f"{r}: {k} {a[k]!r} != {b[k]!r}")
        for k in ("x", "y"):
            if not close(a[k], b[k]):
                errs.append(f"{r}: {k} {a[k]} != {b[k]}")
        if not close(a["pad_pitch"], b["pad_pitch"]):
            errs.append(f"{r}: pad_pitch {a['pad_pitch']} != {b['pad_pitch']}")
        pa_, pb_ = a.get("poly"), b.get("poly")
        if (pa_ is None) != (pb_ is None):
            errs.append(f"{r}: poly {pa_} != {pb_}")
        elif pa_ is not None and not all(
                close(u, v) for ra, rb in zip(pa_, pb_) for u, v in zip(ra, rb)):
            errs.append(f"{r}: poly {pa_} != {pb_}")
        if len(a["pins"]) != len(b["pins"]):
            errs.append(f"{r}: pin count {len(a['pins'])} != {len(b['pins'])}")
            continue
        for pa, pb in zip(a["pins"], b["pins"]):
            if pa[0] != pb[0] or pa[3] != pb[3] or not close(pa[1], pb[1]) or not close(pa[2], pb[2]):
                errs.append(f"{r}.{pa[0]}: {pa} != {pb}")
        if len(errs) > 20:
            break
    if len(py["outline"]) != len(rs["outline"]):
        errs.append(f"outline count {len(py['outline'])} != {len(rs['outline'])}")
    else:
        for i, (a, b) in enumerate(zip(py["outline"], rs["outline"])):
            if not all(close(x, y) for x, y in zip(a, b)):
                errs.append(f"outline[{i}] {a} != {b}")
                break
    if py["warnings"] != rs["warnings"]:
        errs.append(f"warnings {py['warnings']} != {rs['warnings']}")
    return errs


def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    path = Path(sys.argv[1])
    exe = sys.argv[2] if len(sys.argv) > 2 else str(
        ROOT / "rust" / "target" / "release" / "bv-dump")
    out = subprocess.run([exe, str(path)], capture_output=True, check=True)
    rs = json.loads(out.stdout)
    py = python_side(path)
    errs = diff(py, rs)
    n_pins = sum(len(c["pins"]) for c in py["components"])
    print(f"{path.name}: {len(py['components'])} components, {n_pins} pins")
    if errs:
        print("MISMATCH:")
        print("\n".join(errs[:30]))
        return 1
    print("identical")
    return 0


if __name__ == "__main__":
    sys.exit(main())
