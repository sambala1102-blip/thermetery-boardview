// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Cadence Allegro 16.6 and 17.2 binary `.brd`: only what a boardview needs, that is
//! components (name, side), their pins (number, position) and net names.
//! Copper, vias, shapes, texts and rules are stepped over.
//!
//! Format knowledge comes from KiCad's Allegro importer documentation; this
//! reader is written independently.
//!
//! The file is a header, a string table at 0x1200 and then a run of blocks,
//! each a type byte plus a body whose length depends on the type. There is no
//! index, so every block must be sized correctly to reach the next one.

use crate::model::{Board, Component, Layer, Pin, NO_NET};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const MAGIC_166: u32 = 0x0013_1500;
/// Releases 17.2 to 17.3 share one block layout.
const MAGICS_172: std::ops::RangeInclusive<u32> = 0x0014_0400..=0x0014_0700;
const STRINGS_AT: usize = 0x1200;
/// Longest name kept; a damaged pointer must not copy megabytes per pin.
const MAX_NAME: usize = 256;

/// True for any Allegro binary board, supported version or not. Text `.brd`
/// formats cannot start with these bytes.
pub fn is_allegro(data: &[u8]) -> bool {
    matches!(data, [_, _, v, 0x00, ..] if (0x13..=0x16).contains(v))
}

fn u16_at(d: &[u8], p: usize) -> Option<usize> {
    let b = d.get(p..p.checked_add(2)?)?;
    Some(u16::from_le_bytes([b[0], b[1]]) as usize)
}

