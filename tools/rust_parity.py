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
    comps = []
    for refdes, c in model.components.items():
        shape = model.shapes[c.shape]
        th = math.radians(getattr(c, "rotation", 0.0) or 0.0)
        co, si = math.cos(th), math.sin(th)
        pins = [[n, c.x + dx * co - dy * si, c.y + dx * si + dy * co,
                 sig_of.get((refdes, n))] for n, dx, dy in shape.pins]
        comps.append({"refdes": refdes, "device": c.device, "x": c.x,
                      "y": c.y, "layer": c.layer, "pins": pins})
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
        for k in ("refdes", "device", "layer"):
            if a[k] != b[k]:
                errs.append(f"{r}: {k} {a[k]!r} != {b[k]!r}")
        for k in ("x", "y"):
            if not close(a[k], b[k]):
                errs.append(f"{r}: {k} {a[k]} != {b[k]}")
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
