// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC
//
// TVW format research starting point: https://github.com/inflex/teboviewformat
// (MIT, Copyright (c) 2021 Paul Daniels); see THIRD_PARTY_NOTICES.md.

//! Teboview `.tvw` parser (port of `src/parsers/tvw_parser.py` and
//! `tvw_master_fp.py`, Gigabyte variant, pure-Python reference path).
//!
//! The file is not parsed structurally: chip headers are found by a
//! whole-file Pascal-string scan, each chip's refdes/position/layer is
//! read at fixed offsets around its header, pin names come from the
//! per-chip pin-record run, pin positions from the "master footprint"
//! table in the file tail, and pin->net from 38/54-byte pad records
//! matched to the pin world positions (50 file-unit tolerance).
//!
//! Not ported: trace/copper topology (`tvw_topology`, `tvw_trace_scanners`)
//! The Compal/Lenovo variant is detected here and handled by `tvw_compal`. Coordinates are raw file units (centi-mils).

use crate::model::{Board, Component, Layer, Pin, NO_NET};
use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------------
// Tiny backtracking matcher for the handful of regexes the Python uses
// (all patterns are literals + `\d+` / `\d*` / `[..]` / `x?`). Python
// `re.search` semantics: leftmost start, greedy with backtracking.
// ---------------------------------------------------------------------

enum T {
    Lit(&'static str),
    /// `(\d+)` capture group
    Plus,
    /// `\d*` (no capture)
    Star,
    /// `[abc]`
    One(&'static [u8]),
    /// `c?`
    Opt(u8),
}

fn m_at(pat: &[T], s: &[u8], pos: usize, caps: &mut Vec<(usize, usize)>) -> bool {
    let Some(t) = pat.first() else { return true };
    let rest = &pat[1..];
    match t {
        T::Lit(l) => s[pos..].starts_with(l.as_bytes()) && m_at(rest, s, pos + l.len(), caps),
        T::One(set) => pos < s.len() && set.contains(&s[pos]) && m_at(rest, s, pos + 1, caps),
        T::Opt(c) => {
            if pos < s.len() && s[pos] == *c && m_at(rest, s, pos + 1, caps) {
                return true;
            }
            m_at(rest, s, pos, caps)
        }
        T::Plus | T::Star => {
            let plus = matches!(t, T::Plus);
            let mut e = pos;
            while e < s.len() && s[e].is_ascii_digit() {
                e += 1;
            }
            let min = if plus { 1 } else { 0 };
            let mut k = e;
            loop {
                if k - pos >= min {
                    if plus {
                        caps.push((pos, k));
                    }
                    if m_at(rest, s, k, caps) {
                        return true;
                    }
                    if plus {
                        caps.pop();
                    }
                }
                if k == pos {
                    break;
                }
                k -= 1;
            }
            false
        }
    }
}

/// `re.search` (or `re.match` when `anchored`, i.e. a leading `^`).
fn re_search(pat: &[T], s: &str, anchored: bool) -> Option<Vec<u128>> {
    let b = s.as_bytes();
    let last = if anchored { 0 } else { b.len() };
    for start in 0..=last {
        let mut caps = Vec::new();
        if m_at(pat, b, start, &mut caps) {
            return Some(
                caps.iter()
                    .map(|&(a, e)| {
                        b[a..e]
                            .iter()
                            .fold(0u128, |v, &d| v.saturating_mul(10).saturating_add((d - b'0') as u128))
                    })
                    .collect(),
            );
        }
    }
    None
}

fn re1(pat: &[T], s: &str) -> Option<u128> {
    re_search(pat, s, false).map(|c| c[0])
}

// ---------------------------------------------------------------------
// Footprint -> refdes family
// ---------------------------------------------------------------------

fn sw(f: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|p| f.starts_with(p))
}

fn footprint_to_family(fp: &str) -> &'static str {
    let f = fp.to_uppercase();
    let f = f.as_str();
    if sw(f, &["R0", "R8P", "R-"]) {
        return "R";
    }
    if sw(f, &["C0", "C1", "EC", "TANT"]) {
        return "C";
    }
    if sw(f, &["Q_", "TDSON", "SOT"]) {
        return "Q";
    }
    if sw(f, &["DIODE", "LED"]) || f.contains("DIODE") {
        return "D";
    }
    if sw(f, &["CHOKE", "FERRI", "INDUCT", "EMI", "BEAD", "L0"]) {
        return "L";
    }
    if sw(f, &["FUSE", "PTC"]) {
        return "F";
    }
    if sw(f, &["OSC", "XTAL", "CRYSTAL", "Y_"]) {
        return "Y";
    }
    if sw(f, &["BAT", "CR2032", "BAT-"]) {
        return "BAT";
    }
    if sw(f, &["HOLE", "MH-", "MHOLE"]) {
        return "MH";
    }
    if sw(f, &["TESTPT", "TP-", "TESTPOINT"]) {
        return "TP";
    }
    if sw(
        f,
        &[
            "PCIESLOT", "USB", "M2_", "WIFI", "PIN1X", "TPM", "BH", "PH", "RJ45", "AUDIO_J", "DCJ", "SOCKET",
            "F_PANEL", "ATX_", "JACK",
        ],
    ) {
        return "J";
    }
    if sw(
        f,
        &[
            "IC", "BGA", "LGA", "FH", "FCBGA", "QFN", "QFP", "SOIC", "TQFP", "DFN", "MSOP", "SSOP", "PDIP",
            "SOT223", "TSSOP",
        ],
    ) {
        return "U";
    }
    "X"
}

