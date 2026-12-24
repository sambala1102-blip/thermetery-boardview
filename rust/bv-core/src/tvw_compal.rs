// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Compal/Lenovo `.tvw` variant (port of `src/tvw_compal.py`, pure-Python
//! reference path; see that file and TVW_FORMAT.html for the byte layouts).
//!
//! Chips come from the "Region 3" records, pin positions from the master
//! footprint pool, layers from a three-source chain and pin nets from an
//! exact-coordinate match against the 19-byte layer pad records.

use crate::model::{Board, Component, Layer, Pin, NO_NET};
use crate::tvw::{decode_refdes, find_chip_headers, find_sub};
use std::collections::{HashMap, HashSet};

const R1_SIGNATURE: [u8; 8] = [0xb8, 0x0b, 0x00, 0x00, 0x2c, 0x01, 0x00, 0x00];
const MASTER_SIGNATURE: [u8; 9] = [0, 0, 0, 0, 0, 0, 0, 0, 1];
// T480 layout, tried first and kept only if it validates.
const MASTER_POOL_START_HINT: usize = 0xbd0000;
const R3_SEARCH_START: usize = 0xa00000;
const R3_SEARCH_END: usize = 0xc00000;
const NET_SEARCH_START: usize = 0xa00000;
const NET_SEARCH_END: usize = 0xc40000;
const LAYOUT_MIN_FP_AGREEMENT: f64 = 0.9;
const TEST_POINT_FP_IDS: [i32; 6] = [235, 236, 237, 238, 239, 240];
const PINLESS_MARKER_CLASSES: [u32; 2] = [18, 29];
/// How far (file units) a pin of a part placed at an odd angle may sit from
/// its pad: the file stores whole-degree angles and rounded coordinates.
const ODD_ANGLE_PAD_TOL: i32 = 40;
/// Python: `range(20, 9)` cap-section layer byte offsets, in preference order.
const CAP_LAYER_OFFSETS: [usize; 2] = [20, 9];

struct Master {
    name: String,
    pin_locals: Vec<(i32, i32)>,
}

struct Chip {
    refdes: String,
    y: i32,
    x: i32,
    f2: i32,
    f3: i32,
    rot: i32,
    fp_id: i32,
    class: u32,
    device_value: String,
    fp_name: String,
    /// (master pin index, displayed pin number)
    pins: Vec<(i64, u32)>,
}

fn printable(s: &[u8]) -> bool {
    s.iter().all(|&b| (0x20..0x7f).contains(&b))
}

fn text(s: &[u8]) -> String {
    s.iter().map(|&b| b as char).collect()
}

fn u32_le(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}

fn i32_le(d: &[u8], o: usize) -> i32 {
    u32_le(d, o) as i32
}

