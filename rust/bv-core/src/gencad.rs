// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! GENCAD 1.4 `.cad` parser (port of src/parsers/gencad_parser.py).
//!
//! Reads $COMPONENTS, $SIGNALS and $SHAPES (everything else, including
//! $BOARD, $TRACKS and $ROUTES, is ignored exactly as the Python parser
//! does for the model it returns). Flattened-placement normalisation and
//! the MIRRORY ("<shape>@MY", x negated before rotation) handling follow
//! the Python code line by line. Pins in the resulting `Board` are
//! absolute: `pos + R(rotation) * pin_offset`, with the same convention
//! the viewer uses (`x' = dx*cos - dy*sin`, `y' = dx*sin + dy*cos`).
//! `Component.x/y` is the PLACE position (after flattening), like the
//! Python `Component.x/y`; the bbox is the extent of the absolute pins.

use crate::asc::splitlines;
use crate::model::{Board, Component, Layer, Pin, NO_NET};
use std::collections::HashMap;

/// Python `str.isspace` (differs from char::is_whitespace on \x1c-\x1f).
fn is_py_ws(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

fn tokens(s: &str) -> Vec<&str> {
    s.split(is_py_ws).filter(|t| !t.is_empty()).collect()
}

/// Python `float(str)` for a whitespace-free token.
fn py_float(s: &str) -> Option<f64> {
    if s.contains('_') {
        let b = s.as_bytes();
        for (i, &c) in b.iter().enumerate() {
            if c == b'_'
                && !(i > 0 && b[i - 1].is_ascii_digit() && b.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
            {
                return None;
            }
        }
        return s.replace('_', "").parse::<f64>().ok();
    }
    s.parse::<f64>().ok()
}

/// `line[n:]` by characters.
fn skip_chars(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[i..],
        None => "",
    }
}

fn strip_py(s: &str) -> &str {
    s.trim_matches(is_py_ws)
}

struct Comp {
    refdes: String,
    x: f64,
    y: f64,
    layer: String,
    rotation: f64,
    shape: String,
    device: String,
}

impl Comp {
    fn new(refdes: &str) -> Self {
        Comp {
            refdes: refdes.to_string(),
            x: 0.0,
            y: 0.0,
            layer: "TOP".to_string(),
            rotation: 0.0,
            shape: String::new(),
            device: String::new(),
        }
    }
}

struct Shape {
    pins: Vec<(String, f64, f64)>,
}

#[derive(PartialEq)]
enum Sec {
    None,
    Components,
    Signals,
    Shapes,
    Devices,
    Other,
}

pub fn parse_bytes(data: &[u8], _name: &str) -> Result<Board, String> {
    // Python: read_text(encoding="utf-8", errors="replace") (universal
    // newlines, which splitlines() already treats equivalently).
    let text = String::from_utf8_lossy(data);

    let mut comps: Vec<Comp> = Vec::new();
    let mut comp_idx: HashMap<String, usize> = HashMap::new();
    let mut signals: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut sig_idx: HashMap<String, usize> = HashMap::new();
    let mut shapes: HashMap<String, Shape> = HashMap::new();
    let mut mirrored: Vec<String> = Vec::new();
    // $DEVICES: `DEVICE name` followed by `PART description`.
    let mut device_desc: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut cur_device = String::new();

    let mut section = Sec::None;
    let mut cur_comp: Option<Comp> = None;
    let mut cur_signal: Option<usize> = None;
    let mut cur_shape: Option<(String, Shape)> = None;

    macro_rules! flush_component {
        () => {
            if let Some(c) = cur_comp.take() {
                if !c.refdes.is_empty() {
                    match comp_idx.get(&c.refdes) {
                        Some(&i) => comps[i] = c,
                        None => {
                            comp_idx.insert(c.refdes.clone(), comps.len());
                            comps.push(c);
                        }
                    }
                }
            }
        };
    }
    macro_rules! flush_shape {
        () => {
            if let Some((name, s)) = cur_shape.take() {
                if !name.is_empty() {
                    shapes.insert(name, s);
                }
            }
        };
    }

    for raw in splitlines(&text) {
        let line = raw.trim_end_matches(is_py_ws);
        if line.is_empty() {
            continue;
        }
        if line.starts_with("$END") {
            flush_component!();
            flush_shape!();
            cur_signal = None;
            section = Sec::None;
            continue;
        }
        if line.starts_with('$') {
            flush_component!();
            flush_shape!();
            cur_signal = None;
            section = match strip_py(&line[1..]) {
                "COMPONENTS" => Sec::Components,
                "SIGNALS" => Sec::Signals,
                "SHAPES" => Sec::Shapes,
                "DEVICES" => Sec::Devices,
                _ => Sec::Other,
            };
            continue;
        }

        match section {
            Sec::Components => {
                let t = tokens(line);
                if t.is_empty() {
                    continue;
                }
                let kw = t[0];
                if kw == "COMPONENT" {
                    flush_component!();
                    cur_comp = Some(Comp::new(t.get(1).copied().unwrap_or("")));
                } else if let Some(c) = cur_comp.as_mut() {
                    if kw == "PLACE" && t.len() >= 3 {
                        // x is assigned before y is parsed (as in Python).
                        if let Some(x) = py_float(t[1]) {
                            c.x = x;
                            if let Some(y) = py_float(t[2]) {
                                c.y = y;
                            }
                        }
                    } else if kw == "LAYER" && t.len() >= 2 {
                        c.layer = t[1].to_string();
                    } else if kw == "ROTATION" && t.len() >= 2 {
                        if let Some(r) = py_float(t[1]) {
                            c.rotation = r;
                        }
                    } else if kw == "SHAPE" && t.len() >= 2 {
                        c.shape = t[1].to_string();
                        if t[2..].iter().any(|s| s.to_uppercase() == "MIRRORY") {
                            mirrored.push(c.refdes.clone());
                        }
                    } else if kw == "DEVICE" && t.len() >= 2 {
                        c.device = t[1].to_string();
                    }
                }
            }
            Sec::Signals => {
                let t = tokens(line);
                if t.is_empty() {
                    continue;
                }
                if t[0] == "SIGNAL" {
                    let name = strip_py(skip_chars(line, 6)).to_string();
                    let i = match sig_idx.get(&name) {
                        Some(&i) => i,
                        None => {
                            sig_idx.insert(name.clone(), signals.len());
                            signals.push((name, Vec::new()));
                            signals.len() - 1
                        }
                    };
                    cur_signal = Some(i);
                } else if t[0] == "NODE" && t.len() >= 3 {
                    if let Some(i) = cur_signal {
                        signals[i].1.push((t[1].to_string(), t[2].to_string()));
                    }
                }
            }
            Sec::Devices => {
                let t = tokens(line);
                if t.len() >= 2 && t[0] == "DEVICE" {
                    cur_device = t[1].to_string();
                } else if !t.is_empty() && t[0] == "PART" && !cur_device.is_empty() {
                    let desc = line.trim_start().strip_prefix("PART").unwrap_or("").trim();
                    if !desc.is_empty() {
                        device_desc.insert(cur_device.clone(), desc.to_string());
                    }
                }
            }
            Sec::Shapes => {
                let t = tokens(line);
                if t.is_empty() {
                    continue;
                }
                if t[0] == "SHAPE" {
                    flush_shape!();
                    let name = strip_py(skip_chars(line, 5)).to_string();
                    cur_shape = Some((name, Shape { pins: Vec::new() }));
                } else if t[0] == "PIN" && t.len() >= 5 {
                    if let Some((_, s)) = cur_shape.as_mut() {
                        if let (Some(x), Some(y)) = (py_float(t[3]), py_float(t[4])) {
                            s.pins.push((t[1].to_string(), x, y));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    flush_component!();
    flush_shape!();

    normalize_flattened(&mut comps, &mut shapes);
    apply_mirrored(&mut comps, &comp_idx, &mut shapes, &mirrored);

    // ---- build the Board
    let mut board = Board::default();
    let mut pin_net: HashMap<(&str, &str), u32> = HashMap::new();
    for (ni, (name, nodes)) in signals.iter().enumerate() {
        board.nets.push(name.clone());
        for (r, p) in nodes {
            pin_net.insert((r.as_str(), p.as_str()), ni as u32);
        }
    }

    for c in &comps {
        let comp_i = board.components.len() as u32;
        let pin_start = board.pins.len() as u32;
        let theta = c.rotation.to_radians();
        let (ct, st) = (theta.cos(), theta.sin());
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        if let Some(s) = shapes.get(&c.shape) {
            for (pn, dx, dy) in &s.pins {
                let wx = c.x + dx * ct - dy * st;
                let wy = c.y + dx * st + dy * ct;
                x0 = x0.min(wx);
                x1 = x1.max(wx);
                y0 = y0.min(wy);
                y1 = y1.max(wy);
                let net = pin_net.get(&(c.refdes.as_str(), pn.as_str())).copied().unwrap_or(NO_NET);
                board.pins.push(Pin { name: pn.clone().into(), x: wx, y: wy, net, comp: comp_i });
            }
        }
        let n = board.pins.len() as u32 - pin_start;
        let bbox = if n == 0 { [c.x, c.y, c.x, c.y] } else { [x0, y0, x1, y1] };
        board.components.push(Component {
            shape: c.shape.clone().into(),
            refdes: c.refdes.clone(),
            device: device_desc.get(&c.device).cloned().unwrap_or_else(|| c.device.clone()).into(),
            x: c.x,
            y: c.y,
            layer: if c.layer == "BOTTOM" { Layer::Bottom } else { Layer::Top },
            pin_start,
            pin_count: n,
            bbox,
            rot: c.rotation,
            local_bbox: None,
            poly: None,
            pad_pitch: 0.0,
            max_pin_name_len: 0,
        });
    }
    Ok(board)
}

fn apply_mirrored(
    comps: &mut [Comp],
    comp_idx: &HashMap<String, usize>,
    shapes: &mut HashMap<String, Shape>,
    mirrored: &[String],
) {
    for refdes in mirrored {
        let Some(&i) = comp_idx.get(refdes) else { continue };
        let comp = &mut comps[i];
        if comp.shape.is_empty() || comp.shape.ends_with("@MY") {
            continue;
        }
        let Some(shape) = shapes.get(&comp.shape) else { continue };
        let name = format!("{}@MY", comp.shape);
        if !shapes.contains_key(&name) {
            let pins = shape.pins.iter().map(|(n, x, y)| (n.clone(), -*x, *y)).collect();
            shapes.insert(name.clone(), Shape { pins });
        }
        comp.shape = name;
    }
}

fn normalize_flattened(comps: &mut [Comp], shapes: &mut HashMap<String, Shape>) {
    if comps.is_empty() || shapes.is_empty() {
        return;
    }
    let mut refcount: HashMap<&str, usize> = HashMap::new();
    for c in comps.iter() {
        if !c.shape.is_empty() {
            *refcount.entry(c.shape.as_str()).or_insert(0) += 1;
        }
    }
    let single: Vec<bool> = comps
        .iter()
        .map(|c| !c.shape.is_empty() && refcount.get(c.shape.as_str()) == Some(&1))
        .collect();
    let mut rewritten: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (i, comp) in comps.iter_mut().enumerate() {
        if comp.x.abs() > 1e-6 || comp.y.abs() > 1e-6 {
            continue;
        }
        if !single[i] || rewritten.contains(&comp.shape) {
            continue;
        }
        let Some(shape) = shapes.get_mut(&comp.shape) else { continue };
        if shape.pins.is_empty() {
            continue;
        }
        // Python min()/max(): keep the first, replace only on strict compare.
        let (mut minx, mut maxx) = (shape.pins[0].1, shape.pins[0].1);
        let (mut miny, mut maxy) = (shape.pins[0].2, shape.pins[0].2);
        for p in &shape.pins[1..] {
            if p.1 < minx {
                minx = p.1;
            }
            if p.1 > maxx {
                maxx = p.1;
            }
            if p.2 < miny {
                miny = p.2;
            }
            if p.2 > maxy {
                maxy = p.2;
            }
        }
        let cx = (minx + maxx) / 2.0;
        let cy = (miny + maxy) / 2.0;
        if cx * cx + cy * cy < 100.0 * 100.0 {
            continue;
        }
        comp.x = cx;
        comp.y = cy;
        for p in shape.pins.iter_mut() {
            p.1 -= cx;
            p.2 -= cy;
        }
        rewritten.insert(comp.shape.clone());
    }
}
