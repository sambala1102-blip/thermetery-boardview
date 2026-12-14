// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! `.brd` / `.brd2` parser (port of src/parsers/brd_parser.py). TODO.

use crate::Board;

pub fn parse_bytes(_data: &[u8], name: &str) -> Result<Board, String> {
    Err(format!("{name}: .brd is not ported yet"))
}