/// A refdes that is really a pin sub-record: `H<n>`, `FL<n>`, `FLJ<n>`.
fn is_pin_pattern(s: &str) -> bool {
    ["FLJ", "FL", "H"].iter().any(|p| {
        s.strip_prefix(p).is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn is_refdes(s: &[u8]) -> bool {
    !s.is_empty()
        && s[0].is_ascii_alphabetic()
        && s.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

// ------------------------------------------------------------ master pool

/// Every `(offset, name_len, name)` from `start` on whose signature is
/// followed by a plausible footprint name.
fn master_candidates(data: &[u8], start: usize) -> Vec<(usize, usize, String)> {
    let mut raw = Vec::new();
    let mut i = start;
    let end = data.len().saturating_sub(12);
    while i < end {
        let Some(p) = find_sub(&data[..(end + 9).min(data.len())], &MASTER_SIGNATURE, i) else { break };
        i = p;
        if i >= end {
            break;
        }
        let l = data[i + 9] as usize;
        if (3..=80).contains(&l) {
            if let Some(n) = data.get(i + 10..i + 10 + l).filter(|n| printable(n)) {
                raw.push((i, l, text(n)));
                i += 10 + l;
                continue;
            }
        }
        i += 1;
    }
    raw
}

/// Per-pin local coordinates: runs of `ff ff ff ff` sentinels 19 bytes apart.
fn master_pins(data: &[u8], start: usize, end: usize) -> Vec<(i32, i32)> {
    let end = end.min(data.len());
    let mut s = Vec::new();
    let mut pos = start;
    while pos < end {
        let Some(i) = find_sub(&data[..end], &[0xff; 4], pos) else { break };
        s.push(i);
        pos = i + 4;
    }
    let mut pins = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let run = i;
        while i + 1 < s.len() && s[i + 1] - s[i] == 19 {
            i += 1;
        }
        if i > run {
            for &o in &s[run..=i] {
                if o + 16 <= data.len() {
                    pins.push((i32_le(data, o + 8), i32_le(data, o + 12)));
                }
            }
        }
        i += 1;
    }
    pins
}

fn scan_master_pool(data: &[u8], start: usize) -> Vec<Master> {
    let raw = master_candidates(data, start);
    (0..raw.len())
        .map(|k| {
            let (off, l, ref name) = raw[k];
            let body_end = raw.get(k + 1).map_or(data.len(), |n| n.0);
            Master { name: name.clone(), pin_locals: master_pins(data, off + 10 + l, body_end) }
        })
        .collect()
}

// ------------------------------------------------------------ layers

/// Region 1 layer flags: refdes -> layer byte (1 = bottom).
fn scan_r1_layers(data: &[u8]) -> HashMap<String, u8> {
    let mut r1 = HashMap::new();
    let end = data.len().saturating_sub(50);
    let mut i = 0;
    while i < end {
        let l = data[i] as usize;
        if (2..=16).contains(&l) {
            let s = &data[i + 1..i + 1 + l];
            let a = i + 1 + l;
            if data[a + 12..a + 20] == R1_SIGNATURE && is_refdes(s) {
                let t = text(s);
                if !is_pin_pattern(&t) {
                    r1.entry(t).or_insert(data[a + 24]);
                    i += 1 + l;
                    continue;
                }
            }
        }
        i += 1;
    }
    r1
}

/// Layer byte from the cap-section chip trailer (0x02 = top).
fn scan_cap_layers(data: &[u8], r1: &HashMap<String, u8>) -> HashMap<String, u8> {
    let mut firsts: HashMap<String, usize> = HashMap::new();
    for c in find_chip_headers(data) {
        if let Some(rd) = decode_refdes(data, c.off) {
            firsts.entry(rd).or_insert(c.after_off);
        }
    }
    let layers_at = |k: usize| -> HashMap<String, u8> {
        firsts.iter().filter_map(|(rd, &a)| data.get(a + k).map(|&b| (rd.clone(), b))).collect()
    };
    let mut best_k = CAP_LAYER_OFFSETS[0];
    let mut best_score = -1i64;
    if !r1.is_empty() {
        for k in CAP_LAYER_OFFSETS {
            let score = layers_at(k)
                .iter()
                .filter(|(rd, &b)| r1.get(*rd).is_some_and(|&f| (b == 0x02) == (f == 0)))
                .count() as i64;
            if score > best_score {
                (best_k, best_score) = (k, score);
            }
        }
    }
    layers_at(best_k)
}

// ------------------------------------------------------------ R3 chips

/// Region 3 chip records in file order, first record per refdes.
/// `masters = None` skips the footprint lookup (layout detection).
fn enumerate_chips(data: &[u8], masters: Option<usize>, lo: usize, hi: usize, skip: &[i32]) -> Vec<Chip> {
    let mut chips = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut i = lo;
    let end = hi.min(data.len().saturating_sub(64));
    while i < end {
        if data[i] != 0 || data[i..i + 4] != [0; 4] {
            i += 1;
            continue;
        }
        let l = data[i + 4] as usize;
        if !(2..=16).contains(&l) || !is_refdes(&data[i + 5..i + 5 + l]) {
            i += 1;
            continue;
        }
        let refdes = text(&data[i + 5..i + 5 + l]);
        let p = i + 5 + l;
        if is_pin_pattern(&refdes) || p + 48 > data.len() || data[p + 44] != 0x01 {
            i += 1;
            continue;
        }
        let (y, x) = (i32_le(data, p), i32_le(data, p + 4));
        let fp_id = i32_le(data, p + 28);
        let resolves = fp_id >= 1 && masters.map_or(true, |n| (fp_id as usize) <= n);
        if y.unsigned_abs() > 2_000_000 || x.unsigned_abs() > 2_000_000 || !resolves || skip.contains(&fp_id) {
            i += 1;
            continue;
        }
        // five packed Pascal strings: value, tol, tol, footprint, part code
        let mut slots: Vec<&[u8]> = Vec::with_capacity(5);
        let mut sp = p + 45;
        while slots.len() < 5 {
            let Some(&sl) = data.get(sp) else { break };
            let sl = sl as usize;
            match data.get(sp + 1..sp + 1 + sl) {
                Some(s) if sl <= 100 && printable(s) => slots.push(s),
                _ => break,
            }
            sp += 1 + sl;
        }
        if slots.len() < 5 || sp + 16 > data.len() {
            i += 1;
            continue;
        }
        let pin_count = u32_le(data, sp + 4);
        let mut pins = Vec::new();
        let mut pos = sp + 16;
        let mut first_ptr: Option<i64> = None;
        for _ in 0..pin_count.min(5000) {
            if pos + 18 > data.len() {
                break;
            }
            let ptr = u32_le(data, pos) as i64;
            let shown = u32_le(data, pos + 8);
            let nl = data[pos + 12] as usize;
            if !(1..=12).contains(&nl) || !printable(&data[pos + 13..(pos + 13 + nl).min(data.len())]) {
                break;
            }
            let first = *first_ptr.get_or_insert(ptr);
            pins.push(((ptr - first).div_euclid(8), shown));
            pos += 17 + nl;
        }
        if seen.insert(refdes.clone()) {
            chips.push(Chip {
                refdes,
                y,
                x,
                f2: i32_le(data, p + 16),
                f3: i32_le(data, p + 20),
                rot: i32_le(data, p + 24),
                fp_id,
                class: u32_le(data, p + 32),
                device_value: text(slots[0]),
                fp_name: text(slots[3]),
                pins,
            });
        }
        i += 5 + l;
    }
    chips
}

// ------------------------------------------------------------ net names

/// The net-name table: (end offset, names). Net ids are 0-based.
fn locate_net_table(data: &[u8], lo: usize, hi: usize) -> Option<(usize, Vec<String>)> {
    let hi = hi.min(data.len().saturating_sub(16));
    'next: for i in lo..hi {
        let count = u32_le(data, i);
        if !(100..=20000).contains(&count) || count != u32_le(data, i + 4) {
            continue;
        }
        let l = data[i + 8] as usize;
        if !(1..=80).contains(&l) || !data.get(i + 9..i + 9 + l).is_some_and(printable) {
            continue;
        }
        let mut nets = Vec::with_capacity(count as usize);
        let mut pos = i + 8;
        for _ in 0..count {
            let Some(&sl) = data.get(pos) else { continue 'next };
            let sl = sl as usize;
            match data.get(pos + 1..pos + 1 + sl) {
                Some(s) if sl <= 200 && printable(s) => nets.push(text(s)),
                _ => continue 'next,
            }
            pos += 1 + sl;
        }
        return Some((pos, nets));
    }
    None
}

// ------------------------------------------------------------ layout

struct Layout {
    masters: Vec<Master>,
    chips: Vec<Chip>,
    nets: Vec<String>,
}

/// Footprint name as the chip record spells it (no `_B` suffix).
fn fp_key(name: &str) -> &str {
    name.strip_suffix("_B").unwrap_or(name)
}

fn fp_agreement(chips: &[Chip], masters: &[Master]) -> f64 {
    let named: Vec<&Chip> = chips.iter().filter(|c| !matches!(c.fp_name.as_str(), "" | "?")).collect();
    if named.is_empty() {
        return 0.0;
    }
    let ok = named
        .iter()
        .filter(|c| masters.get(c.fp_id as usize - 1).is_some_and(|m| fp_key(&m.name) == fp_key(&c.fp_name)))
        .count();
    ok as f64 / named.len() as f64
}

fn resolve_layout(data: &[u8]) -> Option<Layout> {
    let masters = scan_master_pool(data, MASTER_POOL_START_HINT);
    let mut legacy = None;
    if !masters.is_empty() {
        let chips = enumerate_chips(data, Some(masters.len()), R3_SEARCH_START, R3_SEARCH_END, &TEST_POINT_FP_IDS);
        if !chips.is_empty() {
            let good = chips.len() >= 10 && fp_agreement(&chips, &masters) >= LAYOUT_MIN_FP_AGREEMENT;
            let nets = locate_net_table(data, NET_SEARCH_START, NET_SEARCH_END).map(|n| n.1).unwrap_or_default();
            let l = Layout { masters, chips, nets };
            if good {
                return Some(l);
            }
            legacy = Some(l);
        }
    }
    autodetect_layout(data).or(legacy)
}

/// Net table, then chip records, then the master pool to the end of file.
fn autodetect_layout(data: &[u8]) -> Option<Layout> {
    let net = locate_net_table(data, 0, data.len());
    let after_nets = net.as_ref().map_or(0, |n| n.0);
    let loose = enumerate_chips(data, None, after_nets, data.len(), &[]);
    if loose.is_empty() {
        return None;
    }
    let raw = master_candidates(data, after_nets);
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, r) in raw.iter().enumerate() {
        by_name.entry(fp_key(&r.2)).or_default().push(j);
    }
    // every chip votes for "pool start = candidate j - (fp_id - 1)"
    let mut votes: HashMap<usize, usize> = HashMap::new();
    for c in &loose {
        for &j in by_name.get(fp_key(&c.fp_name)).map(Vec::as_slice).unwrap_or(&[]) {
            if let Some(s) = j.checked_sub(c.fp_id as usize - 1) {
                *votes.entry(s).or_insert(0) += 1;
            }
        }
    }
    let (&start, &n) = votes.iter().max_by_key(|(&s, &v)| (v, std::cmp::Reverse(s)))?;
    if (n as f64) < 0.5 * loose.len() as f64 {
        return None;
    }
    let pool_off = raw[start].0;
    let masters = scan_master_pool(data, pool_off);
    let mut chips = enumerate_chips(data, Some(masters.len()), after_nets, pool_off, &[]);
    if chips.is_empty() || fp_agreement(&chips, &masters) < LAYOUT_MIN_FP_AGREEMENT {
        return None;
    }
    chips.retain(|c| {
        !masters[c.fp_id as usize - 1].pin_locals.is_empty() || !PINLESS_MARKER_CLASSES.contains(&c.class)
    });
    Some(Layout { masters, chips, nets: net.map(|n| n.1).unwrap_or_default() })
}

// ------------------------------------------------------------ pads, pins

/// (world Y, world X) -> net id from every 19-byte layer pad record.
fn pad_index(data: &[u8]) -> HashMap<(i32, i32), u32> {
    let mut index = HashMap::new();
    for i in 0..data.len().saturating_sub(19) {
        if data[i] != 0 || data[i + 1] != 0 {
            continue;
        }
        let net = u32_le(data, i + 3);
        let pad_type = u32_le(data, i + 7);
        if net >= 4000 || pad_type == 0 || pad_type >= 100_000 {
            continue;
        }
        let (y, x) = (i32_le(data, i + 11), i32_le(data, i + 15));
        if y.unsigned_abs() > 2_000_000 || x.unsigned_abs() > 2_000_000 {
            continue;
        }
        index.entry((y, x)).or_insert(net);
    }
    index
}

/// Whether (dy, dx) is negated before the bottom-side dx flip.
fn frame_negated(chip: &Chip, layer: Layer, uniform: bool) -> bool {
    let straight = chip.rot == 0 || chip.rot == 180;
    if uniform {
        return (layer == Layer::Top) == straight;
    }
    // class 17 = connector
    chip.class == 17 && !(straight && layer == Layer::Bottom)
}

/// Placed at something other than a multiple of 90 degrees.
fn odd_angle(chip: &Chip) -> bool {
    chip.rot % 90 != 0
}

/// The angle that turns the chip's own frame into the board frame. It is
/// mirrored for odd-angle parts on the top side.
fn body_angle(chip: &Chip, layer: Layer) -> f64 {
    if odd_angle(chip) && layer == Layer::Top {
        -(chip.rot as f64)
    } else {
        chip.rot as f64
    }
}

/// Master-local (a, b) -> world (y, x).
fn pin_world(chip: &Chip, a: i32, b: i32, layer: Layer, negate: bool) -> (i32, i32) {
    if odd_angle(chip) {
        // At 0/90/180/270 this gives the same result as the table below in
        // the "uniform" frame; no sign flips depend on the angle here.
        let (x, y) = if layer == Layer::Bottom { (b as f64, -(a as f64)) } else { (b as f64, a as f64) };
        let (s, c) = body_angle(chip, layer).to_radians().sin_cos();
        let (dx, dy) = (x * c - y * s, x * s + y * c);
        return (chip.f2.wrapping_add(dy.round() as i32), chip.f3.wrapping_add(dx.round() as i32));
    }
    let (mut dy, mut dx) = match chip.rot.rem_euclid(360) {
        0 => (a.wrapping_neg(), b.wrapping_neg()),
        90 => (b.wrapping_neg(), a),
        270 => (b, a.wrapping_neg()),
        _ => (a, b),
    };
    if negate {
        (dy, dx) = (dy.wrapping_neg(), dx.wrapping_neg());
    }
    if layer == Layer::Bottom {
        dx = dx.wrapping_neg();
    }
    (chip.f2.wrapping_add(dy), chip.f3.wrapping_add(dx))
}

/// Net of the pad under a pin. Odd-angle parts take the nearest pad within
/// the tolerance; `sorted` is the pad list in (y, x) order.
fn pad_net(
    chip: &Chip,
    at: (i32, i32),
    pads: &HashMap<(i32, i32), u32>,
    sorted: &[((i32, i32), u32)],
) -> Option<u32> {
    if let Some(&net) = pads.get(&at) {
        return Some(net);
    }
    if !odd_angle(chip) {
        return None;
    }
    let tol = ODD_ANGLE_PAD_TOL;
    let first = sorted.partition_point(|p| p.0 .0 < at.0.saturating_sub(tol));
    sorted[first..]
        .iter()
        .take_while(|p| p.0 .0 <= at.0.saturating_add(tol))
        .filter(|p| (p.0 .1 - at.1).abs() <= tol)
        .min_by_key(|p| {
            let (dy, dx) = ((p.0 .0 - at.0) as i64, (p.0 .1 - at.1) as i64);
            (dy * dy + dx * dx, p.0)
        })
        .map(|p| p.1)
}

/// The footprint of every chip. `fp_id` usually points at it, but in some
/// files it points elsewhere for part of the chips; the footprint name in the
/// chip record is then the reliable one.
fn resolve_masters(
    chips: &[Chip],
    masters: &[Master],
    layers: &[Layer],
    pads: &HashMap<(i32, i32), u32>,
    uniform: bool,
) -> Vec<usize> {
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, m) in masters.iter().enumerate() {
        by_name.entry(fp_key(&m.name)).or_default().push(i);
    }
    chips
        .iter()
        .zip(layers)
        .map(|(c, &l)| {
            let by_id = c.fp_id as usize - 1;
            if matches!(c.fp_name.as_str(), "" | "?") || fp_key(&masters[by_id].name) == fp_key(&c.fp_name) {
                return by_id;
            }
            let Some(same_name) = by_name.get(fp_key(&c.fp_name)) else { return by_id };
            let neg = frame_negated(c, l, uniform);
            // most pins on pads, then the matching side, then file order
            let rank = |i: usize| {
                let m = &masters[i];
                let hits = m.pin_locals.iter().filter(|&&(a, b)| pads.contains_key(&pin_world(c, a, b, l, neg))).count();
                (hits, m.name.ends_with("_B") == (l == Layer::Bottom), std::cmp::Reverse(i))
            };
            same_name.iter().copied().max_by_key(|&i| rank(i)).unwrap_or(by_id)
        })
        .collect()
}

// ------------------------------------------------------------ test points

/// Test point records: a Pascal name `TB_TP<n>`, the pad box (two y/x
/// corners) and its centre, then at +29 the layer number. The top side is
/// the lowest layer number in use.
fn scan_test_points(data: &[u8]) -> Vec<(i32, i32, u32)> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(o) = find_sub(data, b"TB_TP", at) {
        at = o + 5;
        if o == 0 {
            continue;
        }
        let len = data[o - 1] as usize;
        let e = o + len;
        if !(6..=16).contains(&len) || e + 57 > data.len() || !data[o + 5..e].iter().all(u8::is_ascii_digit) {
            continue;
        }
        let v: [i64; 6] = std::array::from_fn(|i| i32_le(data, e + 4 * i) as i64);
        let layer = u32_le(data, e + 53);
        // the stored centre must be the middle of the box
        if (v[0] + v[2] - 2 * v[4]).abs() > 2 || (v[1] + v[3] - 2 * v[5]).abs() > 2 || layer > 64 {
            continue;
        }
        found.push((v[4] as i32, v[5] as i32, layer));
    }
    found
}

