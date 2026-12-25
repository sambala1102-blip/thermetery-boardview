// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Component body outline: port of `src/units.py` (padded_outline_bbox and
//! friends) plus `CanvasCommon._component_polygon_world`.

use crate::model::{Layer, TestPoint};
use crate::model::Board;
use std::collections::HashSet;
use std::sync::Arc;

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
    nearest.sort_by(f64::total_cmp);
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

/// Smallest distance between two distinct pads (grid-bucketed), as in
/// `units.pin_min_distance`.
pub fn pin_min_distance(pts: &[(f64, f64)], pitch: f64) -> Option<f64> {
    if pitch <= 0.0 || pts.len() < 2 {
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
    let eps2 = (extent * 0.001).powi(2);
    let cell = pitch * 1.0001;
    let mut grid: std::collections::HashMap<(i64, i64), Vec<usize>> = std::collections::HashMap::new();
    for (i, &(x, y)) in pts.iter().enumerate() {
        grid.entry(((x / cell).floor() as i64, (y / cell).floor() as i64)).or_default().push(i);
    }
    let mut best: Option<f64> = None;
    for (i, &(x, y)) in pts.iter().enumerate() {
        let cx = (x / cell).floor() as i64;
        let cy = (y / cell).floor() as i64;
        for gx in cx - 1..=cx + 1 {
            for gy in cy - 1..=cy + 1 {
                if let Some(v) = grid.get(&(gx, gy)) {
                    for &j in v {
                        if j <= i {
                            continue;
                        }
                        let d2 = (pts[j].0 - x).powi(2) + (pts[j].1 - y).powi(2);
                        if d2 <= eps2 {
                            continue;
                        }
                        if best.map_or(true, |b| d2 < b) {
                            best = Some(d2);
                        }
                    }
                }
            }
        }
    }
    best.map(f64::sqrt)
}

/// Convex hull (Andrew monotone chain) of `pts`, counter-clockwise.
fn convex_hull(pts: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut p: Vec<(f64, f64)> = pts.to_vec();
    p.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    p.dedup();
    if p.len() < 3 {
        return p;
    }
    let cross = |o: (f64, f64), a: (f64, f64), b: (f64, f64)| (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0);
    let mut h: Vec<(f64, f64)> = Vec::new();
    for &q in &p {
        while h.len() >= 2 && cross(h[h.len() - 2], h[h.len() - 1], q) <= 0.0 {
            h.pop();
        }
        h.push(q);
    }
    let lower = h.len() + 1;
    for &q in p.iter().rev().skip(1) {
        while h.len() >= lower && cross(h[h.len() - 2], h[h.len() - 1], q) <= 0.0 {
            h.pop();
        }
        h.push(q);
    }
    h.pop();
    h
}

/// Most common direction (folded into (-45, 45] degrees) from a pin to its
/// nearest neighbour, if at least half of the pins agree within 2 degrees.
fn dominant_neighbour_angle(pts: &[(f64, f64)]) -> Option<f64> {
    let n = pts.len();
    if !(3..=400).contains(&n) {
        return None;
    }
    let q = std::f64::consts::FRAC_PI_2;
    let mut angs: Vec<f64> = Vec::with_capacity(n);
    for i in 0..n {
        let mut best = (f64::MAX, 0.0f64);
        for j in 0..n {
            if i == j {
                continue;
            }
            let (dx, dy) = (pts[j].0 - pts[i].0, pts[j].1 - pts[i].1);
            let d2 = dx * dx + dy * dy;
            if d2 > 1e-12 && d2 < best.0 {
                best = (d2, dy.atan2(dx));
            }
        }
        if best.0 < f64::MAX {
            angs.push((best.1 + q / 2.0).rem_euclid(q) - q / 2.0);
        }
    }
    if angs.len() * 2 < n {
        return None;
    }
    let tol = 2.0f64.to_radians();
    let mut best: Option<(usize, f64)> = None;
    for &a in &angs {
        // compare circularly (period 90 degrees)
        let cnt = angs
            .iter()
            .filter(|&&b| {
                let d = (a - b).rem_euclid(q);
                d.min(q - d) <= tol
            })
            .count();
        if best.map_or(true, |(c, _)| cnt > c) {
            best = Some((cnt, a));
        }
    }
    let (cnt, a) = best?;
    if cnt * 2 >= n { Some(a) } else { None }
}

/// Area of the box around the points in a frame turned by `th` radians.
fn pin_box_area(pts: &[(f64, f64)], th: f64) -> f64 {
    let (c, s) = (th.cos(), th.sin());
    let (mut a, mut b, mut cc, mut d) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(x, y) in pts {
        let (u, v) = (x * c + y * s, -x * s + y * c);
        (a, b, cc, d) = (a.min(u), b.min(v), cc.max(u), d.max(v));
    }
    (cc - a) * (d - b)
}

/// Tilt of a component whose file gives no rotation (.brd and the like): the
/// angle (radians, within +-45 deg) of the smallest rectangle around the pins,
/// or None when the part sits square to the axes (or the gain is marginal).
fn oblique_angle(pts: &[(f64, f64)]) -> Option<f64> {
    if pts.len() < 2 {
        return None;
    }
    // Dominant direction between neighbouring pins (rows of pins show the
    // part's orientation even when a stray pin spoils the bounding box).
    if let Some(dir) = dominant_neighbour_angle(pts) {
        // Staggered or zig-zag pins also run diagonally while the part sits
        // square: only tilt when that does not need a clearly bigger box.
        let tilted = dir.abs() >= 2.0f64.to_radians() && pin_box_area(pts, dir) <= 0.9 * pin_box_area(pts, 0.0);
        return tilted.then_some(dir);
    }
    let area_at = |th: f64| pin_box_area(pts, th);
    let axis = area_at(0.0);
    let hull = convex_hull(pts);
    let n = hull.len();
    let mut best: Option<(f64, f64)> = None; // (area, angle)
    for i in 0..n {
        let (a, b) = (hull[i], hull[(i + 1) % n]);
        let mut th = (b.1 - a.1).atan2(b.0 - a.0);
        // fold into (-45, 45] degrees
        let q = std::f64::consts::FRAC_PI_2;
        th = (th + q / 2.0).rem_euclid(q) - q / 2.0;
        let ar = area_at(th);
        if best.map_or(true, |(ba, _)| ar < ba) {
            best = Some((ar, th));
        }
    }
    let (ar, th) = best?;
    if th.abs() < 2.0f64.to_radians() {
        return None;
    }
    // collinear pins have zero area at any angle: take the pair's direction
    if axis <= 1e-9 {
        return if ar <= 1e-9 { Some(th) } else { None };
    }
    if ar <= 0.8 * axis { Some(th) } else { None }
}

/// Grid-style package (BGA): enough pins and a good share of them inside the
/// outer ring, so the frame can hug the outermost pads.
fn is_bga(local: &[(f64, f64)], pitch: f64) -> bool {
    let n = local.len();
    if n < 16 || pitch <= 0.0 {
        return false;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(x, y) in local {
        x0 = x0.min(x);
        x1 = x1.max(x);
        y0 = y0.min(y);
        y1 = y1.max(y);
    }
    let m = pitch * 0.5;
    let inner = local.iter().filter(|&&(x, y)| x > x0 + m && x < x1 - m && y > y0 + m && y < y1 - m).count();
    inner * 4 >= n
}

/// Pad ring radius as a fraction of the pad pitch (the viewer draws rings
/// with the same fraction); a BGA frame is the pin box grown by one radius.
pub const BGA_FRAME_FRAC: f64 = 0.30;

impl Board {
    /// Derive per-board data that needs the whole model: unit scale and
    /// every component's body polygon. Call once after parsing.
    /// Pin names ("1", "2", "A1"...), footprints and descriptions repeat
    /// thousands of times: keep one copy of each and share it.
    fn share_strings(&mut self) {
        let mut pool: HashSet<Arc<str>> = HashSet::new();
        let mut share = |s: &mut Arc<str>| match pool.get(s) {
            Some(first) => *s = first.clone(),
            None => {
                pool.insert(s.clone());
            }
        };
        for p in &mut self.pins {
            share(&mut p.name);
        }
        for c in &mut self.components {
            share(&mut c.device);
            share(&mut c.shape);
        }
    }

    /// Keep the probe points that lie outside every component frame on their
    /// side, one per position.
    fn place_test_points(&mut self) {
        // (layer, frame box, frame corners)
        let frames: Vec<(Layer, [f64; 4], [[f64; 2]; 4])> = self
            .components
            .iter()
            .filter_map(|c| {
                let q = c.poly?;
                let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
                for [x, y] in q {
                    b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
                }
                Some((c.layer, b, q))
            })
            .collect();
        let inside = |x: f64, y: f64, q: &[[f64; 2]; 4]| {
            let side = |i: usize| {
                let (a, b) = (q[i], q[(i + 1) % 4]);
                (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0])
            };
            (0..4).all(|i| side(i) >= 0.0) || (0..4).all(|i| side(i) <= 0.0)
        };
        let mut seen = std::collections::HashSet::new();
        self.test_points.clear();
        for (x, y, layer, net) in std::mem::take(&mut self.raw_tests) {
            if !x.is_finite() || !y.is_finite() || !seen.insert((layer == Layer::Top, x.to_bits(), y.to_bits())) {
                continue;
            }
            let covered = frames.iter().any(|(l, b, q)| {
                *l == layer && x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3] && inside(x, y, q)
            });
            if !covered {
                let net = self.net_index.get(&net).copied().unwrap_or(crate::model::NO_NET);
                self.test_points.push(TestPoint { x, y, layer, net });
            }
        }
    }

    /// A damaged file can hold "nan", "inf" or absurdly large coordinates,
    /// which would upset the geometry later on: read them as 0.
    fn drop_wild_numbers(&mut self) {
        fn fix(v: &mut f64) {
            if !(v.abs() <= 1e12) {
                *v = 0.0;
            }
        }
        for c in &mut self.components {
            fix(&mut c.x);
            fix(&mut c.y);
            fix(&mut c.rot);
            if let Some(b) = &mut c.local_bbox {
                b.iter_mut().for_each(fix);
            }
        }
        for p in &mut self.pins {
            fix(&mut p.x);
            fix(&mut p.y);
        }
        for s in &mut self.outline {
            s.iter_mut().for_each(fix);
        }
        for t in &mut self.raw_tests {
            fix(&mut t.0);
            fix(&mut t.1);
        }
    }

    pub fn finalize(&mut self) {
        self.drop_wild_numbers();
        self.share_strings();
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
        let mut pitches = Vec::with_capacity(self.components.len());
        for c in &self.components {
            let pins = &self.pins[c.pin_start as usize..(c.pin_start + c.pin_count) as usize];
            if pins.is_empty() {
                polys.push(None);
                pitches.push(0.0);
                continue;
            }
            let mut th = c.rot.to_radians();
            let to_local = |th: f64| -> Vec<(f64, f64)> {
                let (ct, st) = (th.cos(), th.sin());
                // Pin offsets in the shape's own frame: R(-rot) * (abs - origin).
                pins.iter()
                    .map(|p| {
                        let dx = p.x - c.x;
                        let dy = p.y - c.y;
                        (dx * ct + dy * st, -dx * st + dy * ct)
                    })
                    .collect()
            };
            let mut local = to_local(th);
            // No rotation in the file (and no drawn body): find the tilt from the pins.
            // (.brd / .bv give only an axis-aligned rectangle around the part.)
            let mut tilted = false;
            let no_rot_source = c.local_bbox.is_none() || c.shape.starts_with("_brd_") || c.shape.starts_with("_bv_");
            if no_rot_source && c.rot == 0.0 {
                let world: Vec<(f64, f64)> = pins.iter().map(|p| (p.x - c.x, p.y - c.y)).collect();
                if let Some(a) = oblique_angle(&world) {
                    th = a;
                    local = to_local(th);
                    tilted = true;
                }
            }
            let (ct, st) = (th.cos(), th.sin());
            let raw = match c.local_bbox.filter(|_| !tilted) {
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
            // Pad pitch (Python `_pad_pitch`): pin pitch, limited by 1.4x the
            // closest pair and by 0.97x the padded body's short side.
            let mut pp = pin_pitch(&local).unwrap_or(0.0);
            if pp > 0.0 {
                let pitch = pp;
                if let Some(closest) = pin_min_distance(&local, pitch) {
                    if closest > 0.0 {
                        pp = pp.min(1.4 * closest);
                    }
                }
                let b = padded_outline_bbox(raw, &local, upm);
                let short = (b[2] - b[0]).min(b[3] - b[1]);
                if short > 0.0 {
                    pp = pp.min(0.97 * short);
                }
            }
            pitches.push(pp);
            if (raw[2] - raw[0]) < 0.5 && (raw[3] - raw[1]) < 0.5 {
                polys.push(None);
                continue;
            }
            let p = if is_bga(&local, pp) {
                let (mut a, mut b, mut cc, mut d) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
                for &(x, y) in &local {
                    a = a.min(x);
                    cc = cc.max(x);
                    b = b.min(y);
                    d = d.max(y);
                }
                let r = pp * BGA_FRAME_FRAC;
                [a - r, b - r, cc + r, d + r]
            } else {
                padded_outline_bbox(raw, &local, upm)
            };
            let corners = [(p[0], p[1]), (p[2], p[1]), (p[2], p[3]), (p[0], p[3])];
            let mut poly = [[0.0; 2]; 4];
            for (i, (rx, ry)) in corners.iter().enumerate() {
                poly[i] = [c.x + rx * ct - ry * st, c.y + rx * st + ry * ct];
            }
            polys.push(Some(poly));
        }
        for ((c, p), pp) in self.components.iter_mut().zip(polys).zip(pitches) {
            c.poly = p;
            c.pad_pitch = pp;
        }
        self.bounds = if self.components.is_empty() {
            [0.0, 0.0, 1.0, 1.0]
        } else {
            [x0, y0, x1, y1]
        };
        self.comp_index.clear();
        for (i, c) in self.components.iter().enumerate() {
            self.comp_index.insert(c.refdes.clone(), i as u32);
        }
        self.net_index.clear();
        for (i, n) in self.nets.iter().enumerate() {
            self.net_index.insert(n.clone(), i as u32);
        }
        self.net_pins = vec![Vec::new(); self.nets.len()];
        for (i, p) in self.pins.iter().enumerate() {
            if p.net != crate::model::NO_NET {
                self.net_pins[p.net as usize].push(i as u32);
            }
        }
        self.place_test_points();
        for ci in 0..self.components.len() {
            let c = &self.components[ci];
            let m = self.pins[c.pin_start as usize..(c.pin_start + c.pin_count) as usize]
                .iter()
                .map(|p| p.name.chars().count() as u32)
                .max()
                .unwrap_or(1);
            self.components[ci].max_pin_name_len = m;
        }
    }
}
