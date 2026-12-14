// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

use bv_core::{brd, Layer, NO_NET};

const LEGACY: &str = "str_length: 0\r\nvar_data: 4 2 3 0\r\nFormat:\r\n0 0\r\n10 0\r\n10 10\r\n0 10\r\nParts:\r\nU1 5 2\r\nC1 10 3\r\nPins:\r\n1 1 1 1 GND\r\n3 1 2 1 VCC\r\n5 5 3 2 UNCONNECTED\r\nNails:\r\n";

fn scramble(plain: &[u8]) -> Vec<u8> {
    // inverse of ~(((c >> 6) & 3) | (c << 2)) over all byte values
    let enc = |c: u8| -> u8 {
        (0..=255u8)
            .find(|&x| !(((x >> 6) & 3) | (x << 2)) == c)
            .unwrap()
    };
    plain.iter().map(|&c| if c == 13 || c == 10 { c } else { enc(c) }).collect()
}


#[test]
fn legacy_plain() {
    let b = brd::parse_bytes(LEGACY.as_bytes(), "a.brd").unwrap();
    assert_eq!(b.components.len(), 2);
    let u1 = &b.components[0];
    assert_eq!((u1.refdes.as_str(), u1.layer, u1.pin_count), ("U1", Layer::Top, 2));
    assert_eq!((u1.x, u1.y), (2.0, 1.0)); // centroid of (1,1),(3,1)
    let ps = b.comp_pins(u1);
    assert_eq!((ps[0].x, ps[0].y, ps[1].x), (1.0, 1.0, 3.0));
    assert_eq!(b.nets, vec!["GND".to_string(), "VCC".to_string()]);
    let c1 = &b.components[1];
    assert_eq!(c1.layer, Layer::Bottom); // 10 & 0x18
    assert_eq!(b.comp_pins(c1)[0].net, NO_NET); // UNCONNECTED
}

#[test]
fn legacy_scrambled() {
    let data = scramble(LEGACY.as_bytes());
    assert_ne!(data, LEGACY.as_bytes());
    let b = brd::parse_bytes(&data, "a.brd").unwrap();
    let p = brd::parse_bytes(LEGACY.as_bytes(), "a.brd").unwrap();
    assert_eq!(b.components.len(), 2);
    assert_eq!(b.components[0].refdes, "U1");
    assert_eq!(b.nets, p.nets);
    assert_eq!(b.pins.len(), p.pins.len());
}

#[test]
fn brd2_mirrored_pins_repaired() {
    let text = "1\r\nBRDOUT: 4 100 1000\r\n0 0\r\n100 0\r\n100 1000\r\n0 1000\r\n\r\n\
NETS: 2\r\n1 GND\r\n2 VCC\r\n\r\n\
PARTS: 2\r\n\
U1 10 10 40 30 0 1\r\n\
CN1 10 100 40 130 2 1\r\n\
\r\nPINS: 4\r\n\
15 15 1 1\r\n25 25 2 1\r\n\
15 880 1 1\r\n25 890 2 1\r\n\
\r\nNAILS: 0\r\n";
    let b = brd::parse_bytes(text.as_bytes(), "m.brd").unwrap();
    assert_eq!(b.components.len(), 2);
    let cn = &b.components[1];
    assert_eq!(cn.refdes, "CN1");
    assert_eq!(cn.y, 115.0);
    let ps = b.comp_pins(cn);
    // y -> 1000 - y puts the pins at 120 and 110, inside the 100..130 box
    assert_eq!((ps[0].y, ps[1].y), (120.0, 110.0));
    let u1 = &b.components[0];
    let ys: Vec<f64> = b.comp_pins(u1).iter().map(|p| p.y).collect();
    assert_eq!(ys, vec![15.0, 25.0]);
    assert_eq!(b.nets, vec!["GND".to_string(), "VCC".to_string()]);
    assert_eq!(b.comp_pins(cn)[1].net, 1);
}

#[test]
fn brd2_start_of_pins_convention() {
    let text = "BRDOUT: 0 100 100\nNETS: 1\n1 N1\nPARTS: 2\n\
A 0 0 10 10 0 1\nB 20 20 30 30 1 2\nPINS: 2\n5 5 1 1\n25 25 1 2\n";
    let b = brd::parse_bytes(text.as_bytes(), "s.brd2").unwrap();
    assert_eq!(b.components[0].pin_count, 1);
    assert_eq!(b.components[1].pin_count, 1);
    assert_eq!(b.components[1].layer, Layer::Bottom);
    assert_eq!(b.comp_pins(&b.components[1])[0].x, 25.0);
}

#[test]
fn rejects_unknown() {
    assert!(brd::parse_bytes(b"hello world", "x.brd").is_err());
}