// ------------------------------------------------------------ entry

pub(crate) fn parse_bytes(data: &[u8], name: &str) -> Result<Board, String> {
    let Some(Layout { masters, chips, nets }) = resolve_layout(data) else {
        return Err(format!(
            "{name}: Compal .tvw: could not locate the footprint pool and chip records"
        ));
    };
    let r1 = scan_r1_layers(data);
    let cap = scan_cap_layers(data, &r1);
    let pads = pad_index(data);

    // 3-source layer chain: region 1 flag, cap-section byte, `_B` master.
    let layers: Vec<Layer> = chips
        .iter()
        .map(|c| {
            let bottom = if let Some(&f) = r1.get(&c.refdes) {
                f == 1
            } else if let Some(&b) = cap.get(&c.refdes) {
                b != 0x02
            } else {
                masters[c.fp_id as usize - 1].name.ends_with("_B")
            };
            if bottom { Layer::Bottom } else { Layer::Top }
        })
        .collect();

    // pin-frame convention: whichever lands more pins on pads (ties: T480)
    let score = |uniform: bool| -> usize {
        chips
            .iter()
            .zip(&layers)
            .map(|(c, &l)| {
                let neg = frame_negated(c, l, uniform);
                masters[c.fp_id as usize - 1]
                    .pin_locals
                    .iter()
                    .filter(|&&(a, b)| pads.contains_key(&pin_world(c, a, b, l, neg)))
                    .count()
            })
            .sum()
    };
    let uniform = score(true) > score(false);
    let footprints = resolve_masters(&chips, &masters, &layers, &pads, uniform);
    let mut sorted_pads: Vec<((i32, i32), u32)> = Vec::new();
    if chips.iter().any(odd_angle) {
        sorted_pads = pads.iter().map(|(&k, &v)| (k, v)).collect();
        sorted_pads.sort_unstable();
    }

    let mut board = Board::default();
    let mut net_ids: HashMap<&str, u32> = HashMap::new();
    let mut placeholders = 0usize;
    for ((chip, &layer), &footprint) in chips.iter().zip(&layers).zip(&footprints) {
        let master = &masters[footprint];
        let negate = frame_negated(chip, layer, uniform);
        let shown: HashMap<i64, u32> = chip.pins.iter().copied().collect();
        let comp = board.components.len() as u32;
        let pin_start = board.pins.len() as u32;
        let mut bbox = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for (k, &(a, b)) in master.pin_locals.iter().enumerate() {
            let (wy, wx) = pin_world(chip, a, b, layer, negate);
            let net = match pad_net(chip, (wy, wx), &pads, &sorted_pads).and_then(|id| nets.get(id as usize)) {
                Some(n) if !n.is_empty() => *net_ids.entry(n.as_str()).or_insert_with(|| {
                    board.nets.push(n.clone());
                    board.nets.len() as u32 - 1
                }),
                _ => NO_NET,
            };
            let number = shown.get(&(k as i64)).copied().unwrap_or(k as u32 + 1);
            let (x, y) = (wx as f64, wy as f64);
            bbox = [bbox[0].min(x), bbox[1].min(y), bbox[2].max(x), bbox[3].max(y)];
            board.pins.push(Pin { name: number.to_string().into(), x, y, net, comp });
        }
        // Component origin = centre of the pins (the file's (X, Y) is a corner).
        let (ox, oy) = if board.pins.len() as u32 > pin_start {
            ((bbox[0] + bbox[2]) / 2.0, (bbox[1] + bbox[3]) / 2.0)
        } else {
            (chip.x as f64, chip.y as f64)
        };
        // the pins in the chip's own (unrotated) frame, for the body outline
        let angle = body_angle(chip, layer);
        let (st, ct) = (-angle).to_radians().sin_cos();
        let mut local = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for p in &board.pins[pin_start as usize..] {
            let (rx, ry) = (p.x - ox, p.y - oy);
            let (lx, ly) = (rx * ct - ry * st, rx * st + ry * ct);
            local = [local[0].min(lx), local[1].min(ly), local[2].max(lx), local[3].max(ly)];
        }
        let pin_count = board.pins.len() as u32 - pin_start;
        if pin_count == 0 {
            placeholders += 1;
            local = [-1000.0, -1000.0, 1000.0, 1000.0];
            bbox = [ox - 1000.0, oy - 1000.0, ox + 1000.0, oy + 1000.0];
        }
        let device = if !chip.device_value.is_empty() && chip.device_value != "*" {
            chip.device_value.clone()
        } else {
            master.name.clone()
        };
        board.components.push(Component {
            refdes: chip.refdes.clone(),
            device: device.into(),
            shape: format!("_compal_{}_{}", master.name, chip.refdes).into(),
            x: ox,
            y: oy,
            layer,
            pin_start,
            pin_count,
            bbox,
            rot: angle,
            local_bbox: Some(local),
            poly: None,
            pad_pitch: 0.0,
            max_pin_name_len: 0,
        });
    }
    let tests = scan_test_points(data);
    let top = tests.iter().map(|t| t.2).min().unwrap_or(0);
    for (y, x, layer_no) in tests {
        let layer = if layer_no == top { Layer::Top } else { Layer::Bottom };
        let net = pads.get(&(y, x)).and_then(|&id| nets.get(id as usize)).cloned().unwrap_or_default();
        board.raw_tests.push((x as f64, y as f64, layer, net));
    }
    if placeholders > 0 {
        board.warnings.push(format!(
            "{placeholders} chips reference footprints with no pin records (drawn as placeholder boxes)."
        ));
    }
    if nets.is_empty() {
        board.warnings.push("net-name table not found, so no net names are shown.".into());
    }
    Ok(board)
}
