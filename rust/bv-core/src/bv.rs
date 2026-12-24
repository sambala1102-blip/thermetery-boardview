// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! `.bv` boardviews stored as Microsoft Access (Jet 4) databases with the
//! tables `Pin` (Part, TB, Pin, Name, X, Y, Layer, Net), `Nail` and `Layout`
//! (outline points). Coordinates are inches; the model uses mils.

use crate::asc::is_connected;
use crate::mdb::{Mdb, Value};
use crate::model::{Board, Component, Layer, Pin, NO_NET};
use std::collections::HashMap;

pub fn is_mdb(data: &[u8]) -> bool {
    data.len() > 20 && &data[4..19] == b"Standard Jet DB"
}

fn text(v: &Value) -> String {
    match v {
        Value::Text(s) => s.clone(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => format!("{f}"),
        _ => String::new(),
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) => Some(*f),
        _ => None,
    }
}

pub fn parse_bytes(data: &[u8], name: &str) -> Result<Board, String> {
    let mdb = Mdb::open(data.to_vec()).map_err(|e| format!("{name}: {e}"))?;
    let pin_t = mdb.table("Pin").map_err(|e| format!("{name}: {e}"))?;
    let col = |t: &crate::mdb::Table, n: &str| -> Result<usize, String> {
        t.columns
            .iter()
            .position(|c| c.0.eq_ignore_ascii_case(n))
            .ok_or_else(|| format!("{name}: table column '{n}' missing"))
    };
    let (c_part, c_tb, c_name, c_x, c_y, c_net) = (
        col(&pin_t, "Part")?,
        col(&pin_t, "TB")?,
        col(&pin_t, "Name")?,
        col(&pin_t, "X")?,
        col(&pin_t, "Y")?,
        col(&pin_t, "Net")?,
    );
    const MILS: f64 = 1000.0;
    let mut order: Vec<String> = Vec::new();
    let mut by_part: HashMap<String, (Layer, Vec<(String, f64, f64, String)>)> = HashMap::new();
    for row in &pin_t.rows {
        let part = text(&row[c_part]);
        if part.is_empty() {
            continue;
        }
        let (Some(x), Some(y)) = (num(&row[c_x]), num(&row[c_y])) else { continue };
        let layer = if text(&row[c_tb]).contains('B') { Layer::Bottom } else { Layer::Top };
        // round the float32 noise away (9.262999534606934 -> 9.263)
        let (x, y) = ((x * MILS * 1e3).round() / 1e3, (y * MILS * 1e3).round() / 1e3);
        let e = by_part.entry(part.clone()).or_insert_with(|| {
            order.push(part.clone());
            (layer, Vec::new())
        });
        e.1.push((text(&row[c_name]), x, y, text(&row[c_net])));
    }

    let mut board = Board::default();
    let mut net_ids: HashMap<String, u32> = HashMap::new();
    for refdes in &order {
        let (layer, pins) = &by_part[refdes];
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for p in pins {
            x0 = x0.min(p.1);
            x1 = x1.max(p.1);
            y0 = y0.min(p.2);
            y1 = y1.max(p.2);
        }
        let comp_idx = board.components.len() as u32;
        let pin_start = board.pins.len() as u32;
        for (pname, x, y, net) in pins {
            let nid = if is_connected(net) {
                *net_ids.entry(net.clone()).or_insert_with(|| {
                    board.nets.push(net.clone());
                    (board.nets.len() - 1) as u32
                })
            } else {
                NO_NET
            };
            board.pins.push(Pin { name: pname.clone().into(), x: *x, y: *y, net: nid, comp: comp_idx });
        }
        board.components.push(Component {
            refdes: refdes.clone(),
            device: String::new().into(),
            shape: format!("_bv_{refdes}").into(),
            x: (x0 + x1) / 2.0,
            y: (y0 + y1) / 2.0,
            layer: *layer,
            pin_start,
            pin_count: pins.len() as u32,
            bbox: [x0, y0, x1, y1],
            rot: 0.0,
            local_bbox: None,
            poly: None,
            pad_pitch: 0.0,
            max_pin_name_len: 0,
        });
    }
    if board.components.is_empty() {
        return Err(format!("{name}: no parts found in Pin table"));
    }

    // ICT nails.
    if let Ok(t) = mdb.table("Nail") {
        if let (Ok(cx), Ok(cy), Ok(ctb), Ok(cn)) = (col(&t, "X"), col(&t, "Y"), col(&t, "TB"), col(&t, "NetName")) {
            for row in &t.rows {
                let (Some(x), Some(y)) = (num(&row[cx]), num(&row[cy])) else { continue };
                let layer = if text(&row[ctb]).contains('B') { Layer::Bottom } else { Layer::Top };
                let (x, y) = ((x * MILS * 1e3).round() / 1e3, (y * MILS * 1e3).round() / 1e3);
                board.raw_tests.push((x, y, layer, text(&row[cn])));
            }
        }
    }

    // Outline: consecutive Layout points of the same group.
    if let Ok(lt) = mdb.table("Layout") {
        let (cx, cy, cg) = (col(&lt, "X"), col(&lt, "Y"), col(&lt, "Group"));
        if let (Ok(cx), Ok(cy)) = (cx, cy) {
            let mut prev: Option<(f64, f64, i64)> = None;
            for row in &lt.rows {
                let (Some(x), Some(y)) = (num(&row[cx]), num(&row[cy])) else { continue };
                let g = cg.as_ref().ok().and_then(|&i| num(&row[i])).unwrap_or(0.0) as i64;
                let (x, y) = (x * MILS, y * MILS);
                if let Some((px, py, pg)) = prev {
                    if pg == g && (px != x || py != y) {
                        board.outline.push([px, py, x, y]);
                    }
                }
                prev = Some((x, y, g));
            }
        }
    }
    Ok(board)
}
