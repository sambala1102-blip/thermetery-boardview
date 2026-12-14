// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

use bv_core::{bdv, Layer};

fn encode(text: &str) -> Vec<u8> {
    // Scrambling is its own inverse; lines are CRLF terminated.
    let mut out = Vec::new();
    for (n, line) in text.split('\n').enumerate() {
        let key = (0xA0usize + n + 129 * ((n + 1) / 127)) & 0xFF;
        if n > 0 {
            out.extend_from_slice(b"\r\n");
        }
        for c in line.bytes() {
            out.push((key as u8).wrapping_sub(c));
        }
    }
    out
}

const SAMPLE: &str = "<<format.asc>>\nINCH units\n0.0 0.0 0.0\n1.0 0.0 0.0\n1.0 1.0 0.0\n\n<<parts.asc>>\nINCH units\nR1 0.5 0.5 0.0 G1 (T) 'RES', 'R0603'\nU1 0.2 0.2 90.0 G1 (B) 'IC', 'QFN'\n<<pins.asc>>\nINCH units\nPart R1 (T)\n1 1 0.49 0.5 1 VCC 7\n2 2 0.51 0.5 1 GND 8\nPart U1 (B)\n1 1 0.2 0.2 1 (NC) 9\n<<nails.asc>>\nINCH units\n$5 0.9 0.9 1 A1 (B) #3 VCC V VIA .\n$6 0.8 0.8 1 A1 (T) #4 GND V PIN R1.1\n";

#[test]
fn round_trip_small() {
    let data = encode(SAMPLE);
    assert!(bdv::looks_like_bdv(&data[..data.len().min(200)]));
    let b = bdv::parse_bytes(&data, "t.bdv").unwrap();
    assert_eq!(b.components.len(), 3); // R1, U1, nail $5 (the PIN nail is skipped)
    let r1 = &b.components[0];
    assert_eq!(r1.refdes, "R1");
    assert_eq!(r1.layer, Layer::Top);
    assert!((r1.x - 500.0).abs() < 1e-9);
    assert_eq!(b.comp_pins(r1).len(), 2);
    assert_eq!(b.components[1].layer, Layer::Bottom);
    assert_eq!(b.components[2].refdes, "$5");
    assert_eq!(b.outline.len(), 2);
    // (NC) pin has no net; VCC and GND are interned in first-seen order.
    assert_eq!(b.nets, vec!["VCC".to_string(), "GND".to_string()]);
}

#[test]
fn key_wraps_every_127_lines() {
    let mut text = String::from("<<pins.asc>>\nINCH units\n");
    for i in 0..300 {
        text.push_str(&format!("Part C{i} (T)\n1 1 {}.0 1.0 1 N{i} 1\n", i));
    }
    let data = encode(text.trim_end());
    let plain = bdv::decode(&data);
    assert!(plain.starts_with("<<pins.asc>>\nINCH units\nPart C0"));
    assert!(plain.contains("Part C299 (T)"));
    let b = bdv::parse_bytes(&data, "t.bdv").unwrap();
    assert_eq!(b.components.len(), 300);
}

#[test]
fn rejects_other_files() {
    assert!(bdv::parse_bytes(b"hello world", "x.bdv").is_err());
}