// ---------------------------------------------------------------------
// Chip headers and per-chip fields
// ---------------------------------------------------------------------

fn printable(b: u8) -> bool {
    (0x20..0x7f).contains(&b)
}

fn latin1(s: &[u8]) -> String {
    s.iter().map(|&b| b as char).collect()
}

fn is_pascal(buf: &[u8], off: usize, min_len: usize, max_len: usize) -> Option<&[u8]> {
    if off + 1 >= buf.len() {
        return None;
    }
    let l = buf[off] as usize;
    if l < min_len || l > max_len || off + 1 + l > buf.len() {
        return None;
    }
    let s = &buf[off + 1..off + 1 + l];
    if !s.iter().all(|&b| printable(b)) {
        return None;
    }
    Some(s)
}

pub(crate) struct Chip {
    pub(crate) off: usize,
    dev_name: String,
    footprint: String,
    pub(crate) after_off: usize,
}

pub(crate) fn find_chip_headers(buf: &[u8]) -> Vec<Chip> {
    let mut out = Vec::new();
    let n = buf.len();
    for i in 0..n.saturating_sub(50) {
        if buf[i] != 0x01 {
            continue;
        }
        let Some(s1) = is_pascal(buf, i + 1, 3, 80) else { continue };
        let end_s1 = i + 2 + s1.len();
        let mut gap = end_s1;
        while gap < end_s1 + 4 && gap < n && buf[gap] == 0 {
            gap += 1;
        }
        let Some(s2) = is_pascal(buf, gap, 3, 40) else { continue };
        if !s2.iter().all(|&c| c.is_ascii_alphanumeric() || b"/_-+.".contains(&c)) {
            continue;
        }
        out.push(Chip {
            off: i,
            dev_name: latin1(s1),
            footprint: latin1(s2),
            after_off: gap + 1 + s2.len(),
        });
    }
    out
}

pub(crate) fn decode_refdes(buf: &[u8], marker_off: usize) -> Option<String> {
    let start = marker_off.saturating_sub(60);
    let end = marker_off.saturating_sub(30);
    for off in start..end {
        let l = *buf.get(off)? as usize;
        if !(1..=12).contains(&l) {
            continue;
        }
        let s = buf.get(off + 1..off + 1 + l)?;
        if !s.iter().all(|&b| printable(b)) {
            continue;
        }
        if !s[0].is_ascii_alphabetic() {
            continue;
        }
        if !s.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
            continue;
        }
        return Some(latin1(s));
    }
    None
}

fn decode_layer(buf: &[u8], after_off: usize) -> Layer {
    if after_off + 10 > buf.len() {
        return Layer::Top;
    }
    if buf[after_off + 9] == 0x02 {
        Layer::Top
    } else {
        Layer::Bottom
    }
}

