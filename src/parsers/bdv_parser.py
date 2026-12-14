# SPDX-License-Identifier: LGPL-3.0-or-later
# Copyright (C) 2026 Thermetery Technology LLC

"""
Parse ``.bdv`` boardviews.

A .bdv is the eM-Test Expert .asc set (format.asc, nails.asc, pins.asc and
sometimes parts.asc) written one after another into one scrambled text
file. Each member starts with a ``<<name.asc>>`` line. The scrambling is a
per-line substitution: line ``n`` (counting every CR LF terminated line,
blank ones included) stores each character as ``(K - c) & 0xFF`` with

    K = (0xA0 + n + 129 * ((n + 1) // 127)) & 0xFF

so the key steps up by one each line and drops back by 127 every 127
lines. Decoding gives the plain member files, which `asc_parser` turns
into a model.
"""

import re
from pathlib import Path
from typing import Dict

from . import asc_parser
from .gencad_parser import BoardModel

_MEMBER_RE = re.compile(r"^<<([A-Za-z0-9_.\- ]+)>>\s*$")
_FIRST_LINE = "<<format.asc>>"


def decode(data: bytes) -> str:
    """Undo the line-keyed scrambling and return the plain text."""
    out = []
    for n, line in enumerate(data.split(b"\r\n")):
        key = (0xA0 + n + 129 * ((n + 1) // 127)) & 0xFF
        out.append(bytes((key - c) & 0xFF for c in line).decode("latin-1"))
    return "\n".join(out)


def looks_like_bdv(head: bytes) -> bool:
    """True when the first line decodes to a "<<member.asc>>" marker."""
    first = head.split(b"\r\n", 1)[0]
    plain = bytes((0xA0 - c) & 0xFF for c in first).decode("latin-1")
    return bool(_MEMBER_RE.match(plain))


def split_members(text: str) -> Dict[str, str]:
    """{"format": text, "nails": text, "pins": text, ...}"""
    members: Dict[str, list] = {}
    current = None
    for line in text.split("\n"):
        m = _MEMBER_RE.match(line)
        if m:
            name = m.group(1).strip().lower()
            if name.endswith(".asc"):
                name = name[:-4]
            current = members.setdefault(name, [])
            continue
        if current is not None:
            current.append(line)
    return {k: "\n".join(v) for k, v in members.items()}


def parse(path: Path) -> BoardModel:
    data = Path(path).read_bytes()
    if not looks_like_bdv(data[:200]):
        raise ValueError(f"{Path(path).name}: not a recognised .bdv file")
    texts = split_members(decode(data))
    if "pins" not in texts:
        raise ValueError(f"{Path(path).name}: .bdv has no pins.asc data")
    return asc_parser.build_model(texts)
