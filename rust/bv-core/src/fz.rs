// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC
//
// The RC6 cipher pieces (`RC6_PARITY`, `validate_key`, `rc6_decode`) are a
// port of OpenBoardView's FZFile.cpp (MIT, Copyright (c) 2016 Chloridite and
// OpenBoardView contributors); see LICENSES/OpenBoardView-MIT.txt.

//! `.fz` (ASRock / ASUS "Allegro Extracta") parser, port of
//! `src/parsers/fz_parser.py`.
//!
//! File layout: `u32 LE content size`, then either a zlib stream (ASRock) or
//! an RC6-CFB-1 encrypted copy of it (ASUS, needs a 44-word key). The
//! inflated content is schema-prefixed (`A!...` / `S!...`) pipe-ish text.
//! The trailing BOM "description" block of the Python parser only fills
//! `Component.props`, which the flat `Board` has no field for, so it is not
//! decoded here (it can never fail the parse in Python either).
//!
//! Like the Python parser, the text is treated as latin-1 (byte == char).

use crate::asc::splitlines;
use crate::model::{Board, Component, Layer, Pin, NO_NET};
use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------------------
// INFLATE (RFC 1950 / 1951)
// ---------------------------------------------------------------------------

/// Result of [`zlib_inflate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inflated {
    pub data: Vec<u8>,
    /// Input bytes used (header + deflate data + adler32 trailer).
    pub consumed: usize,
    /// False when the input ended before the stream did (Python's
    /// `decompressobj().decompress` silently returns the partial output).
    pub complete: bool,
}

enum IErr {
    Eof,
    Bad(&'static str),
}

const MAX_OUT: usize = 1 << 31;

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    cnt: u32,
}

impl<'a> Bits<'a> {
    #[inline]
    fn bits(&mut self, need: u32) -> Result<u32, IErr> {
        while self.cnt < need {
            let b = *self.data.get(self.pos).ok_or(IErr::Eof)?;
            self.pos += 1;
            self.buf |= (b as u32) << self.cnt;
            self.cnt += 8;
        }
        let v = if need == 0 { 0 } else { self.buf & ((1u32 << need) - 1) };
        self.buf = if need >= 32 { 0 } else { self.buf >> need };
        self.cnt -= need;
        Ok(v)
    }
}

struct Huff {
    count: [u16; 16],
    symbol: Vec<u16>,
}

/// Build a canonical Huffman decoder. Returns (table, left) where left > 0
/// means an incomplete code and left < 0 an over-subscribed one.
fn huff_build(lengths: &[u8]) -> (Huff, i32) {
    let mut count = [0u16; 16];
    for &l in lengths {
        count[l as usize] += 1;
    }
    let mut left: i32 = 1;
    if count[0] as usize == lengths.len() {
        return (Huff { count, symbol: Vec::new() }, 0);
    }
    for len in 1..16 {
        left <<= 1;
        left -= count[len] as i32;
        if left < 0 {
            return (Huff { count, symbol: Vec::new() }, left);
        }
    }
    let mut offs = [0u16; 16];
    for len in 1..15 {
        offs[len + 1] = offs[len] + count[len];
    }
    let mut symbol = vec![0u16; lengths.len()];
    for (sym, &l) in lengths.iter().enumerate() {
        if l != 0 {
            symbol[offs[l as usize] as usize] = sym as u16;
            offs[l as usize] += 1;
        }
    }
    (Huff { count, symbol }, left)
}

#[inline]
fn huff_decode(b: &mut Bits, h: &Huff) -> Result<u16, IErr> {
    let mut code: i32 = 0;
    let mut first: i32 = 0;
    let mut index: i32 = 0;
    for len in 1..16 {
        code |= b.bits(1)? as i32;
        let count = h.count[len] as i32;
        if code - count < first {
            return Ok(h.symbol[(index + (code - first)) as usize]);
        }
        index += count;
        first += count;
        first <<= 1;
        code <<= 1;
    }
    Err(IErr::Bad("invalid code lengths set"))
}

const LBASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEXT: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DBASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DEXT: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn codes(
    b: &mut Bits,
    out: &mut Vec<u8>,
    lit: &Huff,
    dist: &Huff,
    window: usize,
) -> Result<(), IErr> {
    loop {
        let sym = huff_decode(b, lit)? as usize;
        if sym < 256 {
            if out.len() >= MAX_OUT {
                return Err(IErr::Bad("output too large"));
            }
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else {
            let s = sym - 257;
            if s >= 29 {
                return Err(IErr::Bad("invalid literal/length code"));
            }
            let len = LBASE[s] as usize + b.bits(LEXT[s] as u32)? as usize;
            let ds = huff_decode(b, dist)? as usize;
            if ds >= 30 {
                return Err(IErr::Bad("invalid distance code"));
            }
            let d = DBASE[ds] as usize + b.bits(DEXT[ds] as u32)? as usize;
            if d > out.len() || d > window {
                return Err(IErr::Bad("invalid distance too far back"));
            }
            if out.len() + len > MAX_OUT {
                return Err(IErr::Bad("output too large"));
            }
            let start = out.len() - d;
            if d >= len {
                out.extend_from_within(start..start + len);
            } else {
                for i in 0..len {
                    let v = out[start + i];
                    out.push(v);
                }
            }
        }
    }
}

fn fixed_tables() -> (Huff, Huff) {
    let mut l = [0u8; 288];
    for (i, v) in l.iter_mut().enumerate() {
        *v = match i {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    (huff_build(&l).0, huff_build(&[5u8; 30]).0)
}

fn dynamic_tables(b: &mut Bits) -> Result<(Huff, Huff), IErr> {
    const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let nlen = b.bits(5)? as usize + 257;
    let ndist = b.bits(5)? as usize + 1;
    let ncode = b.bits(4)? as usize + 4;
    if nlen > 286 || ndist > 30 {
        return Err(IErr::Bad("too many length or distance symbols"));
    }
    let mut lengths = [0u8; 320];
    for &o in ORDER.iter().take(ncode) {
        lengths[o] = b.bits(3)? as u8;
    }
    let (lencode, left) = huff_build(&lengths[..19]);
    if left != 0 {
        return Err(IErr::Bad("invalid code lengths set"));
    }
    let mut idx = 0usize;
    let mut lens = [0u8; 320];
    while idx < nlen + ndist {
        let sym = huff_decode(b, &lencode)?;
        if sym < 16 {
            lens[idx] = sym as u8;
            idx += 1;
        } else {
            let (prev, rep) = match sym {
                16 => {
                    if idx == 0 {
                        return Err(IErr::Bad("invalid bit length repeat"));
                    }
                    (lens[idx - 1], 3 + b.bits(2)? as usize)
                }
                17 => (0, 3 + b.bits(3)? as usize),
                _ => (0, 11 + b.bits(7)? as usize),
            };
            if idx + rep > nlen + ndist {
                return Err(IErr::Bad("invalid bit length repeat"));
            }
            for _ in 0..rep {
                lens[idx] = prev;
                idx += 1;
            }
        }
    }
    if lens[256] == 0 {
        return Err(IErr::Bad("invalid code -- missing end-of-block"));
    }
    let (lit, left) = huff_build(&lens[..nlen]);
    if left < 0 || (left > 0 && nlen as u16 - lit.count[0] != 1) {
        return Err(IErr::Bad("invalid literal/lengths set"));
    }
    let (dist, left) = huff_build(&lens[nlen..nlen + ndist]);
    if left < 0 || (left > 0 && ndist as u16 - dist.count[0] != 1) {
        return Err(IErr::Bad("invalid distances set"));
    }
    Ok((lit, dist))
}

fn inflate_body(data: &[u8], window: usize, out: &mut Vec<u8>) -> Result<usize, IErr> {
    let mut b = Bits { data, pos: 0, buf: 0, cnt: 0 };
    loop {
        let last = b.bits(1)?;
        match b.bits(2)? {
            0 => {
                // stored: drop the partial byte, then LEN / NLEN
                b.buf = 0;
                b.cnt = 0;
                let len = b.bits(16)? as usize;
                let nlen = b.bits(16)? as usize;
                if len != (!nlen & 0xffff) {
                    return Err(IErr::Bad("invalid stored block lengths"));
                }
                let end = b.pos + len;
                if end > data.len() {
                    // keep what is there, like zlib streaming does
                    out.extend_from_slice(&data[b.pos..]);
                    return Err(IErr::Eof);
                }
                if out.len() + len > MAX_OUT {
                    return Err(IErr::Bad("output too large"));
                }
                out.extend_from_slice(&data[b.pos..end]);
                b.pos = end;
            }
            1 => {
                let (l, d) = fixed_tables();
                codes(&mut b, out, &l, &d, window)?;
            }
            2 => {
                let (l, d) = dynamic_tables(&mut b)?;
                codes(&mut b, out, &l, &d, window)?;
            }
            _ => return Err(IErr::Bad("invalid block type")),
        }
        if last == 1 {
            break;
        }
    }
    // byte-align (bits buffered here are padding; bytes are only fetched on
    // demand so `pos` already points after the last used byte)
    Ok(b.pos)
}

fn adler32(d: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in d.chunks(5552) {
        for &x in chunk {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

/// Inflate a zlib (RFC 1950) stream at the start of `data`. Trailing bytes
/// after the stream are ignored (see `Inflated::consumed`). Input that ends
/// early yields the partial output with `complete == false`; corrupt data
/// (bad header, bad codes, bad distance, Adler-32 mismatch) is an `Err`.
pub fn zlib_inflate(data: &[u8]) -> Result<Inflated, String> {
    if data.len() < 2 {
        return Ok(Inflated { data: Vec::new(), consumed: data.len(), complete: false });
    }
    let (cmf, flg) = (data[0] as u32, data[1] as u32);
    if (cmf * 256 + flg) % 31 != 0 {
        return Err("incorrect header check".into());
    }
    if cmf & 0x0f != 8 {
        return Err("unknown compression method".into());
    }
    if (cmf >> 4) > 7 {
        return Err("invalid window size".into());
    }
    if flg & 0x20 != 0 {
        return Err("preset dictionary required".into());
    }
    let window = 1usize << ((cmf >> 4) + 8);
    let mut out = Vec::new();
    match inflate_body(&data[2..], window, &mut out) {
        Ok(used) => {
            let end = 2 + used;
            if data.len() < end + 4 {
                return Ok(Inflated { data: out, consumed: data.len(), complete: false });
            }
            let want = u32::from_be_bytes([data[end], data[end + 1], data[end + 2], data[end + 3]]);
            if want != adler32(&out) {
                return Err("incorrect data check".into());
            }
            Ok(Inflated { data: out, consumed: end + 4, complete: true })
        }
        Err(IErr::Eof) => Ok(Inflated { data: out, consumed: data.len(), complete: false }),
        Err(IErr::Bad(m)) => Err(m.to_string()),
    }
}

// ---------------------------------------------------------------------------
// RC6-CFB-1 (ASUS) + key handling
// ---------------------------------------------------------------------------

/// Parity expectation for the 44-word key (from OpenBoardView).
pub const RC6_PARITY: [u8; 44] = [
    0, 1, 1, 0, 1, 0, 1, 0, 0, 0, 1, 0, 0, 1, 1, 0, 1, 1, 0, 1, 0, 0, 0, 1, 1, 1, 0, 0, 0, 1, 0,
    0, 0, 1, 0, 0, 0, 1, 0, 0, 1, 1, 0, 1,
];

/// `_validate_fz_key`: every word's folded bit parity (complemented) must
/// match `RC6_PARITY`. Anything but exactly 44 words fails.
pub fn validate_key(key: &[u32]) -> bool {
    if key.len() != 44 {
        return false;
    }
    for (i, &w) in key.iter().enumerate() {
        let mut t = w;
        t ^= t >> 16;
        t ^= t >> 8;
        t ^= t >> 4;
        t ^= t >> 2;
        t ^= t >> 1;
        if ((!t) & 1) as u8 != RC6_PARITY[i] {
            return false;
        }
    }
    true
}

#[inline(always)]
fn rotl(a: u32, b: u32) -> u32 {
    a.rotate_left(b & 31)
}

/// One RC6 forward block on the CFB register state; returns the new A.
#[inline(always)]
fn rc6_block(a: &mut u32, b: &mut u32, c: &mut u32, d: &mut u32, k: &[u32]) {
    *b = b.wrapping_add(k[0]);
    *d = d.wrapping_add(k[1]);
    for i in 1..=20usize {
        let t = rotl(b.wrapping_mul(b.wrapping_mul(2).wrapping_add(1)), 5);
        let u = rotl(d.wrapping_mul(d.wrapping_mul(2).wrapping_add(1)), 5);
        let na = rotl(*a ^ t, u).wrapping_add(k[2 * i]);
        let nc = rotl(*c ^ u, t).wrapping_add(k[2 * i + 1]);
        let (ob, od) = (*b, *d);
        *a = ob;
        *b = nc;
        *c = od;
        *d = na;
    }
    *a = a.wrapping_add(k[42]);
    *c = c.wrapping_add(k[43]);
}

/// In-place RC6-CFB-1 decode of the whole buffer (the 4-byte size header is
/// encrypted too). `key` must hold 44 words; parity is NOT checked here.
pub fn rc6_decode(buf: &mut [u8], key: &[u32]) -> Result<(), String> {
    if key.len() != 44 {
        return Err("RC6 key must have 44 words".into());
    }
    let (mut a, mut b, mut c, mut d) = (0u32, 0u32, 0u32, 0u32);
    let mut ibuf: u128 = 0;
    for byte in buf.iter_mut() {
        rc6_block(&mut a, &mut b, &mut c, &mut d, key);
        let cur = *byte;
        *byte = cur ^ (a as u8);
        ibuf = (ibuf >> 8) | ((cur as u128) << 120);
        a = ibuf as u32;
        b = (ibuf >> 32) as u32;
        c = (ibuf >> 64) as u32;
        d = (ibuf >> 96) as u32;
    }
    Ok(())
}

/// Inverse of [`rc6_decode`] (CFB feedback is the ciphertext). Not used by
/// the parser; provided so tests can build encrypted files.
pub fn rc6_encrypt(buf: &mut [u8], key: &[u32]) -> Result<(), String> {
    if key.len() != 44 {
        return Err("RC6 key must have 44 words".into());
    }
    let (mut a, mut b, mut c, mut d) = (0u32, 0u32, 0u32, 0u32);
    let mut ibuf: u128 = 0;
    for byte in buf.iter_mut() {
        rc6_block(&mut a, &mut b, &mut c, &mut d, key);
        let ct = *byte ^ (a as u8);
        *byte = ct;
        ibuf = (ibuf >> 8) | ((ct as u128) << 120);
        a = ibuf as u32;
        b = (ibuf >> 32) as u32;
        c = (ibuf >> 64) as u32;
        d = (ibuf >> 96) as u32;
    }
    Ok(())
}

/// Python `str.isspace` (differs from char::is_whitespace on \x1c-\x1f).
fn is_py_ws(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// Python `int(tok, 16) & 0xFFFFFFFF` (sign, optional 0x, single underscores
/// between digits or right after the prefix).
fn py_int16(s: &str) -> Option<u32> {
    let mut s = s.trim_matches(is_py_ws);
    let mut neg = false;
    if let Some(r) = s.strip_prefix('-') {
        neg = true;
        s = r;
    } else if let Some(r) = s.strip_prefix('+') {
        s = r;
    }
    let mut prefixed = false;
    if s.len() >= 2 && (s.starts_with("0x") || s.starts_with("0X")) {
        s = &s[2..];
        prefixed = true;
    }
    if prefixed {
        if let Some(r) = s.strip_prefix('_') {
            s = r;
        }
    }
    if s.is_empty() || s.starts_with('_') || s.ends_with('_') || s.contains("__") {
        return None;
    }
    let mut v: u32 = 0;
    for c in s.chars() {
        if c == '_' {
            continue;
        }
        v = v.wrapping_mul(16).wrapping_add(c.to_digit(16)?);
    }
    Some(if neg { v.wrapping_neg() } else { v })
}

/// `_parse_fz_key_text`: exactly 44 hex words or None.
pub fn parse_key_text(text: &str) -> Option<Vec<u32>> {
    let mut words = Vec::new();
    for raw in splitlines(text) {
        let stripped = raw.split('#').next().unwrap_or("");
        let stripped = stripped.replace([',', ';'], " ");
        for tok in stripped.split(is_py_ws).filter(|t| !t.is_empty()) {
            let mut t = tok;
            if t.len() >= 2 && t.as_bytes()[..2].eq_ignore_ascii_case(b"0x") {
                t = &t[2..];
            }
            if t.is_empty() {
                continue;
            }
            if let Some(w) = py_int16(t) {
                words.push(w);
            }
        }
    }
    if words.len() == 44 {
        Some(words)
    } else {
        None
    }
}

/// `_resolve_fz_key` minus the explicit argument: the `FZ_KEY` environment
/// variable, then `private/fz_key.txt` in the managed data dir
/// (`BOARDVIEWER_DATA_DIR`), the current directory and next to the
/// executable. Parity is not checked here.
pub fn load_key() -> Option<Vec<u32>> {
    if let Some(env) = std::env::var_os("FZ_KEY") {
        let env = env.to_string_lossy();
        if !env.is_empty() {
            if let Some(w) = parse_key_text(&env) {
                return Some(w);
            }
        }
    }
    // Key injected at build time (CI secret BV_FZ_KEY); never stored in git.
    if let Some(k) = option_env!("BV_FZ_KEY") {
        if !k.trim().is_empty() {
            if let Some(w) = parse_key_text(k) {
                return Some(w);
            }
        }
    }
    // fz_key.txt placed directly next to the program (no folder needed).
    let mut plain: Vec<std::path::PathBuf> = Vec::new();
    if let Some(exe_dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        plain.push(exe_dir.join("fz_key.txt"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        plain.push(cwd.join("fz_key.txt"));
    }
    for p in plain {
        if let Ok(bytes) = std::fs::read(&p) {
            if let Some(w) = parse_key_text(&String::from_utf8_lossy(&bytes)) {
                return Some(w);
            }
        }
    }
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Some(m) = std::env::var_os("BOARDVIEWER_DATA_DIR") {
        if !m.is_empty() {
            dirs.push(std::path::PathBuf::from(m).join("private"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("private"));
    }
    if let Some(exe_dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        dirs.push(exe_dir.join("private"));
    }
    for d in dirs {
        let p = d.join("fz_key.txt");
        if let Ok(bytes) = std::fs::read(&p) {
            if let Some(w) = parse_key_text(&String::from_utf8_lossy(&bytes)) {
                return Some(w);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Container decode
// ---------------------------------------------------------------------------

/// Python's "is this already zlib" test: magic `78 9C` / `78 DA` at +4.
pub fn is_plain_zlib(data: &[u8]) -> bool {
    data.len() >= 6 && data[4] == 0x78 && (data[5] == 0x9C || data[5] == 0xDA)
}

/// The trailing little-endian u32 (size of the description block).
pub fn desc_size(data: &[u8]) -> Option<u32> {
    if data.len() < 4 {
        return None;
    }
    let t = &data[data.len() - 4..];
    Some(u32::from_le_bytes([t[0], t[1], t[2], t[3]]))
}

/// Byte ranges of the layout: header `0..4`, content `4..content_end`,
/// description block `content_end..len-4`, trailer `len-4..len`. When the
/// trailer is not plausible (Python: `8 < size <= len - 8`) the description
/// range is None and the content range runs to the end (the content stream
/// is self-delimiting, so inflating `data[4..]` is always correct).
pub fn split_layout(data: &[u8]) -> (std::ops::Range<usize>, Option<std::ops::Range<usize>>) {
    let n = data.len();
    if n >= 16 {
        let size = desc_size(data).unwrap_or(0) as usize;
        if size > 8 && size <= n - 8 {
            return (4..n - 4 - size, Some(n - 4 - size..n - 4));
        }
    }
    (4.min(n)..n, None)
}

/// Inflate the description block like `_decode_description`: candidates are
/// the trailer-located block, then the bytes the content inflater left over;
/// each is tried at offset 8 (after the mini-header) then 0, needing `0x78`.
/// Returns the raw bytes plus a human-readable attempt log (for fz-debug).
pub fn inflate_description(data: &[u8], tail: &[u8]) -> (Option<Vec<u8>>, String) {
    let mut cands: Vec<(&str, &[u8])> = Vec::new();
    if let (_, Some(r)) = split_layout(data) {
        cands.push(("trailer block", &data[r]));
    }
    if !tail.is_empty() {
        cands.push(("unused content tail", tail));
    }
    let mut log = String::new();
    if cands.is_empty() {
        log.push_str("no description candidate (trailer implausible, no tail)");
    }
    for (what, blk) in cands {
        for off in [8usize, 0] {
            if blk.len() > off + 2 && blk[off] == 0x78 {
                match zlib_inflate(&blk[off..]) {
                    Err(e) => log.push_str(&format!("{what}+{off}: zlib error: {e}; ")),
                    Ok(i) if i.data.is_empty() => log.push_str(&format!("{what}+{off}: empty; ")),
                    Ok(i) => {
                        log.push_str(&format!(
                            "{what}+{off}: inflated {} bytes{}",
                            i.data.len(),
                            if i.complete { "" } else { " (truncated stream)" }
                        ));
                        return (Some(i.data), log);
                    }
                }
            } else {
                log.push_str(&format!("{what}+{off}: no zlib magic; "));
            }
        }
    }
    (None, log)
}

/// `_decode_text`: BOM text is cp950 in the Python parser; without a code
/// table here, pure-ASCII lines are identical and any line with high bytes
/// decodes as latin-1 (Python's own fallback for invalid cp950).
fn decode_desc_text(raw: &[u8]) -> String {
    raw.iter().map(|&b| b as char).collect()
}

/// Python surfaces the raw `zlib.error`; same text (`Error -3 ...`).
fn zlib_err(e: &str) -> String {
    if e == "preset dictionary required" {
        "Error 2 while decompressing data".to_string()
    } else {
        format!("Error -3 while decompressing data: {e}")
    }
}

fn check_key(name: &str, data: &[u8], key: Option<&[u32]>) -> Result<Vec<u8>, String> {
    let key = match key {
        Some(k) if k.len() == 44 => k,
        _ => {
            return Err(format!(
                "{name}: ASUS-style FZ file (RC6-encrypted body). \
                 This needs an FZKey (44 x 32-bit hex words). Supply one via \
                 private/fz_key.txt, the FZ_KEY environment variable, or the \
                 key= argument (the viewer prompts for it on open)."
            ))
        }
    };
    if !validate_key(key) {
        return Err(format!(
            "{name}: FZKey failed parity check \u{2014} the 44 words \
             don't match OpenBoardView's expected parity array. \
             Verify the key."
        ));
    }
    let mut buf = data.to_vec();
    rc6_decode(&mut buf, key)?;
    Ok(buf)
}

/// Decode an FZ file into (Extracta content bytes, description text).
/// Both regions are inflated separately; the description is optional
/// metadata and never fails the decode.
fn decode_parts(data: &[u8], name: &str, key: Option<&[u32]>) -> Result<(Vec<u8>, String), String> {
    if data.len() < 12 {
        return Err(format!("{name}: file too short for FZ format"));
    }
    let owned;
    let buf: &[u8] = if is_plain_zlib(data) {
        data
    } else {
        owned = check_key(name, data, key)?;
        &owned
    };
    let inf = zlib_inflate(&buf[4..])
        .map_err(|e| zlib_err(&e))?;
    let tail: &[u8] = if inf.complete { &buf[4 + inf.consumed..] } else { &[] };
    let descr = inflate_description(buf, tail).0.map(|r| decode_desc_text(&r)).unwrap_or_default();
    Ok((inf.data, descr))
}

// ---------------------------------------------------------------------------
// Description (BOM) block -> per-component props
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Bom {
    part_number: String,
    description: String,
    qty: String,
    alternates: Vec<String>,
}

fn is_isalnum(c: char) -> bool {
    c.is_alphanumeric()
}

/// `_parse_descriptions`. Entries are shared between refdes (Python aliases
/// one dict), hence indices into `entries`.
fn parse_descriptions(descr: &str) -> (Vec<String>, HashMap<String, usize>, Vec<Bom>) {
    let mut order: Vec<String> = Vec::new();
    let mut out: HashMap<String, usize> = HashMap::new();
    let mut entries: Vec<Bom> = Vec::new();
    let mut cols: Option<Vec<String>> = None;
    let mut current: Option<usize> = None;
    macro_rules! put {
        ($r:expr, $i:expr) => {{
            if !out.contains_key($r) {
                order.push($r.to_string());
            }
            out.insert($r.to_string(), $i);
        }};
    }
    for line in splitlines(descr) {
        let cells: Vec<String> = line.split('\t').map(|c| c.trim_matches(is_py_ws).to_string()).collect();
        if !cells.iter().any(|c| !c.is_empty()) {
            continue;
        }
        let Some(cols_v) = cols.as_ref() else {
            if cells.iter().any(|c| c == "PARTNUMBER") && cells.iter().any(|c| c == "LOCATION") {
                cols = Some(cells);
            }
            continue;
        };
        // dict(zip(cols, cells)): later duplicates win
        let mut row: HashMap<&str, &str> = HashMap::new();
        for (c, v) in cols_v.iter().zip(cells.iter()) {
            row.insert(c.as_str(), v.as_str());
        }
        let mut chars = cells[0].chars();
        let is_alt = chars.next() == Some('s') && chars.next().is_some_and(is_isalnum);
        if is_alt {
            let mut alt = cells[0][1..].to_string();
            if cells.len() > 1 && !cells[1].is_empty() {
                alt.push_str("  ");
                alt.push_str(&cells[1]);
            }
            let refs: Vec<&str> = if cells.len() >= 4 {
                row.get("LOCATION").copied().unwrap_or("").split(is_py_ws).filter(|t| !t.is_empty()).collect()
            } else {
                Vec::new()
            };
            if !refs.is_empty() {
                for r in refs {
                    let i = match out.get(r) {
                        Some(&i) => i,
                        None => {
                            entries.push(Bom::default());
                            let i = entries.len() - 1;
                            put!(r, i);
                            i
                        }
                    };
                    if !entries[i].alternates.contains(&alt) {
                        entries[i].alternates.push(alt.clone());
                    }
                }
            } else if let Some(c) = current {
                entries[c].alternates.push(alt);
            }
            continue;
        }
        if cells.len() < 4 {
            current = None;
            continue;
        }
        let g = |k: &str| row.get(k).copied().unwrap_or("").to_string();
        entries.push(Bom {
            part_number: g("PARTNUMBER"),
            description: g("DESCRIPTION"),
            qty: g("QTY"),
            alternates: Vec::new(),
        });
        let cur = entries.len() - 1;
        current = Some(cur);
        for r in row.get("LOCATION").copied().unwrap_or("").split(is_py_ws).filter(|t| !t.is_empty()) {
            match out.get(r).copied() {
                None => put!(r, cur),
                Some(e) if entries[e].part_number.is_empty() => {
                    let (p, d, q) = (
                        entries[cur].part_number.clone(),
                        entries[cur].description.clone(),
                        entries[cur].qty.clone(),
                    );
                    entries[e].part_number = p;
                    entries[e].description = d;
                    entries[e].qty = q;
                }
                Some(_) => {}
            }
        }
    }
    (order, out, entries)
}

/// `_apply_descriptions`: BOM props per refdes, in Python's key order
/// (description, part_number, alternate N), then anything already present.
struct BomIndex {
    out: HashMap<String, usize>,
    stripped: HashMap<String, usize>,
    entries: Vec<Bom>,
}

fn bom_index(descr: &str) -> Option<BomIndex> {
    let (order, out, entries) = parse_descriptions(descr);
    if order.is_empty() {
        return None;
    }
    let mut stripped: HashMap<String, usize> = HashMap::new();
    for r in &order {
        if let Some((base, tail)) = r.rsplit_once('_') {
            if !base.is_empty() && !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit() || "\u{b2}\u{b3}\u{b9}".contains(c)) {
                stripped.entry(base.to_string()).or_insert(out[r]);
            }
        }
    }
    Some(BomIndex { out, stripped, entries })
}

fn bom_props(ix: &BomIndex, refdes: &str) -> Option<Vec<(String, String)>> {
    let e = ix.out.get(refdes).or_else(|| ix.stripped.get(refdes))?;
    let ent = &ix.entries[*e];
    let mut props = Vec::new();
    if !ent.description.is_empty() {
        props.push(("description".to_string(), ent.description.clone()));
    }
    if !ent.part_number.is_empty() {
        props.push(("part_number".to_string(), ent.part_number.clone()));
    }
    for (i, a) in ent.alternates.iter().enumerate() {
        props.push((format!("alternate {}", i + 1), a.clone()));
    }
    Some(props)
}

/// Everything a parse yields: the flat board plus what the Python
/// `Component.props` carried (BOM fields, then `outline`), per component
/// index. `Board` has no props field, so they live here.
pub struct FzParts {
    pub board: Board,
    pub props: Vec<Vec<(String, String)>>,
    /// `S!` row counts per schema (first column name), file order.
    pub sections: Vec<(String, usize)>,
}

// ---------------------------------------------------------------------------
// Extracta text -> Board
// ---------------------------------------------------------------------------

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

/// `_parse_float`: strip, empty -> 0.0, comma is a decimal point.
fn parse_float(s: &str) -> Option<f64> {
    let t = s.trim_matches(is_py_ws);
    if t.is_empty() {
        return Some(0.0);
    }
    if t.contains(',') {
        py_float(&t.replace(',', "."))
    } else {
        py_float(t)
    }
}

fn py_min2(a: f64, b: f64) -> f64 {
    if b < a {
        b
    } else {
        a
    }
}
fn py_max2(a: f64, b: f64) -> f64 {
    if b > a {
        b
    } else {
        a
    }
}

const OUTLINE_CLASSES: [&str; 3] = ["PLACE_BOUND", "SILKSCREEN", "ASSEMBLY"];

fn outline_class(sub: &str) -> Option<usize> {
    let up = sub.trim_matches(is_py_ws).to_uppercase();
    OUTLINE_CLASSES.iter().position(|c| up.starts_with(c))
}

fn unit_scale(lines: &[&str]) -> f64 {
    for line in lines.iter().take(8) {
        let line = line.trim_matches(is_py_ws);
        let upper_starts = |p: &str| line.len() >= p.len() && line.is_char_boundary(p.len()) && line[..p.len()].eq_ignore_ascii_case(p);
        let unit: Option<&str> = if upper_starts("A!UNIT!") {
            if line.matches('!').count() >= 2 {
                line.split('!').nth(2)
            } else {
                Some("")
            }
        } else if upper_starts("UNIT:") {
            line.split_once(':').map(|x| x.1)
        } else {
            None
        };
        if let Some(u) = unit {
            let u = u.trim_matches(is_py_ws).to_lowercase();
            return match u.as_str() {
                "mils" | "mil" => 1.0,
                "millimeters" | "millimeter" | "mm" => 1000.0 / 25.4,
                "inches" | "inch" | "in" => 1000.0,
                "microns" | "micron" | "um" => 1.0 / 25.4,
                _ => 1.0,
            };
        }
    }
    1.0
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Comp,
    Pin,
    Graphic,
    Via,
    Other,
}

struct Schema {
    n: usize,
    kind: Kind,
    /// column name -> index of its LAST occurrence (dict(zip(...)) semantics)
    idx: HashMap<String, usize>,
    has_sym_x: bool,
}

impl Schema {
    fn new(cols: Vec<&str>) -> Schema {
        let mut idx = HashMap::new();
        for (i, c) in cols.iter().enumerate() {
            idx.insert((*c).to_string(), i);
        }
        let has = |k: &str| idx.contains_key(k);
        let first = cols.first().copied();
        let kind = if first == Some("REFDES") && has("SYM_NAME") && has("SYM_ROTATE") {
            Kind::Comp
        } else if first == Some("NET_NAME") && has("PIN_X") {
            Kind::Pin
        } else if has("GRAPHIC_DATA_NAME") && has("REFDES") && has("SUBCLASS") {
            Kind::Graphic
        } else if first == Some("TESTVIA") && has("VIA_X") {
            Kind::Via
        } else {
            Kind::Other
        };
        let has_sym_x = has("SYM_X");
        Schema { n: cols.len(), kind, idx, has_sym_x }
    }
    fn get<'a>(&self, vals: &[&'a str], k: &str) -> Option<&'a str> {
        self.idx.get(k).map(|&i| vals[i])
    }
}

/// `_split`: drop the leading `A`/`S` cell and one trailing empty cell.
fn split_row(line: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = line.split('!').collect();
    if parts.last() == Some(&"") {
        parts.pop();
    }
    parts.remove(0);
    parts
}

struct Comp {
    refdes: String,
    x: f64,
    y: f64,
    rot: f64,
    bottom: bool,
    device: String,
}

struct PinRec {
    num: String,
    net: String,
    xy: Option<(f64, f64)>,
}

fn graphic_points(sc: &Schema, v: &[&str]) -> Vec<(f64, f64)> {
    let g = |k: &str| sc.get(v, k).unwrap_or("");
    let kind = g("GRAPHIC_DATA_NAME").trim_matches(is_py_ws).to_uppercase();
    let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
        parse_float(g("GRAPHIC_DATA_1")),
        parse_float(g("GRAPHIC_DATA_2")),
        parse_float(g("GRAPHIC_DATA_3")),
        parse_float(g("GRAPHIC_DATA_4")),
    ) else {
        return Vec::new();
    };
    if kind == "LINE" || kind == "RECTANGLE" {
        return vec![(x1, y1), (x2, y2), (x1, y2), (x2, y1)];
    }
    if kind == "ARC" {
        let mut pts = vec![(x1, y1), (x2, y2)];
        let (Some(cx), Some(cy), Some(r)) = (
            parse_float(g("GRAPHIC_DATA_5")),
            parse_float(g("GRAPHIC_DATA_6")),
            parse_float(g("GRAPHIC_DATA_7")),
        ) else {
            return pts;
        };
        if r > 0.0 && (x1 - x2).abs() < 1e-6 && (y1 - y2).abs() < 1e-6 {
            pts.extend([(cx - r, cy), (cx + r, cy), (cx, cy - r), (cx, cy + r)]);
        }
        return pts;
    }
    Vec::new()
}

/// `_graphic_local_bbox`.
fn graphic_local_bbox(
    c: &Comp,
    by_cls: Option<&[Vec<(f64, f64)>; 3]>,
    local_pins: &[(String, f64, f64, u32)],
    slack: f64,
) -> Option<[f64; 4]> {
    let by_cls = by_cls?;
    let cls = (0..3).find(|&i| !by_cls[i].is_empty())?;
    let theta = (-c.rot).to_radians();
    let (ct, st) = (theta.cos(), theta.sin());
    let mut it = by_cls[cls].iter().map(|&(px, py)| {
        let rx = px - c.x;
        let ry = py - c.y;
        (rx * ct - ry * st, rx * st + ry * ct)
    });
    let (fx, fy) = it.next()?;
    let (mut x0, mut y0, mut x1, mut y1) = (fx, fy, fx, fy);
    for (x, y) in it {
        x0 = py_min2(x0, x);
        x1 = py_max2(x1, x);
        y0 = py_min2(y0, y);
        y1 = py_max2(y1, y);
    }
    if let Some(first) = local_pins.first() {
        let (mut px0, mut py0, mut px1, mut py1) = (first.1, first.2, first.1, first.2);
        for p in &local_pins[1..] {
            px0 = py_min2(px0, p.1);
            px1 = py_max2(px1, p.1);
            py0 = py_min2(py0, p.2);
            py1 = py_max2(py1, p.2);
        }
        let limit = 4.0 * py_max2(px1 - px0, py1 - py0) + slack;
        if py_max2(x1 - x0, y1 - y0) > limit {
            return None;
        }
        x0 = py_min2(x0, px0);
        y0 = py_min2(y0, py0);
        x1 = py_max2(x1, px1);
        y1 = py_max2(y1, py1);
    }
    if x1 - x0 <= 0.0 || y1 - y0 <= 0.0 {
        return None;
    }
    Some([x0, y0, x1, y1])
}

fn mean_xy(coords: &[(f64, f64)]) -> (f64, f64) {
    let n = coords.len() as f64;
    let sx: f64 = coords.iter().fold(0.0, |a, c| a + c.0);
    let sy: f64 = coords.iter().fold(0.0, |a, c| a + c.1);
    (sx / n, sy / n)
}

fn parse_extracta(text: &str) -> (Board, Vec<Option<&'static str>>, Vec<(String, usize)>) {
    let lines = splitlines(text);
    let mut sections: Vec<(String, usize)> = Vec::new();
    let scale = unit_scale(&lines);

    let mut comps: Vec<Comp> = Vec::new();
    let mut comp_idx: HashMap<String, usize> = HashMap::new();
    let mut pin_recs: Vec<(String, PinRec)> = Vec::new(); // (stripped refdes, rec)
    let mut graphics: HashMap<String, [Vec<(f64, f64)>; 3]> = HashMap::new();

    let mut vias: Vec<(f64, f64, String)> = Vec::new();
    let mut schema: Option<Schema> = None;
    for line in &lines {
        if line.is_empty() {
            continue;
        }
        if line.starts_with("A!") {
            let cols = split_row(line);
            sections.push((cols.first().copied().unwrap_or("").to_string(), 0));
            schema = Some(Schema::new(cols));
            continue;
        }
        let Some(sc) = schema.as_ref() else { continue };
        if !line.starts_with("S!") {
            continue;
        }
        if let Some(l) = sections.last_mut() {
            l.1 += 1;
        }
        let v = split_row(line);
        if v.len() != sc.n {
            continue;
        }
        match sc.kind {
            Kind::Comp => {
                let refdes = sc.get(&v, "REFDES").unwrap_or("");
                if refdes.is_empty() {
                    continue;
                }
                let rot = parse_float(sc.get(&v, "SYM_ROTATE").unwrap_or("0")).unwrap_or(0.0);
                let (x, y) = if sc.has_sym_x {
                    match (
                        parse_float(sc.get(&v, "SYM_X").unwrap_or("0")),
                        parse_float(sc.get(&v, "SYM_Y").unwrap_or("0")),
                    ) {
                        (Some(x), Some(y)) => (x, y),
                        _ => (0.0, 0.0),
                    }
                } else {
                    (f64::NAN, f64::NAN)
                };
                let mirror = sc.get(&v, "SYM_MIRROR").unwrap_or("NO").trim_matches(is_py_ws).to_uppercase();
                let c = Comp {
                    refdes: refdes.to_string(),
                    x,
                    y,
                    rot,
                    bottom: mirror == "YES",
                    device: sc.get(&v, "SYM_NAME").unwrap_or("").to_string(),
                };
                match comp_idx.get(refdes) {
                    Some(&i) => comps[i] = c,
                    None => {
                        comp_idx.insert(refdes.to_string(), comps.len());
                        comps.push(c);
                    }
                }
            }
            Kind::Pin => {
                let xy = match (
                    parse_float(sc.get(&v, "PIN_X").unwrap_or("0")),
                    parse_float(sc.get(&v, "PIN_Y").unwrap_or("0")),
                ) {
                    (Some(x), Some(y)) => Some((x, y)),
                    _ => None,
                };
                pin_recs.push((
                    sc.get(&v, "REFDES").unwrap_or("").trim_matches(is_py_ws).to_string(),
                    PinRec {
                        num: sc.get(&v, "PIN_NUMBER").unwrap_or("").trim_matches(is_py_ws).to_string(),
                        net: sc.get(&v, "NET_NAME").unwrap_or("").trim_matches(is_py_ws).to_string(),
                        xy,
                    },
                ));
            }
            Kind::Graphic => {
                let refdes = sc.get(&v, "REFDES").unwrap_or("").trim_matches(is_py_ws);
                let cls = outline_class(sc.get(&v, "SUBCLASS").unwrap_or(""));
                if let (false, Some(cls)) = (refdes.is_empty(), cls) {
                    let pts = graphic_points(sc, &v);
                    if !pts.is_empty() {
                        graphics.entry(refdes.to_string()).or_default()[cls].extend(pts);
                    }
                }
            }
            Kind::Via => {
                let x = parse_float(sc.get(&v, "VIA_X").unwrap_or(""));
                let y = parse_float(sc.get(&v, "VIA_Y").unwrap_or(""));
                if let (Some(x), Some(y)) = (x, y) {
                    let net = sc.get(&v, "NET_NAME").unwrap_or("").trim_matches(is_py_ws);
                    vias.push((x, y, net.to_string()));
                }
            }
            Kind::Other => {}
        }
    }

    // group pin records by refdes (insertion order)
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut group_idx: HashMap<&str, usize> = HashMap::new();
    for (i, (r, p)) in pin_recs.iter().enumerate() {
        if r.is_empty() || p.num.is_empty() {
            continue;
        }
        match group_idx.get(r.as_str()) {
            Some(&g) => groups[g].1.push(i),
            None => {
                group_idx.insert(r.as_str(), groups.len());
                groups.push((r.clone(), vec![i]));
            }
        }
    }

    // canonical pin names + nets
    let mut names: Vec<Vec<String>> = Vec::with_capacity(groups.len());
    let mut nets: Vec<String> = Vec::new();
    let mut net_idx: HashMap<String, u32> = HashMap::new();
    let mut net_of: HashMap<usize, u32> = HashMap::new(); // pin rec -> net
    for (_, recs) in &groups {
        let raw: Vec<&str> = recs.iter().map(|&i| pin_recs[i].1.num.as_str()).collect();
        let uniq: HashSet<&str> = raw.iter().copied().collect();
        let nm: Vec<String> = if uniq.len() == raw.len() {
            raw.iter().map(|s| s.to_string()).collect()
        } else {
            (1..=recs.len()).map(|i| i.to_string()).collect()
        };
        for &ri in recs {
            let net = &pin_recs[ri].1.net;
            if !net.is_empty() {
                let ni = match net_idx.get(net) {
                    Some(&n) => n,
                    None => {
                        nets.push(net.clone());
                        net_idx.insert(net.clone(), nets.len() as u32 - 1);
                        nets.len() as u32 - 1
                    }
                };
                net_of.insert(ri, ni);
            }
        }
        names.push(nm);
    }

    let group_of = |refdes: &str| group_idx.get(refdes).copied();
    let coords_of = |g: usize| -> Vec<(f64, f64)> {
        groups[g].1.iter().filter_map(|&i| pin_recs[i].1.xy).collect()
    };

    // ASUS: fill NaN positions from the pin centroid, drop the unplaceable
    for c in comps.iter_mut() {
        if !(c.x.is_nan() || c.y.is_nan()) {
            continue;
        }
        if let Some(g) = group_of(&c.refdes) {
            let co = coords_of(g);
            if !co.is_empty() {
                let (mx, my) = mean_xy(&co);
                c.x = mx;
                c.y = my;
            }
        }
    }
    comps.retain(|c| !(c.x.is_nan() || c.y.is_nan()));
    let mut have: HashSet<String> = comps.iter().map(|c| c.refdes.clone()).collect();

    // pin-only refdes get a synthetic top-side component at their centroid
    for (refdes, _) in &groups {
        if have.contains(refdes) {
            continue;
        }
        let g = group_idx[refdes.as_str()];
        let co = coords_of(g);
        if co.is_empty() {
            continue;
        }
        let (cx, cy) = mean_xy(&co);
        have.insert(refdes.clone());
        comps.push(Comp { refdes: refdes.clone(), x: cx, y: cy, rot: 0.0, bottom: false, device: refdes.clone() });
    }

    // shapes -> Board
    let mut board = Board::default();
    // test vias go through the board, so they show on both sides
    for (x, y, net) in vias {
        for layer in [Layer::Top, Layer::Bottom] {
            board.raw_tests.push((x * scale, y * scale, layer, net.clone()));
        }
    }
    let mut labels: Vec<Option<&'static str>> = Vec::new();
    board.nets = nets;
    for c in &comps {
        let comp_i = board.components.len() as u32;
        let pin_start = board.pins.len() as u32;
        // pin offsets in the part frame (before scaling)
        let mut local: Vec<(String, f64, f64, u32)> = Vec::new();
        if let Some(g) = group_of(&c.refdes) {
            let theta = (-c.rot).to_radians();
            let (ct, st) = (theta.cos(), theta.sin());
            for (i, &ri) in groups[g].1.iter().enumerate() {
                let Some((px, py)) = pin_recs[ri].1.xy else { continue };
                let rx = px - c.x;
                let ry = py - c.y;
                let dx = rx * ct - ry * st;
                let dy = rx * st + ry * ct;
                local.push((names[g][i].clone(), dx, dy, net_of.get(&ri).copied().unwrap_or(NO_NET)));
            }
        }
        let bbox_o = graphic_local_bbox(c, graphics.get(&c.refdes), &local, 1000.0 / scale);

        let (cx, cy) = (c.x * scale, c.y * scale);
        let bbox_o = bbox_o.map(|b| [b[0] * scale, b[1] * scale, b[2] * scale, b[3] * scale]);
        let th = c.rot.to_radians();
        let (co, si) = (th.cos(), th.sin());
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (name, dx, dy, net) in local {
            let (dx, dy) = (dx * scale, dy * scale);
            let wx = cx + dx * co - dy * si;
            let wy = cy + dx * si + dy * co;
            x0 = x0.min(wx);
            x1 = x1.max(wx);
            y0 = y0.min(wy);
            y1 = y1.max(wy);
            board.pins.push(Pin { name: name.into(), x: wx, y: wy, net, comp: comp_i });
        }
        let n = board.pins.len() as u32 - pin_start;
        let mut bbox = if n == 0 { [cx, cy, cx, cy] } else { [x0, y0, x1, y1] };
        if let Some(b) = bbox_o {
            for (rx, ry) in [(b[0], b[1]), (b[2], b[1]), (b[2], b[3]), (b[0], b[3])] {
                let wx = cx + rx * co - ry * si;
                let wy = cy + rx * si + ry * co;
                bbox = [bbox[0].min(wx), bbox[1].min(wy), bbox[2].max(wx), bbox[3].max(wy)];
            }
        }
        labels.push(bbox_o.and_then(|_| {
            let g = graphics.get(&c.refdes)?;
            (0..3).find(|&i| !g[i].is_empty()).map(|i| ["place bound", "silkscreen", "assembly"][i])
        }));
        board.components.push(Component {
            refdes: c.refdes.clone(),
            device: c.device.clone().into(),
            shape: c.refdes.clone().into(),
            x: cx,
            y: cy,
            layer: if c.bottom { Layer::Bottom } else { Layer::Top },
            pin_start,
            pin_count: n,
            bbox,
            rot: c.rot,
            local_bbox: bbox_o,
            poly: None,
            pad_pitch: 0.0,
            max_pin_name_len: 0,
        });
    }
    (board, labels, sections)
}

/// Full parse: board + props + section summary.
pub fn parse_full(data: &[u8], name: &str, key: Option<&[u32]>) -> Result<FzParts, String> {
    let (content, descr) = decode_parts(data, name, key)?;
    // latin-1: every byte is the char of the same value
    let text: String = content.iter().map(|&b| b as char).collect();
    let (board, labels, sections) = parse_extracta(&text);
    let ix = if descr.is_empty() { None } else { bom_index(&descr) };
    let props = board
        .components
        .iter()
        .zip(labels)
        .map(|(c, l)| {
            let mut p = ix.as_ref().and_then(|ix| bom_props(ix, &c.refdes)).unwrap_or_default();
            if let Some(l) = l {
                p.push(("outline".to_string(), l.to_string()));
            }
            p
        })
        .collect();
    Ok(FzParts { board, props, sections })
}

/// Parse a `.fz` file. `key` is the 44-word RC6 key for ASUS files (ignored
/// for zlib/ASRock ones); a slice that is not 44 words long counts as no key.
pub fn parse_bytes(data: &[u8], name: &str, key: Option<&[u32]>) -> Result<Board, String> {
    parse_full(data, name, key).map(|p| p.board)
}
