// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! `fz-debug <file.fz> [keyfile]`: walk the FZ decode pipeline stage by
//! stage and say exactly which stage failed. Never prints key material.

use bv_core::fz;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}

fn fail(stage: &str, msg: &str) -> ! {
    println!("FAILED at stage [{stage}]: {msg}");
    std::process::exit(1);
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: fz-debug <file.fz> [keyfile]");
        std::process::exit(2);
    };
    let keyfile = args.next();
    let name = std::path::Path::new(&path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    // 1. read
    let data = match std::fs::read(&path) {
        Ok(d) => d,
        Err(e) => fail("read", &e.to_string()),
    };
    println!("input size        : {} bytes", data.len());
    if data.len() < 12 {
        fail("size check", "file too short for FZ format (< 12 bytes)");
    }
    // 2. header / trailer / layout
    println!("header (4 bytes)  : {} (LE u32 = {})", hex(&data[..4]), u32::from_le_bytes([data[0], data[1], data[2], data[3]]));
    let ds = fz::desc_size(&data).unwrap_or(0);
    println!("descSize (trailer): {ds}");
    let (content_r, desc_r) = fz::split_layout(&data);
    println!("content region    : {}..{}", content_r.start, content_r.end);
    match &desc_r {
        Some(r) => println!("description region: {}..{} (trailer plausible)", r.start, r.end),
        None => println!("description region: none (descSize {ds} not plausible for this file)"),
    }
    // 3. encryption detection
    let plain = fz::is_plain_zlib(&data);
    println!("encrypted         : {}", if plain { "no (zlib magic 78 9C/DA at +4, ASRock-style)" } else { "yes (no zlib magic at +4, ASUS-style RC6)" });

    let mut buf = data.clone();
    let mut key_used: Option<Vec<u32>> = None;
    if !plain {
        // 4. key
        let key = match &keyfile {
            Some(k) => match std::fs::read(k) {
                Ok(b) => fz::parse_key_text(&String::from_utf8_lossy(&b)),
                Err(e) => fail("key file read", &e.to_string()),
            },
            None => fz::load_key(),
        };
        let Some(key) = key else {
            fail("key lookup", "no 44-word key (keyfile arg, FZ_KEY, private/fz_key.txt) -- would raise the 'needs an FZKey' error");
        };
        println!("key               : 44 words loaded");
        key_used = Some(key.clone());
        let ok = fz::validate_key(&key);
        println!("parity check      : {}", if ok { "PASS" } else { "FAIL" });
        if !ok {
            fail("key parity", "44 words do not match the expected parity array");
        }
        if let Err(e) = fz::rc6_decode(&mut buf, &key) {
            fail("rc6 decode", &e);
        }
        println!("first 16 bytes after decryption: {}", hex(&buf[..16.min(buf.len())]));
        let (cmf, flg) = (buf[4] as u32, buf[5] as u32);
        if cmf & 0x0f != 8 || (cmf * 256 + flg) % 31 != 0 {
            println!("note              : bytes +4..+6 are not a valid zlib header -- wrong key or corrupt file (inflate stage will fail)");
        }
    } else {
        println!("parity check      : n/a (not encrypted)");
        println!("first 16 bytes    : {}", hex(&buf[..16.min(buf.len())]));
    }
    if !plain {
        let ds2 = fz::desc_size(&buf).unwrap_or(0);
        println!("descSize after decryption: {ds2}");
        match fz::split_layout(&buf) {
            (c, Some(d)) => println!("layout after decryption: content {}..{}, description {}..{}", c.start, c.end, d.start, d.end),
            (c, None) => println!("layout after decryption: content {}..{}, description none (trailer implausible)", c.start, c.end),
        }
    }
    println!("zlib header (+4)  : {}", hex(&buf[4..6]));

    // 5. content inflate
    let inf = match fz::zlib_inflate(&buf[4..]) {
        Ok(i) => i,
        Err(e) => fail("content inflate", &e),
    };
    println!(
        "content inflate   : OK {} bytes, consumed {} input bytes, stream {}",
        inf.data.len(),
        inf.consumed,
        if inf.complete { "complete (adler ok)" } else { "TRUNCATED (partial output)" }
    );
    // 6. description inflate
    let tail: &[u8] = if inf.complete { &buf[4 + inf.consumed..] } else { &[] };
    match fz::inflate_description(&buf, tail) {
        (Some(d), log) => println!("description inflate: OK {} bytes [{}]", d.len(), log),
        (None, log) => println!("description inflate: none/failed (non-fatal) [{log}]"),
    }
    // 7. parse
    match fz::parse_full(&data, &name, key_used.as_deref()) {
        Err(e) => fail("extracta parse", &e),
        Ok(p) => {
            let b = &p.board;
            println!("parse             : OK");
            println!("components        : {}", b.components.len());
            println!("pins              : {}", b.pins.len());
            println!("nets              : {}", b.nets.len());
            let bom = p.props.iter().filter(|v| v.iter().any(|(k, _)| k != "outline")).count();
            let outl = p.props.iter().filter(|v| v.iter().any(|(k, _)| k == "outline")).count();
            println!("components with BOM props: {bom}, with outline: {outl}");
            println!("S-row counts per schema (first column):");
            for (n, c) in &p.sections {
                println!("  {n:<20} {c}");
            }
        }
    }
}
