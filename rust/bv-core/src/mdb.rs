// SPDX-License-Identifier: LGPL-3.0-or-later
//! Minimal dependency-free reader for Microsoft Access "Jet 4" (.mdb) files.
//! Read-only; never panics on malformed input (all access is bounds-checked).

const PAGE: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColType {
    Bool,
    Byte,
    Int,
    Long,
    Money,
    Float,
    Double,
    DateTime,
    Binary,
    Text,
    Ole,
    Memo,
    Guid,
    Numeric,
    BigInt,
    Complex,
    Unknown(u8),
}

impl ColType {
    fn from_code(c: u8) -> ColType {
        match c {
            1 => ColType::Bool,
            2 => ColType::Byte,
            3 => ColType::Int,
            4 => ColType::Long,
            5 => ColType::Money,
            6 => ColType::Float,
            7 => ColType::Double,
            8 => ColType::DateTime,
            9 => ColType::Binary,
            10 => ColType::Text,
            11 => ColType::Ole,
            12 => ColType::Memo,
            15 => ColType::Guid,
            16 => ColType::Numeric,
            18 => ColType::Complex,
            19 => ColType::BigInt,
            x => ColType::Unknown(x),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    Bool(bool),
}

#[derive(Debug, Clone)]
struct ColDef {
    name: String,
    ty: ColType,
    col_num: usize,
    var_num: usize,
    fixed: bool,
    fixed_off: usize,
    size: usize,
}

struct TDef {
    num_rows: u32,
    cols: Vec<ColDef>,
    usage_ptr: u32,
}

#[derive(Debug, Clone)]
pub struct Table {
    pub name: String,
    pub columns: Vec<(String, ColType)>,
    pub rows: Vec<Vec<Value>>,
    /// Row count recorded in the table definition.
    pub declared_rows: u32,
    /// Data pages found through the usage map.
    pub pages: Vec<u32>,
    /// Non-fatal problems (skipped rows, undecodable values...).
    pub warnings: Vec<String>,
}

pub struct Mdb {
    data: Vec<u8>,
    /// (name, tdef page) of user tables
    catalog: Vec<(String, u32)>,
}

fn u16le(b: &[u8], o: usize) -> Option<usize> {
    let s = b.get(o..o.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]) as usize)
}
fn u32le(b: &[u8], o: usize) -> Option<u32> {
    let s = b.get(o..o.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn utf16(b: &[u8]) -> String {
    let it = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
    char::decode_utf16(it)
        .map(|r| r.unwrap_or('\u{fffd}'))
        .collect()
}

/// Decode a Jet4 text value (UTF-16LE, optionally "compressed unicode").
fn decode_text(b: &[u8]) -> String {
    if b.len() >= 2 && b[0] == 0xFF && b[1] == 0xFE {
        let mut out = String::new();
        let mut compressed = true;
        let mut i = 2;
        while i < b.len() {
            if b[i] == 0 {
                compressed = !compressed;
                i += 1;
            } else if compressed {
                out.push(b[i] as char); // Latin-1 / cp1252 approximation
                i += 1;
            } else {
                if i + 1 >= b.len() {
                    break;
                }
                let u = u16::from_le_bytes([b[i], b[i + 1]]);
                out.push(char::from_u32(u as u32).unwrap_or('\u{fffd}'));
                i += 2;
            }
        }
        out
    } else {
        utf16(b)
    }
}

impl Mdb {
    pub fn open(bytes: Vec<u8>) -> Result<Mdb, String> {
        if bytes.len() < 2 * PAGE || bytes.len() % PAGE != 0 {
            return Err(format!("bad file size {}", bytes.len()));
        }
        if bytes.get(4..19) != Some(b"Standard Jet DB") {
            return Err("not a Jet database (bad magic)".into());
        }
        if bytes[0x14] != 0x01 {
            return Err(format!("unsupported Jet version byte 0x{:02x} (need Jet4)", bytes[0x14]));
        }
        let mut m = Mdb { data: bytes, catalog: vec![] };
        let t = m.read_table_at("MSysObjects", 2)?;
        let ix = |n: &str| t.columns.iter().position(|c| c.0.eq_ignore_ascii_case(n));
        let (ni, ti, ii) = match (ix("Name"), ix("Type"), ix("Id")) {
            (Some(a), Some(b), Some(c)) => (a, b, c),
            _ => return Err("MSysObjects lacks Name/Type/Id".into()),
        };
        let fi = ix("Flags");
        let mut cat = vec![];
        for r in &t.rows {
            let (name, ty, id) = match (&r[ni], &r[ti], &r[ii]) {
                (Value::Text(n), Value::Int(t), Value::Int(i)) => (n.clone(), *t, *i),
                _ => continue,
            };
            if ty != 1 || name.starts_with("MSys") {
                continue;
            }
            if let Some(f) = fi {
                if let Value::Int(f) = r[f] {
                    if (f as u32) & 0x8000_0002 != 0 {
                        continue;
                    }
                }
            }
            cat.push((name, (id as u32) & 0x00FF_FFFF));
        }
        m.catalog = cat;
        Ok(m)
    }

    pub fn tables(&self) -> Vec<String> {
        self.catalog.iter().map(|c| c.0.clone()).collect()
    }

    pub fn table(&self, name: &str) -> Result<Table, String> {
        let pg = self
            .catalog
            .iter()
            .find(|c| c.0 == name)
            .ok_or_else(|| format!("no such table {name}"))?
            .1;
        self.read_table_at(name, pg)
    }

    /// Independent cross-check: data pages whose owner is `tdef_page`, found by scanning.
    pub fn scan_pages_for(&self, name: &str) -> Vec<u32> {
        let pg = match self.catalog.iter().find(|c| c.0 == name) {
            Some(c) => c.1,
            None => return vec![],
        };
        (0..self.npages())
            .filter(|&p| {
                let b = self.page(p).unwrap_or(&[]);
                b.first() == Some(&1) && u32le(b, 4) == Some(pg)
            })
            .collect()
    }

    fn npages(&self) -> u32 {
        (self.data.len() / PAGE) as u32
    }

    fn page(&self, n: u32) -> Option<&[u8]> {
        let s = (n as usize).checked_mul(PAGE)?;
        self.data.get(s..s.checked_add(PAGE)?)
    }

    /// Row slot on a data page: (start, end, flags).
    fn slot(&self, pg: u32, row: usize) -> Option<(usize, usize, usize)> {
        let p = self.page(pg)?;
        if p[0] != 1 {
            return None;
        }
        let n = u16le(p, 12)?;
        if row >= n {
            return None;
        }
        let off = u16le(p, 14 + 2 * row)?;
        let start = off & 0x1FFF;
        let flags = off & 0xE000;
        let end = if row == 0 { PAGE } else { u16le(p, 14 + 2 * (row - 1))? & 0x1FFF };
        if start > end || end > PAGE || start < 14 + 2 * n {
            return None;
        }
        Some((start, end, flags))
    }

    /// Row bytes for (page,row), following overflow pointers; deleted -> None.
    fn row_bytes(&self, pg: u32, row: usize, follow_deleted: bool) -> Option<&[u8]> {
        let mut pg = pg;
        let mut row = row;
        for _ in 0..8 {
            let (s, e, fl) = self.slot(pg, row)?;
            if fl & 0x8000 != 0 && !follow_deleted {
                return None;
            }
            let p = self.page(pg)?;
            if fl & 0x4000 != 0 {
                let ptr = u32le(p, s)?;
                if e - s < 4 {
                    return None;
                }
                pg = ptr >> 8;
                row = (ptr & 0xFF) as usize;
                continue;
            }
            return p.get(s..e);
        }
        None
    }

    fn read_tdef(&self, pg: u32) -> Result<TDef, String> {
        let first = self.page(pg).ok_or("tdef page out of range")?;
        if first[0] != 2 {
            return Err(format!("page {pg} is not a table definition (type {})", first[0]));
        }
        let mut buf = first.to_vec();
        let mut next = u32le(first, 4).unwrap_or(0);
        let mut guard = 0;
        while next != 0 && guard < 4096 {
            let p = self.page(next).ok_or("tdef chain out of range")?;
            if p[0] != 2 {
                return Err("tdef chain page has wrong type".into());
            }
            buf.extend_from_slice(&p[8..]);
            next = u32le(p, 4).unwrap_or(0);
            guard += 1;
        }
        let num_rows = u32le(&buf, 16).ok_or("short tdef")?;
        let ncols = u16le(&buf, 45).ok_or("short tdef")?;
        let nridx = u32le(&buf, 51).ok_or("short tdef")? as usize;
        let usage_ptr = u32le(&buf, 55).ok_or("short tdef")?;
        if nridx > 1000 || ncols > 4096 {
            return Err("implausible tdef counts".into());
        }
        let mut pos = 63 + nridx * 12;
        let mut cols = vec![];
        for _ in 0..ncols {
            let d = buf.get(pos..pos + 25).ok_or("short column descriptor")?;
            cols.push(ColDef {
                name: String::new(),
                ty: ColType::from_code(d[0]),
                col_num: u16le(d, 5).unwrap_or(0),
                var_num: u16le(d, 7).unwrap_or(0),
                fixed: d[15] & 1 != 0,
                fixed_off: u16le(d, 21).unwrap_or(0),
                size: u16le(d, 23).unwrap_or(0),
            });
            pos += 25;
        }
        for c in cols.iter_mut() {
            let len = u16le(&buf, pos).ok_or("short column name")?;
            let nm = buf.get(pos + 2..pos + 2 + len).ok_or("short column name")?;
            c.name = utf16(nm);
            pos += 2 + len;
        }
        cols.sort_by_key(|c| c.col_num);
        Ok(TDef { num_rows, cols, usage_ptr })
    }

    fn usage_pages(&self, ptr: u32) -> Result<Vec<u32>, String> {
        let row = self
            .row_bytes(ptr >> 8, (ptr & 0xFF) as usize, true)
            .ok_or("usage map row unreadable")?;
        let mut out = vec![];
        let np = self.npages();
        match row.first() {
            Some(0) => {
                let start = u32le(row, 1).ok_or("short usage map")?;
                for (i, &b) in row.iter().enumerate().skip(5) {
                    for bit in 0..8 {
                        if b & (1 << bit) != 0 {
                            let p = start as u64 + ((i - 5) * 8 + bit) as u64;
                            if p < np as u64 {
                                out.push(p as u32);
                            }
                        }
                    }
                }
            }
            Some(1) => {
                let per = (PAGE - 4) * 8;
                let mut i = 0;
                while let Some(mp) = u32le(row, 1 + 4 * i) {
                    if mp != 0 {
                        if let Some(p) = self.page(mp) {
                            for (j, &b) in p.iter().enumerate().skip(4) {
                                for bit in 0..8 {
                                    if b & (1 << bit) != 0 {
                                        let pg = (i * per + (j - 4) * 8 + bit) as u64;
                                        if pg < np as u64 {
                                            out.push(pg as u32);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    i += 1;
                }
            }
            _ => return Err("unknown usage map type".into()),
        }
        Ok(out)
    }

    fn read_table_at(&self, name: &str, tdef_pg: u32) -> Result<Table, String> {
        let td = self.read_tdef(tdef_pg)?;
        let pages = self.usage_pages(td.usage_ptr)?;
        let mut rows = vec![];
        let mut warnings = vec![];
        for &pg in &pages {
            let p = match self.page(pg) {
                Some(p) => p,
                None => continue,
            };
            if p[0] != 1 || u32le(p, 4) != Some(tdef_pg) {
                warnings.push(format!("usage map page {pg} is not a data page of this table"));
                continue;
            }
            let n = u16le(p, 12).unwrap_or(0);
            for r in 0..n {
                let rb = match self.row_bytes(pg, r, false) {
                    Some(b) => b,
                    None => continue,
                };
                match self.parse_row(&td, rb) {
                    Ok(v) => rows.push(v),
                    Err(e) => warnings.push(format!("page {pg} row {r}: {e}")),
                }
            }
        }
        Ok(Table {
            name: name.to_string(),
            columns: td.cols.iter().map(|c| (c.name.clone(), c.ty)).collect(),
            rows,
            declared_rows: td.num_rows,
            pages,
            warnings,
        })
    }

    fn parse_row(&self, td: &TDef, r: &[u8]) -> Result<Vec<Value>, String> {
        let ncols = u16le(r, 0).ok_or("row too short")?;
        let nsz = (ncols + 7) / 8;
        if r.len() < 2 + nsz + 2 {
            return Err("row too short".into());
        }
        let mask = &r[r.len() - nsz..];
        let vc_pos = r.len() - nsz - 2;
        let nvar = u16le(r, vc_pos).ok_or("bad var count")?;
        if nvar * 2 + 2 > vc_pos {
            return Err("var offset table out of range".into());
        }
        let var_off = |k: usize| -> Option<usize> { u16le(r, vc_pos.checked_sub(2 * (k + 1))?) };
        let eod = var_off(nvar).ok_or("no EOD offset")?;
        let mut out = Vec::with_capacity(td.cols.len());
        for c in &td.cols {
            let present = c.col_num < ncols;
            let bit = present && mask[c.col_num / 8] & (1 << (c.col_num % 8)) != 0;
            if c.ty == ColType::Bool {
                out.push(if present { Value::Bool(bit) } else { Value::Null });
                continue;
            }
            if !bit {
                out.push(Value::Null);
                continue;
            }
            let raw: &[u8] = if c.fixed {
                let s = 2 + c.fixed_off;
                let len = match c.ty {
                    ColType::Byte => 1,
                    ColType::Int => 2,
                    ColType::Long | ColType::Float | ColType::Complex => 4,
                    ColType::Money | ColType::Double | ColType::DateTime | ColType::BigInt => 8,
                    ColType::Guid => 16,
                    ColType::Numeric => 17,
                    _ => c.size,
                };
                r.get(s..s + len).ok_or_else(|| format!("fixed column {} out of range", c.name))?
            } else {
                if c.var_num >= nvar {
                    out.push(Value::Null);
                    continue;
                }
                let s = var_off(c.var_num).ok_or("bad var offset")?;
                let e = if c.var_num + 1 == nvar { eod } else { var_off(c.var_num + 1).ok_or("bad var offset")? };
                if s > e || e > vc_pos - 2 * (nvar + 1) {
                    return Err(format!("var column {} offsets {s}..{e} invalid", c.name));
                }
                &r[s..e]
            };
            out.push(self.decode(c.ty, raw));
        }
        Ok(out)
    }

    fn decode(&self, ty: ColType, b: &[u8]) -> Value {
        let arr = |n: usize| -> Option<&[u8]> { b.get(..n) };
        match ty {
            ColType::Byte => b.first().map(|&x| Value::Int(x as i64)).unwrap_or(Value::Null),
            ColType::Int => arr(2).map(|s| Value::Int(i16::from_le_bytes([s[0], s[1]]) as i64)).unwrap_or(Value::Null),
            ColType::Long => arr(4).map(|s| Value::Int(i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as i64)).unwrap_or(Value::Null),
            ColType::Complex => arr(4).map(|s| Value::Int(u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as i64)).unwrap_or(Value::Null),
            ColType::Money => arr(8)
                .map(|s| Value::Float(i64::from_le_bytes(s.try_into().unwrap()) as f64 / 10000.0))
                .unwrap_or(Value::Null),
            ColType::BigInt => arr(8).map(|s| Value::Int(i64::from_le_bytes(s.try_into().unwrap()))).unwrap_or(Value::Null),
            ColType::Float => arr(4).map(|s| Value::Float(f32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64)).unwrap_or(Value::Null),
            ColType::Double | ColType::DateTime => arr(8)
                .map(|s| Value::Float(f64::from_le_bytes(s.try_into().unwrap())))
                .unwrap_or(Value::Null),
            ColType::Guid => match arr(16) {
                Some(g) => Value::Text(format!(
                    "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
                    u32::from_le_bytes([g[0], g[1], g[2], g[3]]),
                    u16::from_le_bytes([g[4], g[5]]),
                    u16::from_le_bytes([g[6], g[7]]),
                    g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
                )),
                None => Value::Null,
            },
            ColType::Text => Value::Text(decode_text(b)),
            ColType::Memo => match self.lval(b) {
                Some(d) => Value::Text(decode_text(&d)),
                None => Value::Null,
            },
            ColType::Ole => match self.lval(b) {
                Some(d) => Value::Bytes(d),
                None => Value::Null,
            },
            _ => Value::Bytes(b.to_vec()),
        }
    }

    /// Resolve a LVAL (memo/OLE) field header into its data.
    fn lval(&self, f: &[u8]) -> Option<Vec<u8>> {
        let hdr = u32le(f, 0)?;
        let len = (hdr & 0x3FFF_FFFF) as usize;
        let ptr = u32le(f, 4)?;
        match hdr >> 24 {
            x if x & 0x80 != 0 => {
                let d = f.get(12..)?;
                Some(d[..len.min(d.len())].to_vec())
            }
            x if x & 0x40 != 0 => {
                let r = self.row_bytes(ptr >> 8, (ptr & 0xFF) as usize, true)?;
                Some(r[..len.min(r.len())].to_vec())
            }
            _ => {
                let mut out = Vec::new();
                let mut p = ptr;
                let mut guard = 0;
                while p != 0 && guard < 100_000 {
                    let r = self.row_bytes(p >> 8, (p & 0xFF) as usize, true)?;
                    p = u32le(r, 0)?;
                    out.extend_from_slice(&r[4..]);
                    guard += 1;
                    if out.len() > 256 << 20 {
                        return None;
                    }
                }
                out.truncate(len.max(0));
                Some(out)
            }
        }
    }
}
