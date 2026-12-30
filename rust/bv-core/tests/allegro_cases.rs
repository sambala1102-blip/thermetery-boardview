// SPDX-License-Identifier: LGPL-3.0-or-later
//! Allegro 16.6 / 17.2 reader against a tiny hand-built board (no real data).

use bv_core::{allegro, Layer};

fn put(f: &mut [u8], at: usize, v: u32) {
    f[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// Append a block of `words` 32-bit words with the given type and layer byte.
fn block(f: &mut Vec<u8>, ty: u8, layer: u8, words: usize, set: &[(usize, u32)]) {
    let at = f.len();
    f.resize(at + 4 + 4 * words, 0);
    f[at] = ty;
    f[at + 2] = layer;
    for &(i, v) in set {
        put(f, at + 4 + 4 * i, v);
    }
}

/// One bottom-side part "R1" with pins "2" (net GND) and "1" (unconnected).
fn board() -> Vec<u8> {
    let mut f = vec![0u8; 0x1200];
    put(&mut f, 0, 0x0013_1500);
    f[0x180] = 1; // mils
    put(&mut f, 0x26C, 100);
    let strings = [(1u32, "R1"), (2, "1"), (3, "2"), (4, "GND")];
    put(&mut f, 0x194, strings.len() as u32);
    for (id, s) in strings {
        let at = f.len();
        f.resize(at + ((4 + s.len() + 1 + 3) & !3), 0);
        put(&mut f, at, id);
        f[at + 4..at + 4 + s.len()].copy_from_slice(s.as_bytes());
    }
    block(&mut f, 0x2D, 1, 15, &[(0, 10), (2, 20), (9, 30)]);
    block(&mut f, 0x07, 0, 9, &[(0, 20), (4, 1)]);
    // pads: word 2 net link, 4 next pad, 7 pin number, 14.. bounding box
    block(&mut f, 0x32, 0, 18, &[(0, 30), (2, 40), (4, 31), (7, 51), (14, 20000), (15, 1000), (16, 22000), (17, 3000)]);
    block(&mut f, 0x32, 0, 18, &[(0, 31), (7, 50), (14, 10000), (15, 1000), (16, 12000), (17, 3000)]);
    block(&mut f, 0x04, 0, 4, &[(0, 40), (2, 60)]);
    block(&mut f, 0x1B, 0, 13, &[(0, 60), (2, 4)]);
    block(&mut f, 0x0D, 0, 9, &[(0, 50), (1, 2)]);
    block(&mut f, 0x0D, 0, 9, &[(0, 51), (1, 3)]);
    f.extend_from_slice(&[0; 16]);
    f
}

#[test]
fn reads_parts_pins_and_nets() {
    let data = board();
    assert!(allegro::is_allegro(&data));
    let mut b = allegro::parse_bytes(&data, "t.brd").unwrap();
    b.finalize();
    assert_eq!(b.components.len(), 1);
    let c = &b.components[0];
    assert_eq!((c.refdes.as_str(), c.layer), ("R1", Layer::Bottom));
    let pins = b.comp_pins(c);
    assert_eq!((&*pins[0].name, pins[0].x, pins[0].y), ("1", 110.0, 20.0));
    assert_eq!((&*pins[1].name, pins[1].x, pins[1].y), ("2", 210.0, 20.0));
    assert_eq!(b.nets, ["GND"]);
    assert_eq!(pins[0].net, bv_core::NO_NET);
    assert_eq!(pins[1].net, 0);
}

#[test]
fn damaged_files_give_errors_not_crashes() {
    let good = board();
    for n in 0..good.len() {
        let _ = allegro::parse_bytes(&good[..n], "t.brd");
    }
    for i in 0..good.len() {
        let mut bad = good.clone();
        bad[i] = 0xFF;
        let _ = allegro::parse_bytes(&bad, "t.brd");
    }
}

#[test]
fn other_versions_are_refused_and_text_boards_are_not_claimed() {
    let mut data = board();
    put(&mut data, 0, 0x0013_0000);
    assert!(allegro::is_allegro(&data));
    assert!(allegro::parse_bytes(&data, "t.brd").unwrap_err().contains("16.6"));
    assert!(!allegro::is_allegro(b"BRDOUT: 4 100 100"));
    assert!(!allegro::is_allegro(b"var_data: 1 2 3\n"));
}

/// The same part laid out the 17.2 way: extra words shift every field.
fn board_172() -> Vec<u8> {
    let mut f = board();
    let start = f.iter().enumerate().skip(0x1200).find(|(i, &c)| c == 0x2D && f[i + 1] == 0 && f[i + 2] == 1).unwrap().0;
    f.truncate(start);
    put(&mut f, 0, 0x0014_0400);
    block(&mut f, 0x2D, 1, 17, &[(0, 10), (9, 20), (11, 30)]);
    block(&mut f, 0x07, 0, 11, &[(0, 20), (6, 1)]);
    block(&mut f, 0x32, 0, 20, &[(0, 30), (2, 40), (5, 31), (8, 51), (16, 20000), (17, 1000), (18, 22000), (19, 3000)]);
    block(&mut f, 0x32, 0, 20, &[(0, 31), (8, 50), (16, 10000), (17, 1000), (18, 12000), (19, 3000)]);
    block(&mut f, 0x04, 0, 4, &[(0, 40), (2, 60)]);
    block(&mut f, 0x1B, 0, 14, &[(0, 60), (2, 4)]);
    block(&mut f, 0x0D, 0, 10, &[(0, 50), (1, 2)]);
    block(&mut f, 0x0D, 0, 10, &[(0, 51), (1, 3)]);
    f.extend_from_slice(&[0; 16]);
    f
}

#[test]
fn reads_the_17_2_layout() {
    let mut b = allegro::parse_bytes(&board_172(), "t.brd").unwrap();
    b.finalize();
    let c = &b.components[0];
    assert_eq!((c.refdes.as_str(), c.layer), ("R1", Layer::Bottom));
    let pins = b.comp_pins(c);
    assert_eq!((&*pins[0].name, pins[0].x, pins[1].x), ("1", 110.0, 210.0));
    assert_eq!(b.nets, ["GND"]);
}
