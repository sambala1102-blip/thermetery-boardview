// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! `.bdv`: the eM-Test Expert .asc set (format/nails/pins/parts) written
//! one member after another, scrambled per line. Line `n` (every CR LF
//! terminated line, blank ones included) stores `(K - c) & 0xFF` with
//! `K = (0xA0 + n + 129 * ((n + 1) / 127)) & 0xFF`. The operation is its
//! own inverse, so encode and decode are the same function.

use std::collections::HashMap;

/// Undo (or apply) the line-keyed scrambling; returns the plain text
/// with `\n` line ends. Bytes map 1:1 to chars (latin-1).
pub fn decode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len());
    let mut n: usize = 0;
    let mut start = 0usize;
    let len = data.len();
    let mut i = 0usize;
    loop {
        // find next CRLF
        let mut end = None;
        while i + 1 < len {
            if data[i] == b'\r' && data[i + 1] == b'\n' {
                end = Some(i);
                break;
            }
            i += 1;
        }
        let (line, last) = match end {
            Some(e) => (&data[start..e], false),
            None => (&data[start..], true),
        };
        let key = (0xA0usize + n + 129 * ((n + 1) / 127)) & 0xFF;
        for &c in line {
            out.push(((key as u8).wrapping_sub(c)) as char);
        }
        if last {
            break;
        }
        out.push('\n');
        n += 1;
        i = end.unwrap() + 2;
        start = i;
    }
    out
}

fn is_member_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | ' ')
}

/// Match `^<<([A-Za-z0-9_.\- ]+)>>\s*$`; returns the member name.
fn member_marker(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("<<")?;
    let close = rest.find(">>")?;
    let name = &rest[..close];
    if name.is_empty() || !name.chars().all(is_member_name_char) {
        return None;
    }
    if !rest[close + 2..].chars().all(char::is_whitespace) {
        return None;
    }
    Some(name)
}

/// True when the first line decodes to a `<<member.asc>>` marker.
pub fn looks_like_bdv(head: &[u8]) -> bool {
    let first_end = head
        .windows(2)
        .position(|w| w == b"\r\n")
        .unwrap_or(head.len());
    let plain: String = head[..first_end]
        .iter()
        .map(|&c| (0xA0u8.wrapping_sub(c)) as char)
        .collect();
    member_marker(&plain).is_some()
}

/// {"format": text, "nails": text, "pins": text, ...}
pub fn split_members(text: &str) -> HashMap<String, String> {
    let mut members: HashMap<String, Vec<&str>> = HashMap::new();
    let mut current: Option<String> = None;
    for line in text.split('\n') {
        if let Some(name) = member_marker(line) {
            let mut name = name.trim().to_lowercase();
            if name.ends_with(".asc") {
                name.truncate(name.len() - 4);
            }
            members.entry(name.clone()).or_default();
            current = Some(name);
            continue;
        }
        if let Some(c) = &current {
            members.get_mut(c).unwrap().push(line);
        }
    }
    members
        .into_iter()
        .map(|(k, v)| (k, v.join("\n")))
        .collect()
}

pub fn parse_bytes(data: &[u8], name: &str) -> Result<crate::Board, String> {
    let head = &data[..data.len().min(200)];
    if !looks_like_bdv(head) {
        return Err(format!("{name}: not a recognised .bdv file"));
    }
    let texts = split_members(&decode(data));
    if !texts.contains_key("pins") {
        return Err(format!("{name}: .bdv has no pins.asc data"));
    }
    crate::asc::build_model(&texts)
}
