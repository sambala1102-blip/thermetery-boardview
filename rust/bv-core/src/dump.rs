// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Canonical JSON dump of a Board, used to diff the Rust parsers against
//! the Python ones (`tools/rust_parity.py`).

use crate::model::{Board, NO_NET};
use std::fmt::Write;

fn esc(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn to_json(b: &Board) -> String {
    let mut o = String::new();
    o.push_str("{\"components\":[");
    for (i, c) in b.components.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        o.push_str("{\"refdes\":");
        esc(&c.refdes, &mut o);
        o.push_str(",\"device\":");
        esc(&c.device, &mut o);
        o.push_str(",\"shape\":");
        esc(&c.shape, &mut o);
        let _ = write!(o, ",\"x\":{},\"y\":{},\"layer\":\"{}\",\"poly\":", c.x, c.y, c.layer.as_str());
        match &c.poly {
            None => o.push_str("null"),
            Some(p) => {
                let _ = write!(o, "[[{},{}],[{},{}],[{},{}],[{},{}]]", p[0][0], p[0][1], p[1][0], p[1][1], p[2][0], p[2][1], p[3][0], p[3][1]);
            }
        }
        let _ = write!(o, ",\"pad_pitch\":{}", c.pad_pitch);
        o.push_str(",\"pins\":[");
        for (j, p) in b.comp_pins(c).iter().enumerate() {
            if j > 0 {
                o.push(',');
            }
            o.push('[');
            esc(&p.name, &mut o);
            let _ = write!(o, ",{},{},", p.x, p.y);
            if p.net == NO_NET {
                o.push_str("null");
            } else {
                esc(&b.nets[p.net as usize], &mut o);
            }
            o.push(']');
        }
        o.push_str("]}");
    }
    o.push_str("],\"outline\":[");
    for (i, s) in b.outline.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        let _ = write!(o, "[{},{},{},{}]", s[0], s[1], s[2], s[3]);
    }
    o.push_str("],\"warnings\":[");
    for (i, w) in b.warnings.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        esc(w, &mut o);
    }
    o.push_str("]}");
    o
}