fn u32_at(d: &[u8], p: usize) -> Option<u32> {
    let b = d.get(p..p.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn align4(n: usize) -> usize {
    n.saturating_add(3) & !3
}

/// Word `i` of the block starting at `at` (word 0 follows the 4-byte tag).
fn word(d: &[u8], at: usize, i: usize) -> u32 {
    u32_at(d, at + 4 + 4 * i).unwrap_or(0)
}

/// Offset just past the block that starts at `at`, or None if its type or
/// contents make no sense. 17.x files (`v17`) carry extra words in many types.
fn block_end(d: &[u8], at: usize, x27_end: usize, v17: bool) -> Option<usize> {
    const W: usize = 4;
    let b = at + 4;
    let words = |n: usize| Some(b + n * W);
    // `n` words in 16.6, `n + more` in 17.x.
    let grown = |n: usize, more: usize| words(n + if v17 { more } else { 0 });
    // Extra bytes a 17.x block has before the field being read.
    let pad = |n: usize| if v17 { n * W } else { 0 };
    // `count` items of `size` bytes each, after a `head`-byte fixed part.
    let list = |head: usize, count: usize, size: usize| count.checked_mul(size)?.checked_add(b + head);
    match *d.get(at)? {
        0x01 => grown(19, 1),
        0x03 => {
            let sub = *d.get(b + 8 + pad(1))?;
            let size = u16_at(d, b + 10 + pad(1))?;
            let q = b + 12 + pad(2);
            match sub {
                0x65 => Some(q),
                0x64 | 0x66 | 0x67 | 0x6A => Some(q + 4),
                0x69 => Some(q + 8),
                0x68 | 0x6B | 0x6D | 0x6E | 0x6F | 0x71 | 0x73 | 0x78 => Some(q + align4(size)),
                0x6C => (u32_at(d, q)? as usize).checked_mul(4)?.checked_add(q + 4),
                0x70 | 0x74 => Some(align4(q + 4 + u16_at(d, q + 2)? + 4 * u16_at(d, q)?)),
                0xF6 => Some(q + 80),
                _ if size == 4 || size == 8 => Some(q + size),
                _ => None,
            }
        }
        0x04 => words(4),
        0x05 => grown(14, 2),
        0x06 => grown(8, 1),
        0x07 => grown(9, 2),
        0x08 => grown(5, 2),
        0x09 => grown(10, 1),
        0x0A => grown(16, 1),
        0x0C => grown(13, 2),
        0x0D => grown(9, 1),
        0x0E => grown(14, 2),
        0x0F => grown(13, 1),
        0x10 => grown(7, 1),
        0x11 => words(5),
        0x12 => words(6),
        0x14 => grown(7, 1),
        0x15..=0x17 => grown(9, 1),
        0x1A => words(21),
        0x1B => grown(13, 1),
        0x1C => {
            // Fixed header, then one record per drawn pad shape, then `n` extras.
            let n = *d.get(at + 2)? as usize;
            let layers = u16_at(d, b + if v17 { 40 } else { 46 })?;
            Some(if v17 {
                b + 188 + (21 + 4 * layers) * 36 + n * 40
            } else {
                let shapes = 11 + 3 * layers;
                b + 84 + shapes * 24 + (shapes - 1) * 4 + n * 32
            })
        }
        0x1D => Some(b + 20 + 56 * u16_at(d, b + 18)? + 256 * u16_at(d, b + 16)? + pad(1)),
        0x1E => list(20 + pad(1), align4(u32_at(d, b + 16)? as usize), 1),
        0x1F => Some(b + 28 + pad(1) + 280 * u16_at(d, b + 22)?),
        0x20 => words(9),
        0x21 => (u32_at(d, b)? as usize).checked_add(at),
        0x22 => grown(9, 1),
        0x23 => words(20),
        0x24 => grown(12, 1),
        0x26 => grown(4, 1),
        0x27 => x27_end.checked_sub(1),
        0x28 => grown(16, 2),
        0x29 => words(13),
        0x2A => Some(b + 4 + 12 * u16_at(d, at + 2)?),
        0x2B => grown(17, 1),
        0x2C => grown(8, 2),
        0x2D => grown(15, 2),
        0x2E => grown(8, 1),
        0x2F => words(7),
        0x30 => grown(10, 3),
        0x31 => Some(b + 20 + align4(u16_at(d, b + 18)?)),
        0x32 => grown(18, 2),
        0x33 => grown(17, 2),
        0x34 => grown(7, 1),
        0x35 => Some(b + 120),
        0x36 => {
            let item = match u16_at(d, at + 2)? {
                0x02 => 100 + pad(2),
                0x03 => 32 + pad(8),
                0x05 => 28,
                0x06 => if v17 { 8 } else { 208 },
                0x08 => 32 + pad(8),
                0x0B => 1016,
                0x0C => 232,
                0x0D => 200,
                0x0F => 20,
                0x10 => 108,
                0x12 => 1052,
                _ => return None,
            };
            list(24 + pad(1), u32_at(d, b + 8 + pad(1))? as usize, item)
        }
        0x37 => list(24, u32_at(d, b + 12)? as usize, 4),
        0x38 => words(12),
        0x39 => Some(b + 3 * W + 44),
        0x3A => words(3),
        0x3B => list(172 + pad(1), align4(u32_at(d, b)? as usize), 1),
        0x3C => list(8, u32_at(d, b + 4)? as usize, 4),
        0x3E => words(10),
        _ => None,
    }
}

/// The blocks we follow pointers into: key -> offset.
#[derive(Default)]
struct Blocks {
    net_assign: HashMap<u32, usize>, // 0x04
    comp_inst: HashMap<u32, usize>,  // 0x07
    pad: HashMap<u32, usize>,        // 0x0D
    net: HashMap<u32, usize>,        // 0x1B
    placed_pad: HashMap<u32, usize>, // 0x32
    footprints: Vec<usize>,          // 0x2D, in file order
}

/// "A2" before "A10", "2" before "10".
fn natural_key(s: &str) -> (&str, u64) {
    let head = s.trim_end_matches(|c: char| c.is_ascii_digit());
    (head, s[head.len()..].parse().unwrap_or(0))
}

pub fn parse_bytes(data: &[u8], name: &str) -> Result<Board, String> {
    let magic = u32_at(data, 0).unwrap_or(0) & 0xFFFF_FF00;
    let v17 = MAGICS_172.contains(&magic);
    if !v17 && magic != MAGIC_166 {
        return Err(format!("{name}: only Allegro 16.6 and 17.2 boards are supported so far (this file is another version)"));
    }
    let damaged = || format!("{name}: Allegro file is damaged or cut short");

    // Header fields after the 60-byte version string that ends at 0x134.
    let units = *data.get(0x180).ok_or_else(damaged)?;
    let x27_end = u32_at(data, 0x18C).ok_or_else(damaged)? as usize;
    let string_count = u32_at(data, 0x194).ok_or_else(damaged)? as usize;
    let divisor = u32_at(data, 0x26C).ok_or_else(damaged)?;
    let unit_mils = match units {
        1 => 1.0,
        2 => 1000.0,
        3 => 1000.0 / 25.4,
        4 => 10_000.0 / 25.4,
        5 => 1.0 / 25.4,
        _ => return Err(damaged()),
    };
    if divisor == 0 {
        return Err(damaged());
    }
    let scale = unit_mils / f64::from(divisor);

    let mut strings: HashMap<u32, (usize, usize)> = HashMap::new();
    let mut p = STRINGS_AT;
    for _ in 0..string_count {
        let id = u32_at(data, p).ok_or_else(damaged)?;
        let text = data.get(p + 4..).ok_or_else(damaged)?;
        let len = text.iter().position(|&c| c == 0).ok_or_else(damaged)?;
        strings.insert(id, (p + 4, len));
        p = align4(p + 4 + len + 1);
    }
    let string = |id: u32| -> String {
        strings
            .get(&id)
            .map(|&(at, len)| data[at..at + len.min(MAX_NAME)].iter().map(|&c| c as char).collect())
            .unwrap_or_default()
    };

    let mut blocks = Blocks::default();
    while p < data.len() && data[p] != 0 {
        let end = block_end(data, p, x27_end, v17).filter(|&e| e > p && e <= data.len()).ok_or_else(damaged)?;
        let key = u32_at(data, p + 4).unwrap_or(0);
        match data[p] {
            0x04 => {
                blocks.net_assign.insert(key, p);
            }
            0x07 => {
                blocks.comp_inst.insert(key, p);
            }
            0x0D => {
                blocks.pad.insert(key, p);
            }
            0x1B => {
                blocks.net.insert(key, p);
            }
            0x32 => {
                blocks.placed_pad.insert(key, p);
            }
            0x2D => blocks.footprints.push(p),
            _ => {}
        }
        p = end;
    }

    // Word positions that moved in 17.x.
    let (refdes_word, inst_word, first_pad_word) = if v17 { (6, 9, 11) } else { (4, 2, 9) };
    let (next_pad_word, pad_word, box_word) = if v17 { (5, 8, 16) } else { (4, 7, 14) };

    let mut board = Board::default();
    let mut net_ids: HashMap<u32, u32> = HashMap::new(); // net block key -> index
    let mut seen: HashSet<u32> = HashSet::new(); // pads already taken
    let mut pins: Vec<(String, f64, f64, u32)> = Vec::new();
    let empty: Arc<str> = Arc::from("");
    for &at in &blocks.footprints {
        let refdes = blocks.comp_inst.get(&word(data, at, inst_word)).map(|&i| string(word(data, i, refdes_word))).unwrap_or_default();
        if refdes.is_empty() {
            continue;
        }
        pins.clear();
        let mut key = word(data, at, first_pad_word);
        while let Some(&q) = blocks.placed_pad.get(&key) {
            if !seen.insert(key) {
                break; // end of a damaged, looping list
            }
            let number = blocks.pad.get(&word(data, q, pad_word)).map(|&i| string(word(data, i, 1))).unwrap_or_default();
            // Bounding box of the pad in board coordinates.
            let corner = |i: usize| f64::from(word(data, q, box_word + i) as i32) * scale;
            let x = (corner(0) + corner(2)) / 2.0;
            let y = (corner(1) + corner(3)) / 2.0;
            let mut net = NO_NET;
            if let Some(&a) = blocks.net_assign.get(&word(data, q, 2)) {
                let net_key = word(data, a, 2);
                if let Some(&i) = net_ids.get(&net_key) {
                    net = i;
                } else if let Some(&n) = blocks.net.get(&net_key) {
                    let text = string(word(data, n, 2));
                    if !text.is_empty() {
                        net = board.nets.len() as u32;
                        board.nets.push(text);
                        net_ids.insert(net_key, net);
                    }
                }
            }
            pins.push((number, x, y, net));
            key = word(data, q, next_pad_word);
        }
        if pins.is_empty() {
            continue;
        }
        pins.sort_by(|a, b| natural_key(&a.0).cmp(&natural_key(&b.0)));

        let ci = board.components.len() as u32;
        let pin_start = board.pins.len() as u32;
        let mut bbox = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for (number, x, y, net) in &pins {
            bbox = [bbox[0].min(*x), bbox[1].min(*y), bbox[2].max(*x), bbox[3].max(*y)];
            board.pins.push(Pin { name: number.as_str().into(), x: *x, y: *y, net: *net, comp: ci });
        }
        board.components.push(Component {
            refdes,
            device: empty.clone(),
            shape: empty.clone(),
            x: (bbox[0] + bbox[2]) / 2.0,
            y: (bbox[1] + bbox[3]) / 2.0,
            layer: if data[at + 2] == 0 { Layer::Top } else { Layer::Bottom },
            pin_start,
            pin_count: pins.len() as u32,
            bbox,
            rot: 0.0,
            local_bbox: None,
            poly: None,
            pad_pitch: 0.0,
            max_pin_name_len: 0,
        });
    }
    if board.components.is_empty() {
        return Err(format!("{name}: no components found in this Allegro file"));
    }
    Ok(board)
}
