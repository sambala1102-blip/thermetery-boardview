// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! GENCAD `.cad` parser (port of src/parsers/gencad_parser.py). TODO.

use crate::Board;

pub fn parse_bytes(_data: &[u8], name: &str) -> Result<Board, String> {
    Err(format!("{name}: .cad is not ported yet"))
}
