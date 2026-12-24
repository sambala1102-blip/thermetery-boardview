// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! eM-Test Expert .asc set (format / parts / pins / nails) -> Board.
//! Port of `src/parsers/asc_parser.py` (`build_model`); same rules:
//! units are normalised to mils, `(T)`/`(B)` give the layer, pin
//! coordinates are absolute, rotation is already baked in, no-connect
//! nets are dropped and nails on a VIA become single-pin components.

use crate::model::{Board, Component, Layer, Pin, NO_NET};
use std::collections::HashMap;

const MILS_PER_INCH: f64 = 1000.0;
const MILS_PER_MM: f64 = 1000.0 / 25.4;

// ---------------------------------------------------------------- helpers

/// Python `str.splitlines()` for the characters that can occur here.
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut start = 0usize;
    let mut iter = s.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        let is_break = matches!(
            c,
            '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}'
                | '\u{2029}'
        );
        if is_break {
            out.push(&s[start..i]);
            let mut next = i + c.len_utf8();
            if c == '\r' && b.get(next) == Some(&b'\n') {
                iter.next();
                next += 1;
            }
            start = next;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// Split off the first whitespace-delimited token: (token, rest-after-token).
fn token(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let end = s.find(char::is_whitespace).unwrap_or(s.len());
    Some((&s[..end], &s[end..]))
}

/// `-?[\d.]+` as a whole token.
fn num(tok: &str) -> Option<f64> {
    let body = tok.strip_prefix('-').unwrap_or(tok);
    if body.is_empty() || !body.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    tok.parse::<f64>().ok()
}

fn is_digits(tok: &str) -> bool {
    !tok.is_empty() && tok.chars().all(|c| c.is_ascii_digit())
}

pub fn is_connected(net: &str) -> bool {
    !(net.is_empty() || net == "(NC)" || net == "(R)" || net.starts_with("NC__"))
}

fn side_layer(tok: &str) -> Option<Layer> {
    match tok {
        "(T)" => Some(Layer::Top),
        "(B)" => Some(Layer::Bottom),
        _ => None,
    }
}

// ------------------------------------------------------------ line parsers

/// `refdes x y rot grid (T|B) 'device', 'outline'`
fn parse_part_line(line: &str) -> Option<(String, f64, f64, Layer, String)> {
    let (refdes, r) = token(line)?;
    let (xs, r) = token(r)?;
    let (ys, r) = token(r)?;
    let (rot, r) = token(r)?;
    let (_grid, r) = token(r)?;
    let (side, r) = token(r)?;
    let x = num(xs)?;
    let y = num(ys)?;
    num(rot)?;
    let layer = side_layer(side)?;
    // `\s+'([^']*)'\s*,\s*'([^']*)'` (the \s+ before the quote was consumed by token()).
    let r = r.trim_start();
    let r = r.strip_prefix('\'')?;
    let q = r.find('\'')?;
    let device = &r[..q];
    let r = r[q + 1..].trim_start().strip_prefix(',')?.trim_start();
    let r = r.strip_prefix('\'')?;
    r.find('\'')?;
    Some((refdes.to_string(), x, y, layer, device.to_string()))
}

/// `Part IC1    (T)`
fn parse_part_header(line: &str) -> Option<(String, Layer)> {
    let (w, r) = token(line)?;
    if w != "Part" {
        return None;
    }
    // `\s+` is required between "Part" and the name.
    if !r.starts_with(char::is_whitespace) {
        return None;
    }
    let (name, r) = token(r)?;
    if !r.starts_with(char::is_whitespace) {
        return None;
    }
    let (side, _) = token(r)?;
    Some((name.to_string(), side_layer(side)?))
}

/// `1  A1  8.584  5.084  1  P66DETECT  1139`
fn parse_pin_line(line: &str) -> Option<(String, f64, f64, String)> {
    let (idx, r) = token(line)?;
    if !is_digits(idx) {
        return None;
    }
    let (name, r) = token(r)?;
    let (xs, r) = token(r)?;
    let (ys, r) = token(r)?;
    let x = num(xs)?;
    let y = num(ys)?;
    // `\s+\d+\s*(\S*)`: layer digits, optional spaces, then the net.
    let r = r.trim_start();
    let digits = r.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let r = r[digits..].trim_start();
    let net = r.split(char::is_whitespace).next().unwrap_or("");
    Some((name.to_string(), x, y, net.to_string()))
}

/// `$18  0.282  0.967  1  A1  (B)  #60  APORT_B_R  V PIN AC21.1`
fn parse_nail_line(line: &str) -> Option<(String, f64, f64, Layer, String, String)> {
    let (id, r) = token(line)?;
    let d = id.strip_prefix('$')?;
    if !is_digits(d) {
        return None;
    }
    let (xs, r) = token(r)?;
    let (ys, r) = token(r)?;
    let (n1, r) = token(r)?;
    let (_n2, r) = token(r)?;
    let (side, r) = token(r)?;
    let (hash, r) = token(r)?;
    let (net, r) = token(r)?;
    if !is_digits(n1) {
        return None;
    }
    let h = hash.strip_prefix('#')?;
    if !is_digits(h) {
        return None;
    }
    // `(\S+)\s+(.*)$` needs whitespace after the net.
    if !r.starts_with(char::is_whitespace) {
        return None;
    }
    let target = r.trim_start();
    Some((
        id.to_string(),
        num(xs)?,
        num(ys)?,
        side_layer(side)?,
        net.to_string(),
        target.to_string(),
    ))
}

/// Exactly three numeric tokens: `X Y Radius`.
fn parse_outline_line(line: &str) -> Option<(f64, f64, f64)> {
    let (a, r) = token(line)?;
    let (b, r) = token(r)?;
    let (c, r) = token(r)?;
    if !r.trim().is_empty() {
        return None;
    }
    Some((num(a)?, num(b)?, num(c)?))
}

// ---------------------------------------------------------------- scale

/// `\b(INCH|MM)\s+UNITS\b` on the first 2000 chars, upper-cased.
fn find_units(head: &str) -> Option<f64> {
    let chars: Vec<char> = head.chars().collect();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut i = 0;
    while i < chars.len() {
        for (word, scale) in [("INCH", MILS_PER_INCH), ("MM", MILS_PER_MM)] {
            let w: Vec<char> = word.chars().collect();
            if i + w.len() <= chars.len()
                && chars[i..i + w.len()] == w[..]
                && (i == 0 || !is_word(chars[i - 1]))
            {
                let mut j = i + w.len();
                let ws_start = j;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if j > ws_start && chars[j..].starts_with(&['U', 'N', 'I', 'T', 'S'])
                    && (j + 5 >= chars.len() || !is_word(chars[j + 5]))
                {
                    return Some(scale);
                }
            }
        }
        i += 1;
    }
    None
}

fn detect_scale(texts: &HashMap<String, String>, warnings: &mut Vec<String>) -> f64 {
    for name in ["parts", "pins", "format"] {
        if let Some(t) = texts.get(name) {
            let head: String = t.chars().take(2000).collect::<String>().to_uppercase();
            if let Some(s) = find_units(&head) {
                return s;
            }
        }
    }
    warnings.push("no 'INCH units'/'MM units' header found; assuming inches".to_string());
    MILS_PER_INCH
}

// ----------------------------------------------------------------- model

struct PartRow {
    x: f64,
    y: f64,
    layer: Layer,
    device: String,
}

type PinRow = (String, f64, f64, String);

pub fn build_model(texts: &HashMap<String, String>) -> Result<Board, String> {
    let pins_text = texts
        .get("pins")
        .ok_or_else(|| "pins.asc data is missing".to_string())?;
    let mut warnings = Vec::new();
    let scale = detect_scale(texts, &mut warnings);

    // parts: insertion-ordered, later duplicates overwrite in place.
    let mut part_order: Vec<String> = Vec::new();
    let mut part_map: HashMap<String, PartRow> = HashMap::new();
    let has_parts = texts.contains_key("parts");
    if let Some(t) = texts.get("parts") {
        for line in splitlines(t) {
            if let Some((refdes, x, y, layer, device)) = parse_part_line(line) {
                if !part_map.contains_key(&refdes) {
                    part_order.push(refdes.clone());
                }
                part_map.insert(
                    refdes,
                    PartRow { x: x * scale, y: y * scale, layer, device },
                );
            }
        }
    }

    // pins per part, in file order.
    let mut pin_order: Vec<String> = Vec::new();
    let mut pins_by_part: HashMap<String, Vec<PinRow>> = HashMap::new();
    let mut pin_layers: HashMap<String, Layer> = HashMap::new();
    let mut current: Option<String> = None;
    for line in splitlines(pins_text) {
        if let Some((name, layer)) = parse_part_header(line) {
            if !pins_by_part.contains_key(&name) {
                pin_order.push(name.clone());
                pins_by_part.insert(name.clone(), Vec::new());
            }
            pin_layers.insert(name.clone(), layer);
            current = Some(name);
            continue;
        }
        let Some(cur) = &current else { continue };
        if let Some((pn, x, y, net)) = parse_pin_line(line) {
            pins_by_part
                .get_mut(cur)
                .unwrap()
                .push((pn, x * scale, y * scale, net));
        }
    }

    if !has_parts {
        for refdes in &pin_order {
            part_order.push(refdes.clone());
            part_map.insert(
                refdes.clone(),
                PartRow {
                    x: 0.0,
                    y: 0.0,
                    layer: *pin_layers.get(refdes).unwrap_or(&Layer::Top),
                    device: String::new(),
                },
            );
        }
    }

    let mut board = Board::default();
    let mut net_ids: HashMap<String, u32> = HashMap::new();
    let mut intern = |board: &mut Board, net: &str| -> u32 {
        if !is_connected(net) {
            return NO_NET;
        }
        if let Some(&id) = net_ids.get(net) {
            return id;
        }
        let id = board.nets.len() as u32;
        board.nets.push(net.to_string());
        net_ids.insert(net.to_string(), id);
        id
    };

    let empty: Vec<PinRow> = Vec::new();
    for refdes in &part_order {
        let part = &part_map[refdes];
        let my_pins = pins_by_part.get(refdes).unwrap_or(&empty);
        let (cx, cy, bbox) = if my_pins.is_empty() {
            (part.x, part.y, [part.x, part.y, part.x, part.y])
        } else {
            let (mut x0, mut y0, mut x1, mut y1) =
                (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            for p in my_pins {
                x0 = x0.min(p.1);
                x1 = x1.max(p.1);
                y0 = y0.min(p.2);
                y1 = y1.max(p.2);
            }
            ((x0 + x1) / 2.0, (y0 + y1) / 2.0, [x0, y0, x1, y1])
        };
        let comp_idx = board.components.len() as u32;
        let pin_start = board.pins.len() as u32;
        for (name, x, y, net) in my_pins {
            let net = intern(&mut board, net);
            board.pins.push(Pin { name: name.clone().into(), x: *x, y: *y, net, comp: comp_idx });
        }
        board.components.push(Component {
            refdes: refdes.clone(),
            device: part.device.clone().into(),
            shape: format!("_asc_{refdes}").into(),
            x: cx,
            y: cy,
            layer: part.layer,
            pin_start,
            pin_count: my_pins.len() as u32,
            bbox,
            rot: 0.0,
            local_bbox: None,
            poly: None,
            pad_pitch: 0.0,
            max_pin_name_len: 0,
        });
    }

    if has_parts {
        for refdes in &pin_order {
            if !part_map.contains_key(refdes) {
                warnings.push(format!("pins.asc part '{refdes}' missing from parts.asc"));
            }
        }
    }

    if let Some(t) = texts.get("nails") {
        add_via_nails(&mut board, t, scale, &mut intern);
    }

    if let Some(t) = texts.get("format") {
        let (segs, has_arcs) = parse_outline(t, scale);
        board.outline = segs;
        if has_arcs {
            warnings.push("format.asc contains arc radii; rendered as straight chords".to_string());
        }
    }
    board.warnings = warnings;
    Ok(board)
}

fn add_via_nails(
    board: &mut Board,
    text: &str,
    scale: f64,
    intern: &mut impl FnMut(&mut Board, &str) -> u32,
) {
    // Nail ids repeat in real files; like the Python dict, a later row
    // replaces an earlier one but keeps the earlier row's position.
    let mut order: Vec<String> = Vec::new();
    let mut rows: HashMap<String, (f64, f64, Layer, u32)> = HashMap::new();
    for line in splitlines(text) {
        let Some((nail, x, y, layer, net, target)) = parse_nail_line(line) else { continue };
        let upper = target.to_uppercase();
        let mut toks: Vec<&str> = upper.split_whitespace().collect();
        if toks.first() == Some(&"V") {
            toks.remove(0);
        }
        if toks.first() != Some(&"VIA") {
            // a nail on a component pin: shown only if it lies outside the part
            board.raw_tests.push((x * scale, y * scale, layer, net));
            continue;
        }
        let net = intern(board, &net);
        if !rows.contains_key(&nail) {
            order.push(nail.clone());
        }
        rows.insert(nail, (x * scale, y * scale, layer, net));
    }
    for nail in order {
        let (px, py, layer, net) = rows[&nail];
        if board.components.iter().any(|c| c.refdes == nail) {
            board
                .warnings
                .push(format!("nail {nail} clashes with a part refdes; skipped"));
            continue;
        }
        let comp_idx = board.components.len() as u32;
        let pin_start = board.pins.len() as u32;
        board.pins.push(Pin { name: "1".to_string().into(), x: px, y: py, net, comp: comp_idx });
        board.components.push(Component {
            shape: format!("_asc_nail_{nail}").into(),
            refdes: nail,
            device: "ICT nail (via)".to_string().into(),
            x: px,
            y: py,
            layer,
            pin_start,
            pin_count: 1,
            bbox: [px, py, px, py],
            rot: 0.0,
            local_bbox: None,
            poly: None,
            pad_pitch: 0.0,
            max_pin_name_len: 0,
        });
    }
}

fn parse_outline(text: &str, scale: f64) -> (Vec<[f64; 4]>, bool) {
    let mut segs = Vec::new();
    let mut prev: Option<(f64, f64)> = None;
    let mut has_arcs = false;
    for line in splitlines(text) {
        if line.trim().is_empty() {
            prev = None;
            continue;
        }
        let Some((x, y, radius)) = parse_outline_line(line) else {
            prev = None;
            continue;
        };
        if radius != 0.0 {
            has_arcs = true;
        }
        let pt = (x * scale, y * scale);
        if let Some(p) = prev {
            if p != pt {
                segs.push([p.0, p.1, pt.0, pt.1]);
            }
        }
        prev = Some(pt);
    }
    (segs, has_arcs)
}

const MEMBERS: [&str; 5] = ["format", "parts", "pins", "nails", "nets"];

fn member_and_prefix(stem: &str) -> Option<(&'static str, String)> {
    for m in MEMBERS {
        if stem == m {
            return Some((m, String::new()));
        }
        if let Some(pre) = stem.strip_suffix(&format!("_{m}")) {
            return Some((m, pre.to_string()));
        }
    }
    None
}

/// Locate the .asc member files for a directory or one member file, like
/// `_locate_members` in asc_parser.py.
fn locate_members(path: &std::path::Path) -> HashMap<String, std::path::PathBuf> {
    let dir = if path.is_dir() { path.to_path_buf() } else { path.parent().map(|p| p.to_path_buf()).unwrap_or_default() };
    let mut groups: HashMap<String, HashMap<String, std::path::PathBuf>> = HashMap::new();
    let mut entries: Vec<std::path::PathBuf> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(_) => return HashMap::new(),
    };
    entries.sort();
    for e in entries {
        let is_asc = e.extension().map(|x| x.to_string_lossy().to_lowercase() == "asc").unwrap_or(false);
        if !is_asc {
            continue;
        }
        let stem = e.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        if let Some((m, pre)) = member_and_prefix(&stem) {
            groups.entry(pre).or_default().entry(m.to_string()).or_insert(e);
        }
    }
    if groups.is_empty() {
        return HashMap::new();
    }
    if !path.is_dir() {
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        if let Some((_, pre)) = member_and_prefix(&stem) {
            return groups.remove(&pre).unwrap_or_default();
        }
    }
    if let Some(g) = groups.remove("") {
        return g;
    }
    let mut best: Option<(String, HashMap<String, std::path::PathBuf>)> = None;
    for (k, v) in groups {
        let better = match &best {
            None => true,
            Some((bk, bv)) => (v.len(), &k) > (bv.len(), bk),
        };
        if better {
            best = Some((k, v));
        }
    }
    best.map(|b| b.1).unwrap_or_default()
}

/// Parse an eM-Test Expert .asc set from a directory or a member file.
pub fn parse_path(path: &std::path::Path) -> Result<Board, String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let members = locate_members(path);
    if !members.contains_key("parts") || !members.contains_key("pins") {
        return Err(format!("{name}: not an eM-Test Expert boardview set (need parts.asc + pins.asc in the same directory)"));
    }
    let mut texts = HashMap::new();
    for (k, p) in members {
        let bytes = std::fs::read(&p).map_err(|e| format!("{name}: {e}"))?;
        texts.insert(k, String::from_utf8_lossy(&bytes).into_owned());
    }
    build_model(&texts)
}
