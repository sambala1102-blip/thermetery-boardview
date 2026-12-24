// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! `.brd` / `.brd2` parser (port of src/parsers/brd_parser.py): BRD2
//! (`BRDOUT:`), legacy Allegro-style BRD, and the byte-scrambled legacy
//! variant. Pin positions are absolute: Python places a pin at
//! `comp.x + (pin.x - comp.x)` with rotation 0, which is reproduced here.

use crate::asc::splitlines;
use crate::model::{Board, Component, Layer, Pin, NO_NET};
use std::collections::HashMap;

type P3 = (f64, f64, i64);

// ---------------------------------------------------------------- helpers

/// Python `str.isspace` for one char.
fn is_ws(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// Python `str.split()` with no arguments.
fn split_ws(s: &str) -> Vec<&str> {
    s.split(is_ws).filter(|t| !t.is_empty()).collect()
}

/// Python `str.strip()`.
fn strip(s: &str) -> &str {
    s.trim_matches(is_ws)
}

/// Python `int(tok)` for the forms that occur (sign + digits), saturating
/// instead of growing a bignum.
fn pyint(t: &str) -> Option<i64> {
    if let Ok(v) = t.parse::<i64>() {
        return Some(v);
    }
    let (neg, body) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    if !body.is_empty() && body.bytes().all(|b| b.is_ascii_digit()) {
        Some(if neg { i64::MIN } else { i64::MAX })
    } else {
        None
    }
}

fn pyfloat(t: &str) -> Option<f64> {
    t.parse::<f64>().ok()
}

/// Python `seq[start:stop]` index normalisation for a sequence of `len`.
fn py_slice(len: usize, start: i64, stop: i64) -> std::ops::Range<usize> {
    let l = len as i64;
    let norm = |i: i64| -> i64 {
        if i < 0 {
            (i + l).max(0)
        } else {
            i.min(l)
        }
    };
    let (a, b) = (norm(start), norm(stop));
    if a >= b {
        0..0
    } else {
        (a as usize)..(b as usize)
    }
}

fn is_comment_or_blank(s: &str) -> bool {
    s.is_empty() || s.starts_with('#') || s.starts_with("//")
}

// ------------------------------------------------------------ deobfuscate

fn dec(c: u8) -> u8 {
    !(((c >> 6) & 3) | (c << 2))
}

fn deobfuscate(data: &[u8]) -> Option<Vec<u8>> {
    let head: Vec<u8> = data.iter().take(16).map(|&c| dec(c)).collect();
    let ok = head.starts_with(b"str_length:")
        || head.starts_with(b"BRDOUT:")
        || head.starts_with(b"var_data:");
    if !ok {
        return None;
    }
    let mut table = [0u8; 256];
    for c in 0..256usize {
        table[c] = if c == 0x0D || c == 0x0A { c as u8 } else { dec(c as u8) };
    }
    Some(data.iter().map(|&c| table[c as usize]).collect())
}

// ------------------------------------------------------------ model build

struct CompTmp {
    refdes: String,
    x: f64,
    y: f64,
    layer: Layer,
    /// Shape bbox relative to (x, y).
    rel_bbox: [f64; 4],
    /// Pin offsets relative to (x, y); pin names are "1".."n".
    pins: Vec<(f64, f64)>,
}

/// Mirrors the Python dicts: components keyed by refdes (a duplicate
/// replaces in place), signals keyed by net in first-seen order whose nodes
/// are never removed.
#[derive(Default)]
struct Builder {
    comps: Vec<CompTmp>,
    by_ref: HashMap<String, usize>,
    nets: Vec<String>,
    net_ids: HashMap<String, usize>,
    /// Per net: (component index, pin index) nodes in append order.
    nodes: Vec<Vec<(usize, usize)>>,
}

impl Builder {
    fn add(&mut self, c: CompTmp, pin_nets: &[&str]) {
        let ci = match self.by_ref.get(&c.refdes) {
            Some(&i) => i,
            None => {
                self.by_ref.insert(c.refdes.clone(), self.comps.len());
                self.comps.push(CompTmp {
                    refdes: String::new(),
                    x: 0.0,
                    y: 0.0,
                    layer: Layer::Top,
                    rel_bbox: [0.0; 4],
                    pins: Vec::new(),
                });
                self.comps.len() - 1
            }
        };
        for (k, net) in pin_nets.iter().enumerate() {
            if net.is_empty() || *net == "UNCONNECTED" {
                continue;
            }
            let ni = match self.net_ids.get(*net) {
                Some(&i) => i,
                None => {
                    self.nets.push(net.to_string());
                    self.nodes.push(Vec::new());
                    self.net_ids.insert(net.to_string(), self.nets.len() - 1);
                    self.nets.len() - 1
                }
            };
            self.nodes[ni].push((ci, k));
        }
        self.comps[ci] = c;
    }

    fn finish(self) -> Board {
        // sig_of in the parity tool: later nets / nodes overwrite earlier.
        let mut sig: HashMap<(usize, usize), u32> = HashMap::new();
        for (ni, ns) in self.nodes.iter().enumerate() {
            for &n in ns {
                sig.insert(n, ni as u32);
            }
        }
        let mut board = Board::default();
        board.nets = self.nets;
        for (ci, c) in self.comps.iter().enumerate() {
            let pin_start = board.pins.len() as u32;
            for (k, &(dx, dy)) in c.pins.iter().enumerate() {
                board.pins.push(Pin {
                    name: (k + 1).to_string().into(),
                    x: c.x + dx,
                    y: c.y + dy,
                    net: sig.get(&(ci, k)).copied().unwrap_or(NO_NET),
                    comp: ci as u32,
                });
            }
            let b = c.rel_bbox;
            board.components.push(Component {
                shape: format!("_brd_{}", c.refdes).into(),
                refdes: c.refdes.clone(),
                device: String::new().into(),
                x: c.x,
                y: c.y,
                layer: c.layer,
                pin_start,
                pin_count: c.pins.len() as u32,
                bbox: [c.x + b[0], c.y + b[1], c.x + b[2], c.y + b[3]],
                rot: 0.0,
                local_bbox: Some(b),
                poly: None,
            pad_pitch: 0.0,
            max_pin_name_len: 0,
            });
        }
        board
    }
}

// ------------------------------------------------------------------ entry

pub fn parse_bytes(data: &[u8], name: &str) -> Result<Board, String> {
    let raw = deobfuscate(data);
    let bytes: &[u8] = raw.as_deref().unwrap_or(data);
    let text = String::from_utf8_lossy(bytes);
    let head: String = text.chars().take(8000).collect();
    if head.contains("BRDOUT:") && (head.contains("NETS:") || head.contains("PARTS:")) {
        return Ok(parse_brd2(&text));
    }
    if head.contains("var_data:") && head.contains("Format:") {
        return Ok(parse_legacy(&text));
    }
    Err(format!(
        "{name}: not recognised as BRD2 or legacy BRD (missing 'BRDOUT:' / 'var_data:' markers)"
    ))
}

// ------------------------------------------------------------------- BRD2

const BRD2_HEADERS: [&str; 5] = ["BRDOUT", "NETS", "PARTS", "PINS", "NAILS"];

struct Part {
    refdes: String,
    cx: f64,
    cy: f64,
    layer: Layer,
    anchor: i64,
    p1: (f64, f64),
    p2: (f64, f64),
}

/// `^BRDOUT:\s*\d+\s+(-?[\d.]+)\s+(-?[\d.]+)` against one line.
fn match_brdout(line: &str) -> Option<(f64, f64)> {
    let r = line.strip_prefix("BRDOUT:")?;
    let r = r.trim_start_matches(is_ws);
    let nd = r.bytes().take_while(|b| b.is_ascii_digit()).count();
    if nd == 0 {
        return None;
    }
    let r = &r[nd..];
    let r2 = r.trim_start_matches(is_ws);
    if r2.len() == r.len() {
        return None;
    }
    let num = |s: &str| -> (usize, Option<f64>) {
        let neg = s.starts_with('-') as usize;
        let n = s[neg..].bytes().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
        if n == 0 {
            return (0, None);
        }
        (neg + n, s[..neg + n].parse::<f64>().ok())
    };
    let (n1, w) = num(r2);
    n1.checked_sub(1)?;
    let w = w?;
    let r3 = &r2[n1..];
    let r4 = r3.trim_start_matches(is_ws);
    if r4.len() == r3.len() {
        return None;
    }
    let (n2, h) = num(r4);
    if n2 == 0 {
        return None;
    }
    Some((w, h?))
}

fn find_brdout(text: &str) -> Option<(f64, f64)> {
    // re.M: `^` after "\n" only.
    for line in text.split('\n') {
        if line.starts_with("BRDOUT:") {
            if let Some(v) = match_brdout(line) {
                return Some(v);
            }
        }
    }
    None
}

fn parse_brd2(text: &str) -> Board {
    // ---- split into sections
    let mut sections: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut current: Option<&str> = None;
    for raw in splitlines(text) {
        let s = strip(raw);
        if is_comment_or_blank(s) {
            continue;
        }
        let head = s.split(':').next().unwrap_or("");
        if s.contains(':') {
            if let Some(h) = BRD2_HEADERS.iter().find(|h| **h == head) {
                sections.insert(h, Vec::new());
                current = Some(h);
                continue;
            }
        }
        if let Some(c) = current {
            sections.get_mut(c).unwrap().push(s);
        }
    }
    let empty: Vec<&str> = Vec::new();

    // ---- NETS
    let mut nets_by_id: HashMap<i64, String> = HashMap::new();
    for line in sections.get("NETS").unwrap_or(&empty) {
        let end = line.find(is_ws).unwrap_or(line.len());
        let rest = line[end..].trim_start_matches(is_ws);
        if rest.is_empty() {
            continue;
        }
        if let Some(id) = pyint(&line[..end]) {
            nets_by_id.insert(id, strip(rest).to_string());
        }
    }

    // ---- PARTS
    let mut parts: Vec<Part> = Vec::new();
    for line in sections.get("PARTS").unwrap_or(&empty) {
        let t = split_ws(line);
        if t.len() < 7 {
            continue;
        }
        let (Some(p1x), Some(p1y), Some(p2x), Some(p2y), Some(anchor), Some(side)) = (
            pyfloat(t[1]),
            pyfloat(t[2]),
            pyfloat(t[3]),
            pyfloat(t[4]),
            pyint(t[5]),
            pyint(t[6]),
        ) else {
            continue;
        };
        parts.push(Part {
            refdes: t[0].to_string(),
            cx: (p1x + p2x) / 2.0,
            cy: (p1y + p2y) / 2.0,
            layer: if side == 2 { Layer::Bottom } else { Layer::Top },
            anchor,
            p1: (p1x, p1y),
            p2: (p2x, p2y),
        });
    }

    // ---- PINS
    let mut pins_all: Vec<P3> = Vec::new();
    for line in sections.get("PINS").unwrap_or(&empty) {
        let t = split_ws(line);
        if t.len() < 3 {
            continue;
        }
        if let (Some(x), Some(y), Some(n)) = (pyfloat(t[0]), pyfloat(t[1]), pyint(t[2])) {
            pins_all.push((x, y, n));
        }
    }

    // ---- NAILS: probe, x, y, net id, side
    let mut tests: Vec<(f64, f64, Layer, String)> = Vec::new();
    for line in sections.get("NAILS").unwrap_or(&empty) {
        let t = split_ws(line);
        if t.len() < 5 {
            continue;
        }
        if let (Some(x), Some(y), Some(net), Some(side)) = (pyfloat(t[1]), pyfloat(t[2]), pyint(t[3]), pyint(t[4])) {
            let layer = if side == 2 { Layer::Bottom } else { Layer::Top };
            tests.push((x, y, layer, nets_by_id.get(&net).cloned().unwrap_or_default()));
        }
    }

    let start_conv = detect_start_convention(&parts, &pins_all);
    let board_wh = find_brdout(text);

    let n_pins = pins_all.len();
    let mut b = Builder::default();
    let mut prev_eop: i64 = 0;
    for (i, p) in parts.iter().enumerate() {
        let my: Vec<P3> = if start_conv {
            let s = p.anchor.min(n_pins as i64);
            let e = if i + 1 < parts.len() {
                parts[i + 1].anchor.min(n_pins as i64)
            } else {
                n_pins as i64
            };
            if e >= s {
                pins_all[py_slice(n_pins, s, e)].to_vec()
            } else {
                Vec::new()
            }
        } else {
            let e = p.anchor.min(n_pins as i64);
            let v = pins_all[py_slice(n_pins, prev_eop, e)].to_vec();
            prev_eop = e;
            v
        };
        let my = repair_mirrored_pins(my, p.p1, p.p2, board_wh);

        let rel_bbox = [
            p.p1.0.min(p.p2.0) - p.cx,
            p.p1.1.min(p.p2.1) - p.cy,
            p.p1.0.max(p.p2.0) - p.cx,
            p.p1.1.max(p.p2.1) - p.cy,
        ];
        let mut nets: Vec<&str> = Vec::with_capacity(my.len());
        let mut offs = Vec::with_capacity(my.len());
        for &(px, py, nid) in &my {
            offs.push((px - p.cx, py - p.cy));
            nets.push(nets_by_id.get(&nid).map(|s| s.as_str()).unwrap_or(""));
        }
        b.add(
            CompTmp {
                refdes: p.refdes.clone(),
                x: p.cx,
                y: p.cy,
                layer: p.layer,
                rel_bbox,
                pins: offs,
            },
            &nets,
        );
    }
    let mut board = b.finish();
    board.raw_tests = tests;
    board
}

fn repair_mirrored_pins(
    pins: Vec<P3>,
    p1: (f64, f64),
    p2: (f64, f64),
    board_wh: Option<(f64, f64)>,
) -> Vec<P3> {
    let Some((w, h)) = board_wh else { return pins };
    if pins.is_empty() {
        return pins;
    }
    let (x0, x1) = (p1.0.min(p2.0), p1.0.max(p2.0));
    let (y0, y1) = (p1.1.min(p2.1), p1.1.max(p2.1));
    let m = 5.0;
    let inside = |x: f64, y: f64| x0 - m <= x && x <= x1 + m && y0 - m <= y && y <= y1 + m;
    let n = pins.len();
    if pins.iter().filter(|p| inside(p.0, p.1)).count() * 2 >= n {
        return pins;
    }
    let mut best: Option<(usize, Vec<P3>)> = None;
    for (fx, fy) in [(false, true), (true, false), (true, true)] {
        let flipped: Vec<P3> = pins
            .iter()
            .map(|&(x, y, n)| (if fx { w - x } else { x }, if fy { h - y } else { y }, n))
            .collect();
        let hits = flipped.iter().filter(|p| inside(p.0, p.1)).count();
        if hits * 5 >= n * 4 && best.as_ref().map_or(true, |b| hits > b.0) {
            best = Some((hits, flipped));
        }
    }
    match best {
        Some((_, v)) => v,
        None => pins,
    }
}

/// True for the start_of_pins convention, false for end_of_pins.
fn detect_start_convention(parts: &[Part], pins: &[P3]) -> bool {
    if parts.is_empty() {
        return false;
    }
    let n = pins.len() as i64;
    let first = parts[0].anchor;
    let last = parts[parts.len() - 1].anchor;
    if last == n {
        return false;
    }
    if first == 0 && 0 < last && last < n {
        return true;
    }
    let hit_count = |start: bool| -> usize {
        let mut hits = 0usize;
        let mut prev: i64 = 0;
        for (i, p) in parts.iter().enumerate() {
            let slc: &[P3] = if start {
                let s = p.anchor.min(n);
                let e = if i + 1 < parts.len() { parts[i + 1].anchor.min(n) } else { n };
                if e < s {
                    continue;
                }
                &pins[py_slice(pins.len(), s, e)]
            } else {
                let e = p.anchor.min(n);
                let r = py_slice(pins.len(), prev, e);
                prev = e;
                &pins[r]
            };
            let bx0 = p.p1.0.min(p.p2.0) - 5.0;
            let bx1 = p.p1.0.max(p.p2.0) + 5.0;
            let by0 = p.p1.1.min(p.p2.1) - 5.0;
            let by1 = p.p1.1.max(p.p2.1) + 5.0;
            for &(px, py, _) in slc {
                if bx0 <= px && px <= bx1 && by0 <= py && py <= by1 {
                    hits += 1;
                }
            }
        }
        hits
    };
    hit_count(true) > hit_count(false)
}

// ----------------------------------------------------------------- legacy

const LEGACY_HEADERS: [&str; 6] = ["str_length", "var_data", "Format", "Parts", "Pins", "Nails"];

struct LPin {
    x: f64,
    y: f64,
    probe: i64,
    net: String,
}

fn parse_legacy(text: &str) -> Board {
    let mut section: Option<&str> = None;
    let mut parts_raw: Vec<(String, i64, i64)> = Vec::new();
    let mut pins_raw: Vec<LPin> = Vec::new();
    let mut nail_net: HashMap<i64, String> = HashMap::new();

    for raw in splitlines(text) {
        let s = strip(raw);
        if is_comment_or_blank(s) {
            continue;
        }
        let head = s.split(':').next().unwrap_or("");
        if let Some(h) = LEGACY_HEADERS.iter().find(|h| **h == head) {
            section = Some(h);
            continue;
        }
        match section {
            Some("Parts") => {
                let t = split_ws(s);
                if t.len() >= 3 {
                    if let (Some(a), Some(b)) = (pyint(t[1]), pyint(t[2])) {
                        parts_raw.push((t[0].to_string(), a, b));
                    }
                }
            }
            Some("Pins") => {
                let t = split_ws(s);
                if t.len() >= 4 {
                    if let (Some(x), Some(y), Some(probe), Some(_pid)) =
                        (pyfloat(t[0]), pyfloat(t[1]), pyint(t[2]), pyint(t[3]))
                    {
                        let net = if t.len() > 4 { t[4..].join(" ") } else { String::new() };
                        pins_raw.push(LPin { x, y, probe, net });
                    }
                }
            }
            Some("Nails") => {
                let t = split_ws(s);
                if t.len() >= 5 {
                    if let Some(probe) = pyint(t[0]) {
                        let net = t[4..].join(" ");
                        if !net.is_empty() {
                            nail_net.insert(probe, net);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    for p in pins_raw.iter_mut() {
        if p.net.is_empty() {
            if let Some(n) = nail_net.get(&p.probe) {
                p.net = n.clone();
            }
        }
    }

    let n_pins = pins_raw.len();
    let mut b = Builder::default();
    let mut prev_eop: i64 = 0;
    for (name, type_layer, eop) in &parts_raw {
        let e = (*eop).min(n_pins as i64);
        let my = &pins_raw[py_slice(n_pins, prev_eop, e)];
        prev_eop = e;

        let (cx, cy, rel_bbox);
        if !my.is_empty() {
            let mut sx = 0.0;
            let mut sy = 0.0;
            let (mut xmin, mut xmax, mut ymin, mut ymax) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
            for p in my {
                sx += p.x;
                sy += p.y;
                xmin = xmin.min(p.x);
                xmax = xmax.max(p.x);
                ymin = ymin.min(p.y);
                ymax = ymax.max(p.y);
            }
            cx = sx / my.len() as f64;
            cy = sy / my.len() as f64;
            let pad = (xmax - xmin).max(ymax - ymin).max(1.0) * 0.05;
            rel_bbox = [xmin - pad - cx, ymin - pad - cy, xmax + pad - cx, ymax + pad - cy];
        } else {
            cx = 0.0;
            cy = 0.0;
            rel_bbox = [-1.0, -1.0, 1.0, 1.0];
        }
        let layer = if *type_layer == 2 || (*type_layer & 0x18) != 0 {
            Layer::Bottom
        } else {
            Layer::Top
        };
        let offs: Vec<(f64, f64)> = my.iter().map(|p| (p.x - cx, p.y - cy)).collect();
        let nets: Vec<&str> = my.iter().map(|p| p.net.as_str()).collect();
        b.add(
            CompTmp { refdes: name.clone(), x: cx, y: cy, layer, rel_bbox, pins: offs },
            &nets,
        );
    }
    b.finish()
}
