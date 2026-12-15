// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Component body outline: port of `src/units.py` (padded_outline_bbox and
//! friends) plus `CanvasCommon._component_polygon_world`.

use crate::model::Board;

const MILS_PER_MM: f64 = 39.37;
const CENTIMILS_PER_MM: f64 = 3937.0;
const CENTIMIL_SPAN_THRESHOLD: f64 = 50_000.0;

const OUTLINE_PAD_FLOOR: f64 = 5.0;
const MIN_EXTENT_PITCH_FRACTION: f64 = 0.6;
const FALLBACK_EXTENT_MM: f64 = 0.5;
const MIN_EXTENT_MM: f64 = 0.3;
const MAX_GROWN_EXTENT_MM: f64 = 5.0;
const PITCH_DUPLICATE_FRACTION: f64 = 0.01;
const PITCH_EXACT_MAX_PINS: usize = 64;
const PITCH_SAMPLE_ANCHORS: usize = 32;

pub fn units_per_mm_for_span(span: f64) -> f64 {
    if span > CENTIMIL_SPAN_THRESHOLD {
        CENTIMILS_PER_MM
    } else {
        MILS_PER_MM
    }
}

/// Median nearest-neighbour distance between distinct pads.
pub fn pin_pitch(pts: &[(f64, f64)]) -> Option<f64> {
    let n = pts.len();
    if n < 2 {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(x, y) in pts {
        x0 = x0.min(x);
        x1 = x1.max(x);
        y0 = y0.min(y);
        y1 = y1.max(y);
    }
    let extent = (x1 - x0).max(y1 - y0);
    let eps2 = (extent * PITCH_DUPLICATE_FRACTION).powi(2);
    let anchors: Vec<(f64, f64)> = if n > PITCH_EXACT_MAX_PINS {
        let step = (n / PITCH_SAMPLE_ANCHORS).max(1);
        pts.iter().step_by(step).take(PITCH_SAMPLE_ANCHORS).copied().collect()
    } else {
        pts.to_vec()
    };
    let mut nearest: Vec<f64> = Vec::new();
    for (ax, ay) in anchors {
        let mut best: Option<f64> = None;
        for &(bx, by) in pts {
            let d2 = (bx - ax).powi(2) + (by - ay).powi(2);
            if d2 <= eps2 {
                continue;
            }
            if best.map_or(true, |b| d2 < b) {
                best = Some(d2);
            }
        }
        if let Some(b) = best {
            nearest.push(b);
        }
    }
    if nearest.is_empty() {
        return None;
    }
    nearest.sort_by(|a, b| a.partial_cmp(b).unwrap());
    Some(nearest[nearest.len() / 2].sqrt())
}

pub fn outline_target_extent(pts: &[(f64, f64)], upm: f64) -> f64 {
    let mut floor = 2.0 * OUTLINE_PAD_FLOOR;
    match pin_pitch(pts) {
        None => {
            if upm > 0.0 {
                floor.max(FALLBACK_EXTENT_MM * upm)
            } else {
                floor
            }
        }
        Some(pitch) => {
            let mut target = MIN_EXTENT_PITCH_FRACTION * pitch;
            if upm > 0.0 {
                target = target.min(MAX_GROWN_EXTENT_MM * upm);
                floor = floor.max(MIN_EXTENT_MM * upm);
            }
            floor.max(target)
        }
    }
}

pub fn padded_outline_bbox(bbox: [f64; 4], pts: &[(f64, f64)], upm: f64) -> [f64; 4] {
    let target = outline_target_extent(pts, upm);
    let pad_x = OUTLINE_PAD_FLOOR.max((target - (bbox[2] - bbox[0])) / 2.0);
    let pad_y = OUTLINE_PAD_FLOOR.max((target - (bbox[3] - bbox[1])) / 2.0);
    [bbox[0] - pad_x, bbox[1] - pad_y, bbox[2] + pad_x, bbox[3] + pad_y]
}

impl Board {
    /// Derive per-board data that needs the whole model: unit scale and
    /// every component's body polygon. Call once after parsing.
    pub fn finalize(&mut self) {
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for c in &self.components {
            x0 = x0.min(c.x);
            x1 = x1.max(c.x);
            y0 = y0.min(c.y);
            y1 = y1.max(c.y);
        }
        let span = if self.components.is_empty() { 0.0 } else { (x1 - x0).max(y1 - y0) };
        self.units_per_mm = if self.components.is_empty() {
            MILS_PER_MM
        } else {
            units_per_mm_for_span(span)
        };
        let upm = self.units_per_mm;
        let mut polys = Vec::with_capacity(self.components.len());
        for c in &self.components {
            let pins = &self.pins[c.pin_start as usize..(c.pin_start + c.pin_count) as usize];
            if pins.is_empty() {
                polys.push(None);
                continue;
            }
            let th = c.rot.to_radians();
            let (ct, st) = (th.cos(), th.sin());
            // Pin offsets in the shape's own frame: R(-rot) * (abs - origin).
            let local: Vec<(f64, f64)> = pins
                .iter()
                .map(|p| {
                    let dx = p.x - c.x;
                    let dy = p.y - c.y;
                    (dx * ct + dy * st, -dx * st + dy * ct)
                })
                .collect();
            let raw = match c.local_bbox {
                Some(b) => b,
                None => {
                    let (mut a, mut b, mut cc, mut d) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
                    for &(x, y) in &local {
                        a = a.min(x);
                        cc = cc.max(x);
                        b = b.min(y);
                        d = d.max(y);
                    }
                    [a, b, cc, d]
                }
            };
            if (raw[2] - raw[0]) < 0.5 && (raw[3] - raw[1]) < 0.5 {
                polys.push(None);
                continue;
            }
            let p = padded_outline_bbox(raw, &local, upm);
            let corners = [(p[0], p[1]), (p[2], p[1]), (p[2], p[3]), (p[0], p[3])];
            let mut poly = [[0.0; 2]; 4];
            for (i, (rx, ry)) in corners.iter().enumerate() {
                poly[i] = [c.x + rx * ct - ry * st, c.y + rx * st + ry * ct];
            }
            polys.push(Some(poly));
        }
        for (c, p) in self.components.iter_mut().zip(polys) {
            c.poly = p;
        }
    }
}