fn i32_at(buf: &[u8], off: usize) -> Option<i32> {
    let b = buf.get(off..off + 4)?;
    Some(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u32_at(buf: &[u8], off: usize) -> Option<u32> {
    i32_at(buf, off).map(|v| v as u32)
}

/// (x, y, rot) from the 32 bytes before the marker.
fn decode_position(buf: &[u8], marker_off: usize) -> (i32, i32, i32) {
    if marker_off < 32 {
        return (0, 0, 0);
    }
    let pre = marker_off - 32;
    let (Some(y), Some(x), Some(mut rot)) = (i32_at(buf, pre + 4), i32_at(buf, pre + 8), i32_at(buf, pre + 12))
    else {
        return (0, 0, 0);
    };
    if !matches!(rot, 0 | 90 | 180 | 270) {
        rot = if (0..360).contains(&rot) { rot / 90 * 90 } else { 0 };
    }
    (x, y, rot)
}

fn parse_pin_records(buf: &[u8], start: usize, end_limit: usize, max_records: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = start;
    let n = end_limit.min(buf.len());
    let valid = |b: u8| b.is_ascii_alphanumeric() || b"_#-+.".contains(&b);
    while i + 17 < n && out.len() < max_records {
        let l = buf[i] as usize;
        if !(1..=20).contains(&l) || i + 1 + l + 16 > n {
            break;
        }
        let name = &buf[i + 1..i + 1 + l];
        if !name.iter().all(|&b| valid(b)) {
            break;
        }
        if !name[0].is_ascii_alphanumeric() {
            break;
        }
        let o = i + 1 + l;
        let (Some(m0), Some(m1), Some(m2), Some(m3)) =
            (i32_at(buf, o), i32_at(buf, o + 4), i32_at(buf, o + 8), i32_at(buf, o + 12))
        else {
            break;
        };
        if (m0 as i64).abs() > 1_000_000 || (m1 as i64).abs() > 1_000_000 {
            break;
        }
        if !(-2..=32).contains(&m2) {
            break;
        }
        if !(0..=200_000).contains(&m3) {
            break;
        }
        out.push(latin1(name));
        i += 1 + l + 16;
    }
    out
}

fn best_pin_run(buf: &[u8], start: usize, next_marker: usize) -> Vec<String> {
    let mut best: Vec<String> = Vec::new();
    for probe in 0..64 {
        let tentative = start + probe;
        if tentative >= next_marker {
            break;
        }
        let recs = parse_pin_records(buf, tentative, next_marker, 4000);
        if recs.len() > best.len() {
            best = recs;
        }
        if best.len() >= 50 {
            break;
        }
    }
    best
}

// ---------------------------------------------------------------------
// Net table and pad records
// ---------------------------------------------------------------------

/// Longest run of packed Pascal strings (printable 0x21..0x7e), start/end.
fn find_net_table(buf: &[u8]) -> Option<(usize, usize)> {
    let n = buf.len();
    let mut best: Option<(usize, usize)> = None;
    let mut best_count = 0usize;
    let mut i = 0usize;
    while i + 1 < n {
        let l = buf[i] as usize;
        if !(3..=80).contains(&l) || i + 1 + l > n {
            i += 1;
            continue;
        }
        let mut run = 0usize;
        let mut cur = i;
        while cur + 1 < n {
            let l2 = buf[cur] as usize;
            if !(1..=80).contains(&l2) || cur + 1 + l2 > n {
                break;
            }
            if !buf[cur + 1..cur + 1 + l2].iter().all(|&b| (0x21..0x7f).contains(&b)) {
                break;
            }
            run += 1;
            cur += 1 + l2;
        }
        if run > best_count {
            best_count = run;
            best = Some((i, cur));
            if run >= 1000 {
                return best;
            }
            if run > 200 {
                i = cur;
                continue;
            }
        }
        i += 1;
    }
    best
}

fn build_net_index(buf: &[u8], start: usize, end: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = start;
    while i < end {
        let l = buf[i] as usize;
        if l == 0 {
            i += 1;
            continue;
        }
        if !(1..=80).contains(&l) || i + 1 + l > end {
            break;
        }
        let s = &buf[i + 1..i + 1 + l];
        if !s.iter().all(|&b| printable(b)) {
            break;
        }
        out.push(latin1(s));
        i += 1 + l;
    }
    out
}

fn find_zero_pair(buf: &[u8], from: usize) -> Option<usize> {
    if from >= buf.len() {
        return None;
    }
    buf[from..].windows(2).position(|w| w == [0, 0]).map(|p| p + from)
}

/// (start, end, stride) runs of >= `min_run` consecutive pad records.
fn find_pad_runs(buf: &[u8], min_run: usize) -> Vec<(usize, usize, usize)> {
    let n = buf.len();
    let mut runs = Vec::new();
    for &(stride, sentinel_off) in &[(38usize, 20usize), (54, 36)] {
        let net_off = sentinel_off + 2;
        let pad_type_off = net_off + 4;
        let mut i = 0usize;
        while i + stride <= n {
            let Some(zero_at) = find_zero_pair(buf, i + sentinel_off) else { break };
            i = zero_at - sentinel_off;
            let mut cur = i;
            let mut count = 0usize;
            while cur + stride <= n {
                if buf[cur + sentinel_off] != 0 || buf[cur + sentinel_off + 1] != 0 {
                    break;
                }
                let net_id = u32_at(buf, cur + net_off).unwrap_or(u32::MAX);
                let pad_type = u32_at(buf, cur + pad_type_off).unwrap_or(u32::MAX);
                if net_id >= 4000 || pad_type >= 100_000 {
                    break;
                }
                count += 1;
                cur += stride;
            }
            if count >= min_run {
                runs.push((i, cur, stride));
                i = cur;
            } else {
                i += 1;
            }
        }
    }
    runs
}

struct Pad {
    x: i32,
    y: i32,
    net_id: u32,
}

fn extract_pads(buf: &[u8], runs: &[(usize, usize, usize)]) -> Vec<Pad> {
    let mut out = Vec::new();
    for &(s, e, stride) in runs {
        let (net_off, y_off, x_off) = match stride {
            38 => (22, 30, 34),
            54 => (38, 46, 50),
            _ => continue,
        };
        for k in 0..(e - s) / stride {
            let off = s + k * stride;
            let (Some(y), Some(x), Some(net_id)) =
                (i32_at(buf, off + y_off), i32_at(buf, off + x_off), u32_at(buf, off + net_off))
            else {
                continue;
            };
            out.push(Pad { x, y, net_id });
        }
    }
    out
}

// ---------------------------------------------------------------------
// Master footprints (tvw_master_fp.py)
// ---------------------------------------------------------------------

const MFP_SIG: [u8; 10] = [1, 3, 0, 0, 0, 2, 0, 0, 0, 1];
const REC_SEP: [u8; 4] = [0xff; 4];

fn is_pascal_footprint_name(buf: &[u8], off: usize) -> Option<String> {
    if off + 1 >= buf.len() {
        return None;
    }
    let l = buf[off] as usize;
    if !(5..=50).contains(&l) || off + 1 + l > buf.len() {
        return None;
    }
    let s = &buf[off + 1..off + 1 + l];
    if !s.iter().all(|&b| printable(b)) {
        return None;
    }
    if !s[0].is_ascii_alphabetic() {
        return None;
    }
    if !s.iter().all(|&c| c.is_ascii_alphanumeric() || b"/_-+.".contains(&c)) {
        return None;
    }
    Some(latin1(s))
}

pub(crate) fn find_sub(buf: &[u8], pat: &[u8], from: usize) -> Option<usize> {
    if from >= buf.len() {
        return None;
    }
    buf[from..].windows(pat.len()).position(|w| w == pat).map(|p| p + from)
}

fn find_master_fp_offsets(buf: &[u8]) -> Vec<(usize, String)> {
    let n = buf.len();
    let mut out = Vec::new();
    let mut i = n.saturating_sub(500_000);
    while i < n {
        let Some(idx) = find_sub(buf, &MFP_SIG, i) else { break };
        for back in 7..60usize {
            if back > idx {
                break;
            }
            let name_off = idx - back;
            if let Some(name) = is_pascal_footprint_name(buf, name_off) {
                out.push((name_off, name));
                break;
            }
        }
        i = idx + MFP_SIG.len();
    }
    out
}

/// Pin points (x, y) of one master footprint body.
fn walk_body_points(buf: &[u8], body_start: usize, body_end: usize) -> Vec<(i32, i32)> {
    let mut points = Vec::new();
    let body_end = body_end.min(buf.len());
    let mut i = body_start;
    while i + 8 <= body_end {
        if buf[i..i + 4] != REC_SEP {
            i += 1;
            continue;
        }
        if buf[i + 5..i + 8] != [0, 0, 0] {
            i += 4;
            continue;
        }
        let ok_19 = i + 19 + 4 <= body_end && buf[i + 19..i + 23] == REC_SEP;
        let ok_24 = i + 24 + 4 <= body_end && buf[i + 24..i + 28] == REC_SEP;
        let trailing_zero = i + 19 <= body_end && buf[i + 16..i + 19] == [0, 0, 0];
        let stride = if ok_19 && trailing_zero {
            19
        } else if ok_24 {
            24
        } else if ok_19 {
            19
        } else if trailing_zero {
            19
        } else {
            24
        };
        if i + stride > body_end {
            break;
        }
        if stride == 19 {
            let (Some(x), Some(y)) = (i32_at(buf, i + 8), i32_at(buf, i + 12)) else { break };
            points.push((x, y));
        }
        i += stride;
    }
    points
}

fn parse_master_footprints(buf: &[u8]) -> HashMap<String, Vec<(i32, i32)>> {
    let mut out: HashMap<String, Vec<(i32, i32)>> = HashMap::new();
    let mut fps = find_master_fp_offsets(buf);
    fps.sort();
    for k in 0..fps.len() {
        let (name_off, name) = (&fps[k].0, &fps[k].1);
        let body_start = name_off + 1 + name.len();
        let body_end = if k + 1 < fps.len() { fps[k + 1].0 } else { buf.len() };
        let pts = walk_body_points(buf, body_start, body_end);
        if pts.is_empty() || out.contains_key(name) {
            continue;
        }
        out.insert(name.clone(), pts);
    }
    out
}

// ---------------------------------------------------------------------
// Fallback geometry for footprints without a master record
// ---------------------------------------------------------------------

fn expected_pin_count(fp: &str, dev_name: &str) -> Option<u128> {
    if !dev_name.is_empty() {
        if let Some(c) = re_search(&[T::Lit("M2/"), T::Plus, T::Lit("/")], dev_name, true) {
            return Some(c[0]);
        }
    }
    let f = fp.to_uppercase();
    let f = f.as_str();
    if ["0201", "0402", "0603", "0805", "1206", "1210", "EC", "TANT", "FUSE", "CHOKE", "FERRI", "BEAD", "INDUCT", "DIODE_SOD"]
        .iter()
        .any(|x| f.contains(x))
    {
        return Some(2);
    }
    if f.contains("SOT23") || f.contains("SOT-23") || f.contains("TO252") {
        return Some(3);
    }
    if f.contains("SOT223") || f.contains("SOT-223") {
        return Some(4);
    }
    if f.contains("OSC") || f.contains("XTAL") || f.contains("CRYSTAL") {
        return Some(4);
    }
    let m = re1(&[T::Lit("PCIESLOT-"), T::Plus], f)
        .or_else(|| re1(&[T::Lit("DDR"), T::Star, T::Lit("-"), T::Plus, T::Lit("P")], f))
        .or_else(|| re_search(&[T::Lit("ATXPWR_"), T::Plus], f, true).map(|c| c[0]))
        .or_else(|| re_search(&[T::Lit("ATX_"), T::Plus, T::Lit("-")], f, true).map(|c| c[0]));
    if m.is_some() {
        return m;
    }
    if let Some(c) = re_search(&[T::Lit("ATXPW"), T::Plus, T::Lit("X"), T::Plus], f, true) {
        return Some(c[0].saturating_mul(c[1]));
    }
    re1(&[T::Lit("IC"), T::Plus], f)
        .or_else(|| re1(&[T::Plus, T::Lit("QFN")], f))
        .or_else(|| re1(&[T::Plus, T::Lit("QFP")], f))
        .or_else(|| re1(&[T::Plus, T::Lit("TQFN")], f))
        .or_else(|| re1(&[T::Plus, T::Lit("TQFP")], f))
        .or_else(|| re1(&[T::Plus, T::Lit("DFN")], f))
        .or_else(|| re1(&[T::Plus, T::Lit("SOIC")], f))
        .or_else(|| re1(&[T::Lit("SOIC"), T::Plus], f))
        .or_else(|| re1(&[T::Lit("MSOP"), T::Plus], f))
        .or_else(|| re1(&[T::Lit("SSOP"), T::Plus], f))
        .or_else(|| re1(&[T::Lit("TSSOP"), T::Plus], f))
        .or_else(|| re1(&[T::Lit("PIN1X"), T::Plus], f))
        .or_else(|| re1(&[T::Lit("WSON"), T::Plus], f))
        .or_else(|| re1(&[T::Lit("TDSON"), T::Plus], f))
}

const UNITS_PER_MM: f64 = 3.937;

fn f2(a: u128, b: u128) -> (f64, f64) {
    (a as f64, b as f64)
}

/// (width, height) in mm x 1000.
fn footprint_size_mm(fp: &str) -> (f64, f64) {
    let f = fp.to_uppercase();
    let f = f.as_str();
    let has = |s: &str| f.contains(s);

    if has("LGA1200") || has("1200/S/15") || has("CPU-SK/1200") {
        return (37500.0, 37500.0);
    }
    if has("AM4") || has("1331") {
        return (40000.0, 40000.0);
    }
    if has("LGA17") || has("LGA20") || has("LGA12") {
        return (45000.0, 37500.0);
    }
    if has("BGA874") || has("FH82") {
        return (22500.0, 22500.0);
    }
    if has("218-0") || has("218-1") {
        return (22000.0, 22000.0);
    }
    if has("FCBGA") {
        return (28000.0, 28000.0);
    }
    if let Some(n) = re1(&[T::Lit("IC"), T::Plus, T::Lit("TQFP")], f)
        .or_else(|| re1(&[T::Plus, T::Lit("TQFP")], f))
        .or_else(|| re1(&[T::Lit("IC"), T::Plus, T::Lit("QFP")], f))
        .or_else(|| re1(&[T::Lit("QFP"), T::Plus], f))
        .or_else(|| re1(&[T::Lit("TQFP"), T::Plus], f))
    {
        let s = if n <= 32 {
            8000.0
        } else if n <= 64 {
            12000.0
        } else if n <= 100 {
            16000.0
        } else if n <= 128 {
            17000.0
        } else if n <= 144 {
            20000.0
        } else if n <= 176 {
            24000.0
        } else if n <= 208 {
            28000.0
        } else {
            32000.0
        };
        return (s, s);
    }
    if let Some(n) = re1(&[T::Lit("IC"), T::Plus, T::Lit("QFN")], f)
        .or_else(|| re1(&[T::Lit("IC"), T::Plus, T::Lit("TQFN")], f))
        .or_else(|| re1(&[T::Lit("QFN"), T::Plus], f))
        .or_else(|| re1(&[T::Lit("TQFN"), T::Plus], f))
        .or_else(|| re1(&[T::Lit("IC"), T::Plus, T::Lit("DFN")], f))
    {
        let s = if n <= 16 {
            4000.0
        } else if n <= 24 {
            5000.0
        } else if n <= 32 {
            6000.0
        } else if n <= 48 {
            8000.0
        } else if n <= 56 {
            9000.0
        } else if n <= 68 {
            10000.0
        } else if n <= 76 {
            11000.0
        } else if n <= 100 {
            13000.0
        } else {
            16000.0
        };
        return (s, s);
    }
    if has("SOT23") || has("SOT-23") {
        return (2900.0, 1300.0);
    }
    if has("SOT223") || has("SOT-223") {
        return (6500.0, 3500.0);
    }
    if has("DFN") || has("WDFN") || has("TDSON") {
        return (3000.0, 3000.0);
    }
    if has("MSOP8") || has("MSOP") {
        return (3000.0, 3000.0);
    }
    if has("SOIC8") || has("SOIC-8") || has("SOIC") {
        return (5000.0, 4000.0);
    }
    if has("SOIC16") {
        return (10000.0, 4000.0);
    }
    if has("SSOP") {
        return (4500.0, 4000.0);
    }
    if has("TSSOP") {
        return (5000.0, 4500.0);
    }
    if has("WSON") {
        return (3000.0, 3000.0);
    }
    if has("0201") {
        return (600.0, 300.0);
    }
    if has("0402") {
        return (1000.0, 500.0);
    }
    if has("0603") {
        return (1600.0, 800.0);
    }
    if has("0805") {
        return (2000.0, 1250.0);
    }
    if has("1206") {
        return (3200.0, 1600.0);
    }
    if has("1210") {
        return (3200.0, 2500.0);
    }
    if let Some(c) = re_search(&[T::Lit("CHOKE"), T::Plus, T::Lit("X"), T::Plus], f, false) {
        return f2(c[0].saturating_mul(1000), c[1].saturating_mul(1000));
    }
    if has("CHOKE") || has("FERRI") || has("INDUCT") {
        return (8000.0, 6000.0);
    }
    if let Some(c) = re_search(&[T::Lit("EC"), T::Plus, T::Lit("D"), T::Plus, T::Lit("MM")], f, false)
        .or_else(|| re_search(&[T::Lit("EC"), T::Plus, T::Lit("X"), T::Plus], f, false))
    {
        return f2(c[0].saturating_mul(1000), c[1].saturating_mul(1000));
    }
    if has("TANT") {
        return (4000.0, 3000.0);
    }
    if has("OSC") || has("XTAL") || has("CRYSTAL") {
        return (5000.0, 3500.0);
    }
    if has("BAT") || has("CR2032") {
        return (16000.0, 16000.0);
    }
    if has("HOLE") || f.split('/').next().unwrap_or("").contains("MH") {
        return (3500.0, 3500.0);
    }
    if has("TESTPT") || has("TESTPOINT") || has("FIDUCIAL") {
        return (1500.0, 1500.0);
    }
    if has("DDR4") || has("DDR5") || has("DIMM") {
        return (140000.0, 6500.0);
    }
    let m_slot = re1(&[T::Lit("PCIESLOT"), T::Opt(b'-'), T::Plus], f);
    let m_lane = re1(&[T::Lit("PCI-E/"), T::Plus, T::Lit("X")], f);
    if let Some(pins) = m_slot {
        if pins >= 160 {
            return (90000.0, 8500.0);
        }
        if pins >= 95 {
            return (60000.0, 8500.0);
        }
        if pins >= 60 {
            return (39000.0, 8500.0);
        }
        return (25000.0, 8500.0);
    }
    if let Some(lanes) = m_lane {
        if lanes >= 16 {
            return (90000.0, 8500.0);
        }
        if lanes >= 8 {
            return (60000.0, 8500.0);
        }
        if lanes >= 4 {
            return (39000.0, 8500.0);
        }
        return (25000.0, 8500.0);
    }
    if has("PCIESLOT") {
        return (60000.0, 8500.0);
    }
    if has("M2_") || has("/M2/") || has("M.2") || has("NGFF") {
        return (25000.0, 4500.0);
    }
    if has("USB30") || has("USB3+") || has("USB-A") {
        return (15000.0, 14000.0);
    }
    if has("USB") {
        return (12000.0, 13000.0);
    }
    if has("RJ45") || has("LAN") {
        return (16000.0, 14000.0);
    }
    if has("AUDIO_J") || has("JACK") || has("DCJ") {
        return (10000.0, 8000.0);
    }
    if has("ATX_") || f.replace("//", "/").contains("ATX/") {
        return (50000.0, 8000.0);
    }
    if f.starts_with("ATXPWR") || f.starts_with("APW") {
        let n = re1(&[T::Plus], f).unwrap_or(24);
        return ((n / 2).saturating_mul(4200).saturating_add(6000) as f64, 8500.0);
    }
    if has("F_PANEL") || has("FRONT_PANEL") {
        return (12000.0, 6000.0);
    }
    if has("PIN1X") {
        let n = re1(&[T::Lit("PIN1X"), T::Plus], f).unwrap_or(2);
        return (n.saturating_mul(2540) as f64, 2540.0);
    }
    if has("PIN2X") || has("/2X") || has("/2*") {
        let n = re1(&[T::Lit("2"), T::One(&b"X*"[..]), T::Plus], f).unwrap_or(2);
        return (n.saturating_mul(2540) as f64, 5080.0);
    }
    if has("PH/") || has("BH/") || has("TPM") {
        return (10000.0, 5000.0);
    }
    if has("DP+HDMI") || has("/DP/") || has("HDMI") {
        return (28000.0, 14000.0);
    }
    if has("SHELL") || has("AUDIO") || has("REAR") {
        return (15000.0, 12000.0);
    }
    if has("FUSE") {
        return (3500.0, 1800.0);
    }
    (5000.0, 5000.0)
}

const BGA_COL_LETTERS: &[u8] = b"ABCDEFGHJKLMNPRSTUVWY";

fn bga_column_index(letters: &[u8]) -> Option<i128> {
    if letters.is_empty() {
        return None;
    }
    let mut idx: i128 = 0;
    for ch in letters {
        let ci = BGA_COL_LETTERS.iter().position(|c| c == ch)?;
        idx = idx.saturating_mul(BGA_COL_LETTERS.len() as i128).saturating_add(ci as i128 + 1);
    }
    Some(idx - 1)
}

/// `^([A-HJ-NPR-Y]+)(\d+)$` -> (letters, digits)
fn bga_name_split(name: &str) -> Option<(&[u8], i128)> {
    let b = name.as_bytes();
    let is_l = |c: u8| matches!(c, b'A'..=b'H' | b'J'..=b'N' | b'P' | b'R'..=b'Y');
    let l_end = b.iter().position(|&c| !is_l(c)).unwrap_or(b.len());
    if l_end == 0 || l_end == b.len() || !b[l_end..].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let row = b[l_end..]
        .iter()
        .fold(0i128, |v, &d| v.saturating_mul(10).saturating_add((d - b'0') as i128));
    Some((&b[..l_end], row))
}

type ShapePins = Vec<(String, f64, f64)>;

fn add_perimeter_pins(pins: &mut ShapePins, names: &[&str], w: f64, h: f64) {
    let n = names.len();
    if n == 0 {
        return;
    }
    let perim = 2.0 * (w + h);
    let (inset_x, inset_y) = (w * 0.07, h * 0.07);
    for (i, name) in names.iter().enumerate() {
        let t = (i as f64 / n as f64) * perim;
        let (x, y);
        if t < h {
            x = -w / 2.0 + inset_x;
            y = h / 2.0 - t;
        } else if t < h + w {
            x = -w / 2.0 + (t - h);
            y = -h / 2.0 + inset_y;
        } else if t < 2.0 * h + w {
            x = w / 2.0 - inset_x;
            y = -h / 2.0 + (t - h - w);
        } else {
            x = w / 2.0 - (t - 2.0 * h - w);
            y = h / 2.0 - inset_y;
        }
        pins.push((name.to_string(), x, y));
    }
}

fn populate_synth_pin_positions(pins: &mut ShapePins, names: &[String], w: f64, h: f64) {
    let n = names.len();
    if n == 0 {
        return;
    }
    let mut bga: Vec<(&str, i128, i128)> = Vec::new();
    let mut other: Vec<&str> = Vec::new();
    for name in names {
        if let Some((letters, row)) = bga_name_split(name) {
            if let Some(col) = bga_column_index(letters) {
                bga.push((name, col, row));
                continue;
            }
        }
        other.push(name);
    }
    if bga.len() >= 4.max(n / 2) {
        let c_min = bga.iter().map(|b| b.1).min().unwrap();
        let c_max = bga.iter().map(|b| b.1).max().unwrap();
        let r_min = bga.iter().map(|b| b.2).min().unwrap();
        let r_max = bga.iter().map(|b| b.2).max().unwrap();
        let c_span = (c_max - c_min).max(1) as f64;
        let r_span = (r_max - r_min).max(1) as f64;
        let inset = 0.07;
        for (name, col, row) in &bga {
            let fx = (col - c_min) as f64 / c_span;
            let fy = (row - r_min) as f64 / r_span;
            let x = (-w / 2.0) + (inset + fx * (1.0 - 2.0 * inset)) * w;
            let y = (h / 2.0) - (inset + fy * (1.0 - 2.0 * inset)) * h;
            pins.push((name.to_string(), x, y));
        }
        if !other.is_empty() {
            add_perimeter_pins(pins, &other, w, h);
        }
        return;
    }
    let all: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
    add_perimeter_pins(pins, &all, w, h);
}

// ---------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------

const COMPAL_R1_SIGNATURE: [u8; 8] = [0xb8, 0x0b, 0x00, 0x00, 0x2c, 0x01, 0x00, 0x00];
const COMPAL_R1_THRESHOLD: usize = 100;
/// Safety valve for garbage footprint names ("IC99999999999"): Python would
/// loop for as long as the number says.
const MAX_SYNTH_PINS: u128 = 1 << 16;

struct Comp {
    refdes: String,
    device: String,
    shape: String,
    x: f64,
    y: f64,
    rot: f64,
    layer: Layer,
    pins: ShapePins,
    bbox_override: [f64; 4],
}

pub fn parse_bytes(data: &[u8], name: &str) -> Result<Board, String> {
    // Variant detection (non-overlapping count; the signature cannot overlap itself).
    let mut compal = 0usize;
    let mut at = 0usize;
    while let Some(p) = find_sub(data, &COMPAL_R1_SIGNATURE, at) {
        compal += 1;
        at = p + COMPAL_R1_SIGNATURE.len();
    }
    if compal > COMPAL_R1_THRESHOLD {
        return crate::tvw_compal::parse_bytes(data, name);
    }

    let chips = find_chip_headers(data);
    if chips.is_empty() {
        return Err(format!("{name}: no TVW chip records found"));
    }
    let master_fps = parse_master_footprints(data);
    let mut bounds: Vec<usize> = chips.iter().map(|c| c.off).collect();
    bounds.push(data.len());

    let mut family_count: HashMap<&'static str, usize> = HashMap::new();
    let mut taken: HashSet<String> = HashSet::new();
    let mut comps: Vec<Comp> = Vec::with_capacity(chips.len());

    for (ci, chip) in chips.iter().enumerate() {
        let (x, y, rot) = decode_position(data, chip.off);
        let layer = decode_layer(data, chip.after_off);
        let family = footprint_to_family(&chip.footprint);
        let cnt = family_count.entry(family).or_insert(0);
        *cnt += 1;
        let cnt = *cnt;
        let refdes = decode_refdes(data, chip.off).unwrap_or_else(|| format!("{family}{cnt}"));
        let base = refdes.clone();
        let mut refdes = refdes;
        let mut suffix = 1;
        while taken.contains(&refdes) {
            suffix += 1;
            refdes = format!("{base}#{suffix}");
        }
        taken.insert(refdes.clone());

        let mut best_pins = best_pin_run(data, chip.after_off, bounds[ci + 1]);
        let shape_name = format!("_tvw_{}_{}", chip.footprint, cnt);
        let mut pins: ShapePins = Vec::new();
        let bbox_override;

        let master = master_fps.get(&chip.footprint).filter(|m| !m.is_empty());
        if let Some(master) = master {
            let theta = (-2.0 * rot as f64).to_radians();
            let (ct, st) = (theta.cos(), theta.sin());
            let mut existing: HashSet<String> = best_pins.iter().cloned().collect();
            let mut next_num = 1usize;
            for (pin_idx, &(lx, ly)) in master.iter().enumerate() {
                let (sx, sy) = (ly as f64, lx as f64);
                let (dx, dy) = (sx * ct - sy * st, sx * st + sy * ct);
                let pin_name = if pin_idx < best_pins.len() {
                    best_pins[pin_idx].clone()
                } else {
                    while existing.contains(&next_num.to_string()) {
                        next_num += 1;
                    }
                    let s = next_num.to_string();
                    existing.insert(s.clone());
                    next_num += 1;
                    s
                };
                pins.push((pin_name, dx, dy));
            }
            let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
            for (_, dx, dy) in &pins {
                b[0] = b[0].min(*dx);
                b[1] = b[1].min(*dy);
                b[2] = b[2].max(*dx);
                b[3] = b[3].max(*dy);
            }
            bbox_override = b;
        } else {
            let (wm, hm) = footprint_size_mm(&chip.footprint);
            let (mut w, mut h) = (wm * UNITS_PER_MM, hm * UNITS_PER_MM);
            if rot == 0 || rot == 180 {
                if w > h {
                    std::mem::swap(&mut w, &mut h);
                }
            } else if h > w {
                std::mem::swap(&mut w, &mut h);
            }
            bbox_override = [-w / 2.0, -h / 2.0, w / 2.0, h / 2.0];
            if let Some(expected) = expected_pin_count(&chip.footprint, &chip.dev_name) {
                let expected = expected.min(MAX_SYNTH_PINS) as usize;
                if expected > 0 && best_pins.len() < expected {
                    let mut existing: HashSet<String> = best_pins.iter().cloned().collect();
                    let mut next_num = 1usize;
                    while best_pins.len() < expected {
                        while existing.contains(&next_num.to_string()) {
                            next_num += 1;
                        }
                        let s = next_num.to_string();
                        existing.insert(s.clone());
                        best_pins.push(s);
                        next_num += 1;
                    }
                }
            }
            if !best_pins.is_empty() {
                populate_synth_pin_positions(&mut pins, &best_pins, w, h);
            }
        }

        comps.push(Comp {
            refdes,
            device: chip.dev_name.clone(),
            shape: shape_name,
            x: x as f64,
            y: y as f64,
            rot: rot as f64,
            layer,
            pins,
            bbox_override,
        });
    }

    // ---- pin -> net via pad records
    // signals: net name -> [(comp index, pin name)] in first-seen order
    let mut sig_names: Vec<String> = Vec::new();
    let mut sig_nodes: Vec<Vec<(usize, String)>> = Vec::new();
    let mut sig_index: HashMap<String, usize> = HashMap::new();
    if let Some((nt_start, nt_end)) = find_net_table(data) {
        let net_names = build_net_index(data, nt_start, nt_end);
        let pads = if net_names.is_empty() {
            Vec::new()
        } else {
            extract_pads(data, &find_pad_runs(data, 50))
        };
        if !pads.is_empty() {
            const GRID: i64 = 5000;
            const TOL_SQ: f64 = 50.0 * 50.0;
            let mut grid: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
            for (pi, p) in pads.iter().enumerate() {
                grid.entry(((p.x as i64).div_euclid(GRID), (p.y as i64).div_euclid(GRID)))
                    .or_default()
                    .push(pi);
            }
            for (ci, c) in comps.iter().enumerate() {
                if c.pins.is_empty() {
                    continue;
                }
                let theta = c.rot.to_radians();
                let (ct, st) = (theta.cos(), theta.sin());
                for (pin_name, dx, dy) in &c.pins {
                    let wx = c.x + dx * ct - dy * st;
                    let wy = c.y + dx * st + dy * ct;
                    let gx = (wx as i64).div_euclid(GRID);
                    let gy = (wy as i64).div_euclid(GRID);
                    let mut best_d2 = f64::INFINITY;
                    let mut best: Option<usize> = None;
                    for ddx in -1..=1 {
                        for ddy in -1..=1 {
                            if let Some(v) = grid.get(&(gx + ddx, gy + ddy)) {
                                for &pi in v {
                                    let q = &pads[pi];
                                    let d2 = (q.x as f64 - wx).powi(2) + (q.y as f64 - wy).powi(2);
                                    if d2 < best_d2 {
                                        best_d2 = d2;
                                        best = Some(pi);
                                    }
                                }
                            }
                        }
                    }
                    let Some(bp) = best else { continue };
                    if best_d2 > TOL_SQ {
                        continue;
                    }
                    let net_id = pads[bp].net_id as usize;
                    if net_id < net_names.len() {
                        let nm = &net_names[net_id];
                        let si = *sig_index.entry(nm.clone()).or_insert_with(|| {
                            sig_names.push(nm.clone());
                            sig_nodes.push(Vec::new());
                            sig_names.len() - 1
                        });
                        sig_nodes[si].push((ci, pin_name.clone()));
                    }
                }
            }
        }
    }
    // (comp, pin name) -> net; later nets / later nodes win, like the
    // dict the parity tool builds from `model.signals`.
    let mut pin_net: HashMap<(usize, &str), u32> = HashMap::new();
    for (ni, nodes) in sig_nodes.iter().enumerate() {
        for (ci, pn) in nodes {
            pin_net.insert((*ci, pn.as_str()), ni as u32);
        }
    }

    // ---- build the Board
    let mut board = Board { nets: sig_names.clone(), ..Board::default() };
    for (ci, c) in comps.iter().enumerate() {
        let comp_i = board.components.len() as u32;
        let pin_start = board.pins.len() as u32;
        let theta = c.rot.to_radians();
        let (ct, st) = (theta.cos(), theta.sin());
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (pn, dx, dy) in &c.pins {
            let wx = c.x + dx * ct - dy * st;
            let wy = c.y + dx * st + dy * ct;
            x0 = x0.min(wx);
            x1 = x1.max(wx);
            y0 = y0.min(wy);
            y1 = y1.max(wy);
            let net = pin_net.get(&(ci, pn.as_str())).copied().unwrap_or(NO_NET);
            board.pins.push(Pin { name: pn.clone().into(), x: wx, y: wy, net, comp: comp_i });
        }
        let n = board.pins.len() as u32 - pin_start;
        let bbox = if n == 0 { [c.x, c.y, c.x, c.y] } else { [x0, y0, x1, y1] };
        board.components.push(Component {
            refdes: c.refdes.clone(),
            device: c.device.clone().into(),
            shape: c.shape.clone().into(),
            x: c.x,
            y: c.y,
            layer: c.layer,
            pin_start,
            pin_count: n,
            bbox,
            rot: c.rot,
            local_bbox: Some(c.bbox_override),
            poly: None,
            pad_pitch: 0.0,
            max_pin_name_len: 0,
        });
    }
    Ok(board)
}
