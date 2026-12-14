// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

use bv_core::{gencad, Board, Layer, NO_NET};

const HEAD: &str = "$HEADER\nGENCAD 1.4\nUNITS USER 1000\n$ENDHEADER\n\
$SHAPES\nSHAPE R2\nPIN 1 PAD 0.000 0.000 TOP 0.00 0\nPIN 2 PAD 100.000 0.000 TOP 0.00 0\n$ENDSHAPES\n";

fn parse(body: &str) -> Board {
    let s = format!("{HEAD}{body}");
    gencad::parse_bytes(s.as_bytes(), "t.cad").unwrap()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn plain_component() {
    let b = parse(
        "$COMPONENTS\nCOMPONENT R1\nPLACE 500.000 300.000\nLAYER TOP\nROTATION 0.00\nSHAPE R2 0 0\nDEVICE RES\n$ENDCOMPONENTS\n\
         $SIGNALS\nSIGNAL NET_A\nNODE R1 1\nSIGNAL GND\nNODE R1 2\n$ENDSIGNALS\n",
    );
    assert_eq!(b.components.len(), 1);
    let c = &b.components[0];
    assert_eq!((c.refdes.as_str(), c.device.as_str(), c.layer), ("R1", "RES", Layer::Top));
    let p = b.comp_pins(c);
    assert!(close(p[0].x, 500.0) && close(p[0].y, 300.0));
    assert!(close(p[1].x, 600.0) && close(p[1].y, 300.0));
    assert_eq!(b.nets, vec!["NET_A", "GND"]);
    assert_eq!((p[0].net, p[1].net), (0, 1));
    assert_eq!(c.bbox, [500.0, 300.0, 600.0, 300.0]);
}

#[test]
fn rotated_component_and_unconnected_pin() {
    let b = parse(
        "$COMPONENTS\nCOMPONENT R1\nPLACE 500 500\nLAYER TOP\nROTATION 90.00\nSHAPE R2 0 0\n$ENDCOMPONENTS\n\
         $SIGNALS\nSIGNAL N1\nNODE R1 1\n$ENDSIGNALS\n",
    );
    let p = b.comp_pins(&b.components[0]);
    // (100,0) rotated +90 degrees -> (0,100)
    assert!(close(p[1].x, 500.0) && close(p[1].y, 600.0));
    assert_eq!(p[0].net, 0);
    assert_eq!(p[1].net, NO_NET);
}

#[test]
fn mirrory_bottom_component_mirrors_before_rotation() {
    let b = parse(
        "$COMPONENTS\nCOMPONENT RT\nPLACE 500 500\nLAYER TOP\nROTATION 0.00\nSHAPE R2 0 0\n\
         COMPONENT RB\nPLACE 500 500\nLAYER BOTTOM\nROTATION 90.00\nSHAPE R2 MIRRORY FLIP\n$ENDCOMPONENTS\n",
    );
    let top = b.comp_pins(&b.components[0]);
    assert!(close(top[1].x, 600.0) && close(top[1].y, 500.0));
    let rb = &b.components[1];
    assert_eq!(rb.layer, Layer::Bottom);
    let p = b.comp_pins(rb);
    // x -> -x gives (-100,0); rotating by 90 degrees gives (0,-100).
    assert!(close(p[1].x, 500.0) && close(p[1].y, 400.0));
}

#[test]
fn flattened_component_is_normalised() {
    let s = "$SHAPES\nSHAPE F1\nPIN 1 PAD 1000 2000 TOP 0 0\nPIN 2 PAD 1100 2000 TOP 0 0\n$ENDSHAPES\n\
             $COMPONENTS\nCOMPONENT U1\nPLACE 0 0\nLAYER TOP\nROTATION 0\nSHAPE F1 0 0\n$ENDCOMPONENTS\n";
    let b = gencad::parse_bytes(s.as_bytes(), "t.cad").unwrap();
    let c = &b.components[0];
    assert!(close(c.x, 1050.0) && close(c.y, 2000.0));
    let p = b.comp_pins(c);
    assert!(close(p[0].x, 1000.0) && close(p[1].x, 1100.0) && close(p[0].y, 2000.0));
}
