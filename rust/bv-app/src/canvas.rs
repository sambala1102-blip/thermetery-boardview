// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! The board canvas: view state (zoom, pan, rotation, mirror, layer),
//! selection, hit-testing, measurement and drawing. A port of the shared
//! behaviour in `src/board_canvas.py` (CanvasCommon + BoardCanvasGL), with
//! the same constants and rules.

use crate::gfx;
use crate::text::{Fonts, Style};
use bv_core::{Board, Layer, NO_NET};
use tiny_skia::{Path, PathBuilder, Pixmap};

// ---- palette (board_canvas.py THEME_*) ---------------------------------
pub const BG: u32 = 0x000000;
pub const OUTLINE: u32 = 0xFFFFFF;
pub const SELECTED: u32 = 0xFF4040;
pub const SELECTED_PIN: u32 = 0xFF3B3B;
pub const LABEL: u32 = 0x8C8C8C;
pub const PIN_NAME: u32 = 0xFFFFFF;
pub const PAD_RING: u32 = 0xD0D0D0;
pub const NET_PIN: u32 = 0xFFF000;
pub const NET_COMP: u32 = 0xFFE800;
pub const STATUS_TEXT: u32 = 0xCCCCCC;
const MEAS_COLOR: u32 = 0xFFD24D;

// ---- constants ---------------------------------------------------------
pub const MIN_ZOOM: f64 = 0.4;
pub const MAX_ZOOM: f64 = 60.0;
pub const WHEEL_FACTOR: f64 = 1.32;
const DRAG_THRESHOLD_PX: f64 = 3.0;
const CLICK_RADIUS_PX: f64 = 18.0;
const PIN_CLICK_RADIUS_PX: f64 = 10.0;
const NEAR_MISS_PX: f64 = 6.0;
const PAD_PITCH_FRAC_ALL: f64 = 0.30;
const PAD_RING_MIN_R: f64 = 3.0;
const PAD_NAME_MIN_R: f64 = 7.0;
const DOT_RADIUS: f64 = 1.4;
const LABEL_MIN_PX: f64 = 7.0;
const LABEL_MAX_PX: f64 = 220.0;
const LABEL_H_FRAC: f64 = 0.7;
const LABEL_CHAR_W: f64 = 0.62;
const LABEL_BIG_PX: f64 = 36.0;
const PAD: f64 = 12.0;

pub const DRAG_THRESHOLD: f64 = DRAG_THRESHOLD_PX;

/// What a click did, so the window can update panels and search boxes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClickResult {
    None,
    Measure,
    Component(usize),
    Pin(usize),
    Blank,
}

#[derive(Clone, Copy, Default)]
struct Proj {
    x0: f64,
    x1: f64,
    cx_w: f64,
    cy_w: f64,
    mirror: bool,
    quad: i32,
    rx0: f64,
    ry1: f64,
    base_scale: f64,
    base_ox: f64,
    base_oy: f64,
    cx_s: f64,
    cy_s: f64,
}

pub struct BoardView {
    pub board: Board,
    pub zoom: f64,
    pub pan_x: f64,
    pub pan_y: f64,
    pub rot: i32,
    pub mirror_x: bool,
    pub layer: Layer,
    pub sel_comp: Option<usize>,
    pub sel_pin: Option<usize>,
    pub sel_net: Option<usize>,
    pub measure_mode: bool,
    pub measure_pts: Vec<(f64, f64)>,
    pub measure_hover: Option<(f64, f64)>,
    pub hover_enabled: bool,
    pub show_all_pins: bool,
    /// First-prototype look: frame = pin bbox + pad radius, rings from 1.5 px.
    pub proto_style: bool,
    proto_r: Vec<f64>,
    pub w: f64,
    pub h: f64,
    proj: Proj,
    /// Net-component cache: (net, layer) -> component indices.
    net_comp_cache: Option<(usize, Layer, Vec<usize>)>,
}

fn fit_label_font(len: usize, box_w: f64, box_h: f64, min_px: f64, max_px: f64) -> Option<f64> {
    if len == 0 || box_w <= 0.0 || box_h <= 0.0 {
        return None;
    }
    let by_h = box_h * LABEL_H_FRAC;
    let by_w = (box_w * 0.92) / (len as f64 * LABEL_CHAR_W);
    let size = by_h.min(by_w).min(max_px).trunc();
    if size >= min_px {
        Some(size)
    } else {
        None
    }
}

/// (size_px, rotated) or None.
fn fit_label_oriented(len: usize, w: f64, h: f64) -> Option<(f64, bool)> {
    let flat = fit_label_font(len, w, h, LABEL_MIN_PX, LABEL_MAX_PX);
    let rot = fit_label_font(len, h, w, LABEL_MIN_PX, LABEL_MAX_PX);
    match (flat, rot) {
        (None, None) => None,
        (f, Some(r)) if f.map_or(true, |f| r > f) => Some((r, true)),
        (Some(f), _) => Some((f, false)),
        _ => None,
    }
}

fn pad_radius_px(pitch: f64, ppu: f64, floor: f64, frac: f64) -> f64 {
    if pitch <= 0.0 || ppu <= 0.0 {
        return floor;
    }
    floor.max(pitch * ppu * frac)
}

impl BoardView {
    pub fn new(board: Board) -> Self {
        let mut v = BoardView {
            board,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            rot: 0,
            mirror_x: false,
            layer: Layer::Top,
            sel_comp: None,
            sel_pin: None,
            sel_net: None,
            measure_mode: false,
            measure_pts: Vec::new(),
            measure_hover: None,
            hover_enabled: true,
            show_all_pins: false,
            proto_style: true,
            proto_r: Vec::new(),
            w: 100.0,
            h: 100.0,
            proj: Proj::default(),
            net_comp_cache: None,
        };
        v.refresh();
        v
    }

    // ------------------------------------------------------------ geometry

    pub fn is_mirrored(&self) -> bool {
        (self.layer == Layer::Bottom) ^ self.mirror_x
    }

    fn render_bounds(&self) -> [f64; 4] {
        let b = self.board.bounds;
        if self.rot % 2 == 0 {
            return b;
        }
        let cx = (b[0] + b[2]) / 2.0;
        let cy = (b[1] + b[3]) / 2.0;
        let bw = b[3] - b[1];
        let bh = b[2] - b[0];
        [cx - bw / 2.0, cy - bh / 2.0, cx + bw / 2.0, cy + bh / 2.0]
    }

    pub fn refresh(&mut self) {
        let b = self.board.bounds;
        let rb = self.render_bounds();
        let bw = (rb[2] - rb[0]).max(1.0);
        let bh = (rb[3] - rb[1]).max(1.0);
        let (w, h) = (self.w, self.h);
        let base_scale = ((w - 2.0 * PAD) / bw).min((h - 2.0 * PAD) / bh);
        let base_ox = PAD + (w - 2.0 * PAD - bw * base_scale) / 2.0;
        let base_oy = PAD + (h - 2.0 * PAD - bh * base_scale) / 2.0;
        self.proj = Proj {
            x0: b[0],
            x1: b[2],
            cx_w: (b[0] + b[2]) / 2.0,
            cy_w: (b[1] + b[3]) / 2.0,
            mirror: self.is_mirrored(),
            quad: self.rot.rem_euclid(4),
            rx0: rb[0],
            ry1: rb[3],
            base_scale,
            base_ox,
            base_oy,
            cx_s: w / 2.0,
            cy_s: h / 2.0,
        };
    }

    pub fn set_size(&mut self, w: f64, h: f64) {
        self.w = w.max(1.0);
        self.h = h.max(1.0);
        self.refresh();
    }

    /// Screen pixels per world unit.
    pub fn ppu(&self) -> f64 {
        self.proj.base_scale * self.zoom
    }

    fn apply_view(&self, x: f64, y: f64) -> (f64, f64) {
        let p = &self.proj;
        let x = if p.mirror { p.x0 + p.x1 - x } else { x };
        match p.quad {
            0 => (x, y),
            1 => (p.cx_w + (y - p.cy_w), p.cy_w - (x - p.cx_w)),
            2 => (2.0 * p.cx_w - x, 2.0 * p.cy_w - y),
            _ => (p.cx_w - (y - p.cy_w), p.cy_w + (x - p.cx_w)),
        }
    }

    fn invert_view(&self, rx: f64, ry: f64) -> (f64, f64) {
        let p = &self.proj;
        let (x, y) = match p.quad {
            0 => (rx, ry),
            1 => (p.cx_w - (ry - p.cy_w), p.cy_w + (rx - p.cx_w)),
            2 => (2.0 * p.cx_w - rx, 2.0 * p.cy_w - ry),
            _ => (p.cx_w + (ry - p.cy_w), p.cy_w - (rx - p.cx_w)),
        };
        let x = if p.mirror { p.x0 + p.x1 - x } else { x };
        (x, y)
    }

    /// World -> canvas pixel.
    #[inline]
    pub fn project(&self, x: f64, y: f64) -> (f64, f64) {
        let p = &self.proj;
        let (rx, ry) = self.apply_view(x, y);
        let bsx = p.base_ox + (rx - p.rx0) * p.base_scale;
        let bsy = p.base_oy + (p.ry1 - ry) * p.base_scale;
        (
            p.cx_s + (bsx - p.cx_s) * self.zoom + self.pan_x,
            p.cy_s + (bsy - p.cy_s) * self.zoom + self.pan_y,
        )
    }

    /// Canvas pixel -> world.
    pub fn unproject(&self, sx: f64, sy: f64) -> (f64, f64) {
        let p = &self.proj;
        let bsx = (sx - p.cx_s - self.pan_x) / self.zoom + p.cx_s;
        let bsy = (sy - p.cy_s - self.pan_y) / self.zoom + p.cy_s;
        let rx = (bsx - p.base_ox) / p.base_scale + p.rx0;
        let ry = p.ry1 - (bsy - p.base_oy) / p.base_scale;
        self.invert_view(rx, ry)
    }

    pub fn center_on(&mut self, wx: f64, wy: f64) {
        if self.w < 30.0 || self.h < 30.0 {
            return;
        }
        let p = self.proj;
        let (rx, ry) = self.apply_view(wx, wy);
        let bsx = p.base_ox + (rx - p.rx0) * p.base_scale;
        let bsy = p.base_oy + (p.ry1 - ry) * p.base_scale;
        self.pan_x = -(bsx - p.cx_s) * self.zoom;
        self.pan_y = -(bsy - p.cy_s) * self.zoom;
    }

    /// Change orientation keeping the view centre on the same board point.
    fn reorient(&mut self, f: impl FnOnce(&mut Self)) {
        let centre = if self.w >= 30.0 && self.h >= 30.0 {
            Some(self.unproject(self.w / 2.0, self.h / 2.0))
        } else {
            None
        };
        f(self);
        self.refresh();
        if let Some((x, y)) = centre {
            self.center_on(x, y);
        }
    }

    pub fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    pub fn rotate(&mut self, steps: i32) {
        self.reorient(|s| s.rot = (s.rot + steps).rem_euclid(4));
    }

    pub fn toggle_mirror(&mut self) {
        self.reorient(|s| s.mirror_x = !s.mirror_x);
    }

    pub fn set_layer(&mut self, layer: Layer) {
        if layer == self.layer {
            return;
        }
        self.reorient(|s| s.layer = layer);
        self.net_comp_cache = None;
    }

    pub fn zoom_at(&mut self, cx: f64, cy: f64, factor: f64) {
        let new = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let k = new / self.zoom;
        if k == 1.0 {
            return;
        }
        self.pan_x = (cx - self.w / 2.0) * (1.0 - k) + self.pan_x * k;
        self.pan_y = (cy - self.h / 2.0) * (1.0 - k) + self.pan_y * k;
        self.zoom = new;
    }

    // ------------------------------------------------------------ selection

    pub fn select_comp(&mut self, ci: Option<usize>, center: bool) {
        if ci != self.sel_comp {
            self.sel_pin = None;
        }
        if let Some(i) = ci {
            let l = self.board.components[i].layer;
            if l != self.layer {
                self.set_layer(l);
            }
        }
        self.sel_comp = ci;
        if center {
            if let Some(i) = ci {
                let c = &self.board.components[i];
                let (x, y) = (c.x, c.y);
                self.center_on(x, y);
            }
        }
    }

    pub fn select_pin(&mut self, pin: Option<usize>, center: bool) {
        if self.sel_comp.is_none() {
            return;
        }
        self.sel_pin = pin;
        if let (true, Some(pi)) = (center, pin) {
            let (px, py) = (self.board.pins[pi].x, self.board.pins[pi].y);
            let ci = self.board.pins[pi].comp as usize;
            let l = self.board.components[ci].layer;
            if l != self.layer {
                self.set_layer(l);
            }
            if self.zoom < 8.0 {
                self.zoom = 12.0;
            }
            self.center_on(px, py);
        }
    }

    pub fn set_net(&mut self, net: Option<usize>) {
        self.sel_net = net;
        self.net_comp_cache = None;
    }

    pub fn blank_click(&mut self) {
        self.sel_comp = None;
        self.sel_pin = None;
        self.sel_net = None;
        self.net_comp_cache = None;
    }


    // ------------------------------------------------------------ pads overlay

    const ALL_PINS_MIN_PITCH_PX: f64 = 3.0;
    const ALL_PINS_MAX_VISIBLE: f64 = 4000.0;

    /// Components whose pads the "Pads" overlay shows/accepts clicks on:
    /// on this layer, in view, pitch resolvable, within the pin budget
    /// (fewest-pin parts first, like `_overlay_budget`).
    fn overlay_comps(&self) -> Vec<usize> {
        let (w, h) = (self.w, self.h);
        let ppu = self.ppu();
        let mut cand: Vec<(usize, f64, f64)> = Vec::new(); // (ci, n, frac*n)
        for (i, c) in self.board.components.iter().enumerate() {
            if c.layer != self.layer || c.pin_count == 0 {
                continue;
            }
            if self.proto_style && self.proto_r.len() == self.board.components.len() {
                if self.proto_r[i] * ppu < 1.5 {
                    continue;
                }
            } else if c.pad_pitch > 0.0 && c.pad_pitch * ppu < Self::ALL_PINS_MIN_PITCH_PX {
                continue;
            }
            let p0 = self.project(c.bbox[0], c.bbox[1]);
            let p1 = self.project(c.bbox[2], c.bbox[3]);
            let (x0, x1) = (p0.0.min(p1.0), p0.0.max(p1.0));
            let (y0, y1) = (p0.1.min(p1.1), p0.1.max(p1.1));
            if x1 < -8.0 || x0 > w + 8.0 || y1 < -8.0 || y0 > h + 8.0 {
                continue;
            }
            let mut frac = 1.0;
            if x1 - x0 > 0.0 {
                frac *= ((x1.min(w) - x0.max(0.0)) / (x1 - x0)).clamp(0.0, 1.0);
            }
            if y1 - y0 > 0.0 {
                frac *= ((y1.min(h) - y0.max(0.0)) / (y1 - y0)).clamp(0.0, 1.0);
            }
            let n = c.pin_count as f64;
            cand.push((i, n, n * frac));
        }
        let total: f64 = cand.iter().map(|c| c.2).sum();
        if total > Self::ALL_PINS_MAX_VISIBLE {
            cand.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            let mut acc = 0.0;
            let mut keep = Vec::new();
            for c in cand {
                if acc + c.2 > Self::ALL_PINS_MAX_VISIBLE {
                    break;
                }
                acc += c.2;
                keep.push(c);
            }
            return keep.into_iter().map(|c| c.0).collect();
        }
        cand.into_iter().map(|c| c.0).collect()
    }

    /// Pin under (cx, cy) among all overlay components: (component, pin).
    fn find_overlay_pin(&self, cx: f64, cy: f64) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        let mut best_d = f64::MAX;
        for ci in self.overlay_comps() {
            if let Some(pi) = self.find_pin_at(ci, cx, cy) {
                let p = &self.board.pins[pi];
                let (sx, sy) = self.project(p.x, p.y);
                let d = ((sx - cx).powi(2) + (sy - cy).powi(2)).sqrt();
                if d < best_d {
                    best_d = d;
                    best = Some((ci, pi));
                }
            }
        }
        best
    }

    // ------------------------------------------------------------ polygons

    /// Pad radius in board units (first prototype's rule: 0.4 x the
    /// smallest pin distance, clamped 3..40 mils, 12 for 1-pin parts).
    fn compute_proto_r(board: &bv_core::Board) -> Vec<f64> {
        board
            .components
            .iter()
            .map(|c| {
                let pins = board.comp_pins(c);
                if pins.len() < 2 {
                    return 12.0;
                }
                let n = pins.len().min(100);
                let mut best = f64::MAX;
                for i in 0..n {
                    for j in (i + 1)..n {
                        let d = ((pins[i].x - pins[j].x).powi(2) + (pins[i].y - pins[j].y).powi(2)).sqrt();
                        if d > 0.0 && d < best {
                            best = d;
                        }
                    }
                }
                if best == f64::MAX { 12.0 } else { (best * 0.4).clamp(3.0, 40.0) }
            })
            .collect()
    }

    fn poly_screen(&self, ci: usize) -> Option<[(f64, f64); 4]> {
        if self.proto_style && self.proto_r.len() == self.board.components.len() {
            let c = &self.board.components[ci];
            let r = self.proto_r[ci];
            let b = [c.bbox[0] - r, c.bbox[1] - r, c.bbox[2] + r, c.bbox[3] + r];
            return Some([
                self.project(b[0], b[1]),
                self.project(b[2], b[1]),
                self.project(b[2], b[3]),
                self.project(b[0], b[3]),
            ]);
        }
        let p = self.board.components[ci].poly?;
        Some([
            self.project(p[0][0], p[0][1]),
            self.project(p[1][0], p[1][1]),
            self.project(p[2][0], p[2][1]),
            self.project(p[3][0], p[3][1]),
        ])
    }

    fn bbox_pts(p: &[(f64, f64); 4]) -> (f64, f64, f64, f64) {
        let mut b = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &(x, y) in p {
            b.0 = b.0.min(x);
            b.1 = b.1.min(y);
            b.2 = b.2.max(x);
            b.3 = b.3.max(y);
        }
        b
    }

    fn pad_floor(&self) -> f64 {
        (1.2 * self.zoom.powf(0.35)).max(0.8)
    }

    // ------------------------------------------------------------ hit tests

    fn pin_reach_px(&self, ci: usize) -> f64 {
        let c = &self.board.components[ci];
        let pad = pad_radius_px(c.pad_pitch, self.ppu(), self.pad_floor(), PAD_PITCH_FRAC_ALL);
        PIN_CLICK_RADIUS_PX.max(pad)
    }

    /// Index (into `board.pins`) of the pin of component `ci` under (cx, cy).
    pub fn find_pin_at(&self, ci: usize, cx: f64, cy: f64) -> Option<usize> {
        let c = &self.board.components[ci];
        let reach = self.pin_reach_px(ci);
        let mut best: Option<usize> = None;
        let mut best_d = reach;
        for pi in c.pin_start..c.pin_start + c.pin_count {
            let p = &self.board.pins[pi as usize];
            let (sx, sy) = self.project(p.x, p.y);
            if (sx - cx).abs() > reach || (sy - cy).abs() > reach {
                continue;
            }
            let d = ((sx - cx).powi(2) + (sy - cy).powi(2)).sqrt();
            if d < best_d {
                best_d = d;
                best = Some(pi as usize);
            }
        }
        best
    }

    fn point_in_poly(px: f64, py: f64, poly: &[(f64, f64); 4]) -> bool {
        let mut inside = false;
        let mut j = 3usize;
        for i in 0..4 {
            let (xi, yi) = poly[i];
            let (xj, yj) = poly[j];
            if ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi + 1e-9) + xi) {
                inside = !inside;
            }
            j = i;
        }
        inside
    }

    fn poly_area(poly: &[(f64, f64); 4]) -> f64 {
        let mut t = 0.0;
        for i in 0..4 {
            let (x1, y1) = poly[i];
            let (x2, y2) = poly[(i + 1) % 4];
            t += x1 * y2 - x2 * y1;
        }
        t.abs() / 2.0
    }

    fn dist_to_poly_edges(px: f64, py: f64, poly: &[(f64, f64); 4]) -> f64 {
        let mut best = f64::MAX;
        for i in 0..4 {
            let (x1, y1) = poly[i];
            let (x2, y2) = poly[(i + 1) % 4];
            let (vx, vy) = (x2 - x1, y2 - y1);
            let seg2 = vx * vx + vy * vy;
            let t = if seg2 <= 1e-12 {
                0.0
            } else {
                (((px - x1) * vx + (py - y1) * vy) / seg2).clamp(0.0, 1.0)
            };
            let (ex, ey) = (x1 + t * vx - px, y1 + t * vy - py);
            best = best.min((ex * ex + ey * ey).sqrt());
        }
        best
    }

    pub fn find_component_at(&self, cx: f64, cy: f64) -> Option<usize> {
        let tol = NEAR_MISS_PX;
        let mut best: Option<usize> = None;
        let mut best_score = f64::MAX;
        let mut near: Option<usize> = None;
        let mut near_dist = tol;
        let mut near_score = f64::MAX;
        for (i, c) in self.board.components.iter().enumerate() {
            if c.layer != self.layer {
                continue;
            }
            let Some(poly) = self.poly_screen(i) else { continue };
            let (x0, y0, x1, y1) = Self::bbox_pts(&poly);
            if cx < x0 - tol || cx > x1 + tol || cy < y0 - tol || cy > y1 + tol {
                continue;
            }
            let area = Self::poly_area(&poly);
            let n_pins = c.pin_count as f64;
            let factor = if n_pins >= 8.0 { 1.0 } else { 8.0 / n_pins.max(1.0) };
            let score = area * factor;
            if Self::point_in_poly(cx, cy, &poly) {
                if score < best_score {
                    best_score = score;
                    best = Some(i);
                }
            } else if best.is_none() {
                let d = Self::dist_to_poly_edges(cx, cy, &poly);
                if d <= tol && (d < near_dist || (d == near_dist && score < near_score)) {
                    near_dist = d;
                    near_score = score;
                    near = Some(i);
                }
            }
        }
        if best.is_some() {
            return best;
        }
        if near.is_some() {
            return near;
        }
        let mut best_dist = CLICK_RADIUS_PX;
        let mut out = None;
        for (i, c) in self.board.components.iter().enumerate() {
            if c.layer != self.layer {
                continue;
            }
            let (sx, sy) = self.project(c.x, c.y);
            let d = ((sx - cx).powi(2) + (sy - cy).powi(2)).sqrt();
            if d < best_dist {
                best_dist = d;
                out = Some(i);
            }
        }
        out
    }

    /// Plain click (no drag) at canvas pixel (cx, cy).
    pub fn click(&mut self, cx: f64, cy: f64) -> ClickResult {
        if self.measure_mode {
            let p = self.unproject(cx, cy);
            if self.measure_pts.len() >= 2 {
                self.measure_pts = vec![p];
                self.measure_hover = None;
            } else {
                self.measure_pts.push(p);
                if self.measure_pts.len() == 2 {
                    self.measure_hover = None;
                }
            }
            return ClickResult::Measure;
        }
        if let Some(ci) = self.sel_comp {
            if self.board.components[ci].layer == self.layer {
                if let Some(pi) = self.find_pin_at(ci, cx, cy) {
                    if self.sel_pin != Some(pi) {
                        self.sel_pin = Some(pi);
                        return ClickResult::Pin(pi);
                    }
                    return ClickResult::None;
                }
            }
        }
        if self.show_all_pins {
            if let Some((ci, pi)) = self.find_overlay_pin(cx, cy) {
                if self.sel_pin == Some(pi) && self.sel_comp == Some(ci) {
                    return ClickResult::None;
                }
                self.sel_comp = Some(ci);
                self.sel_pin = Some(pi);
                return ClickResult::Pin(pi);
            }
        }
        match self.find_component_at(cx, cy) {
            None => {
                self.blank_click();
                ClickResult::Blank
            }
            Some(ci) => {
                if self.sel_comp != Some(ci) {
                    self.sel_comp = Some(ci);
                    self.sel_pin = None;
                    ClickResult::Component(ci)
                } else {
                    ClickResult::None
                }
            }
        }
    }

    /// Pin under the pointer for the tooltip: only the selected part's pins.
    pub fn hover_hit(&self, cx: f64, cy: f64) -> Option<(usize, usize)> {
        if self.show_all_pins {
            if let Some(h) = self.find_overlay_pin(cx, cy) {
                return Some(h);
            }
        }
        let ci = self.sel_comp?;
        if self.board.components[ci].layer != self.layer {
            return None;
        }
        let pi = self.find_pin_at(ci, cx, cy)?;
        Some((ci, pi))
    }

    pub fn set_measure_mode(&mut self, on: bool) {
        if self.measure_mode == on {
            return;
        }
        self.measure_mode = on;
        self.measure_pts.clear();
        self.measure_hover = None;
    }

    pub fn clear_measurement(&mut self) {
        self.measure_pts.clear();
        self.measure_hover = None;
    }

    pub fn measure_distance(&self) -> Option<f64> {
        if self.measure_pts.len() < 2 {
            return None;
        }
        let (a, b) = (self.measure_pts[0], self.measure_pts[1]);
        Some(((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt())
    }

    pub fn measure_preview(&self) -> Option<f64> {
        if self.measure_pts.len() != 1 {
            return None;
        }
        let a = self.measure_pts[0];
        let b = self.measure_hover?;
        Some(((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt())
    }

    pub fn format_distance(&self, d: f64) -> String {
        let mm = d / self.board.units_per_mm;
        let mil = mm * 39.3701;
        if mm >= 1.0 {
            format!("{:.3} mm  ({:.1} mil)", mm, mil)
        } else {
            format!("{:.1} um  ({:.2} mil)", mm * 1000.0, mil)
        }
    }

    pub fn measure_status_text(&self) -> String {
        let readout = if let Some(d) = self.measure_distance() {
            format!("measured: {}", self.format_distance(d))
        } else if let Some(d) = self.measure_preview() {
            format!("preview: {} (click for 2nd pt)", self.format_distance(d))
        } else {
            "click first point".to_string()
        };
        format!("Measure  \u{2022}  {readout}  \u{2022}  Esc clears  \u{2022}  D exits")
    }

    // ------------------------------------------------------------ net sets

    fn net_components(&mut self) -> &Vec<usize> {
        let need = match &self.net_comp_cache {
            Some((n, l, _)) => Some(*n) != self.sel_net || *l != self.layer,
            None => true,
        };
        if need {
            let mut out = Vec::new();
            if let Some(n) = self.sel_net {
                let mut seen = std::collections::HashSet::new();
                for &pi in &self.board.net_pins[n] {
                    let ci = self.board.pins[pi as usize].comp as usize;
                    if seen.insert(ci) && self.board.components[ci].layer == self.layer {
                        out.push(ci);
                    }
                }
            }
            self.net_comp_cache = Some((self.sel_net.unwrap_or(usize::MAX), self.layer, out));
        }
        &self.net_comp_cache.as_ref().unwrap().2
    }

    // ------------------------------------------------------------ drawing

    fn poly_path(polys: &[[(f64, f64); 4]]) -> Option<Path> {
        let mut pb = PathBuilder::new();
        for p in polys {
            pb.move_to(p[0].0 as f32, p[0].1 as f32);
            for q in &p[1..] {
                pb.line_to(q.0 as f32, q.1 as f32);
            }
            pb.close();
        }
        pb.finish()
    }

    /// Draw the whole canvas into `pm` (canvas-local coordinates).
    pub fn draw(&mut self, pm: &mut Pixmap, fonts: &mut Fonts) {
        if self.proto_r.len() != self.board.components.len() {
            self.proto_r = Self::compute_proto_r(&self.board);
        }
        let (w, h) = (pm.width() as f64, pm.height() as f64);
        pm.fill(tiny_skia::Color::BLACK);
        let layer = self.layer;
        let zoom = self.zoom;
        let dot_r = (DOT_RADIUS * zoom.powf(0.4)).max(1.0) as f32;

        // Pass 1: bulk outlines, dots, auto-labels.
        let mut bulk = PathBuilder::new();
        let mut dots = PathBuilder::new();
        let mut labels: Vec<(usize, f32, f32, f64, bool)> = Vec::new();
        let sel = self.sel_comp;
        for (i, c) in self.board.components.iter().enumerate() {
            if c.layer != layer || Some(i) == sel {
                continue;
            }
            match self.poly_screen(i) {
                None => {
                    let (sx, sy) = self.project(c.x, c.y);
                    if sx >= -10.0 && sx <= w + 10.0 && sy >= -10.0 && sy <= h + 10.0 {
                        dots.push_circle(sx as f32, sy as f32, dot_r);
                    }
                }
                Some(poly) => {
                    let (x0, y0, x1, y1) = Self::bbox_pts(&poly);
                    if x1 < -10.0 || x0 > w + 10.0 || y1 < -10.0 || y0 > h + 10.0 {
                        continue;
                    }
                    bulk.move_to(poly[0].0 as f32, poly[0].1 as f32);
                    for q in &poly[1..] {
                        bulk.line_to(q.0 as f32, q.1 as f32);
                    }
                    bulk.close();
                    let (pw, ph) = (x1 - x0, y1 - y0);
                    if pw >= 3.0 || ph >= 3.0 {
                        if pw.max(ph) >= LABEL_MIN_PX / LABEL_H_FRAC {
                            if let Some((size, rot)) =
                                fit_label_oriented(c.refdes.chars().count(), pw, ph)
                            {
                                labels.push((i, ((x0 + x1) / 2.0) as f32, ((y0 + y1) / 2.0) as f32, size, rot));
                            }
                        }
                    } else {
                        let (sx, sy) = self.project(c.x, c.y);
                        dots.push_circle(sx as f32, sy as f32, dot_r);
                    }
                }
            }
        }
        if let Some(p) = bulk.finish() {
            gfx::stroke_path(pm, &p, 1.0, OUTLINE, true);
        }
        if let Some(p) = dots.finish() {
            gfx::fill_path(pm, &p, OUTLINE, true);
        }
        for (i, cx, cy, size, rot) in &labels {
            let name = self.board.components[*i].refdes.clone();
            fonts.draw_centered(pm, &name, *cx, *cy, *size as f32, LABEL, Style::Bold, *rot);
        }

        // Pads overlay: pads of every resolvable component on this layer.
        if self.show_all_pins {
            for ci in self.overlay_comps() {
                if Some(ci) != sel {
                    self.draw_pins(pm, fonts, ci, w, h);
                }
            }
        }

        // Pass 2: selected component on top.
        if let Some(ci) = sel {
            if self.board.components[ci].layer == layer {
                self.draw_selected_comp(pm, fonts, ci, dot_r);
            }
        }

        // Net components (yellow outline) and net pins (yellow dots).
        self.draw_net(pm, w, h);

        // Selected component's pads.
        if let Some(ci) = sel {
            if self.board.components[ci].layer == layer {
                self.draw_pins(pm, fonts, ci, w, h);
            }
        }

        if self.measure_mode {
            let txt = self.measure_status_text();
            let (a, _) = fonts.ascent_descent(9.0, Style::Bold);
            fonts.draw(pm, &txt, 8.0, 8.0 + a, 9.0, STATUS_TEXT, Style::Bold);
            if !self.measure_pts.is_empty() || self.measure_hover.is_some() {
                self.draw_measure(pm, fonts);
            }
        }
    }

    fn draw_selected_comp(&self, pm: &mut Pixmap, fonts: &mut Fonts, ci: usize, dot_r: f32) {
        let c = &self.board.components[ci];
        match self.poly_screen(ci) {
            Some(poly) => {
                let (x0, y0, x1, y1) = Self::bbox_pts(&poly);
                if let Some(p) = Self::poly_path(&[poly]) {
                    gfx::stroke_path(pm, &p, 2.0, SELECTED, true);
                }
                let (pw, ph) = (x1 - x0, y1 - y0);
                if pw >= 3.0 || ph >= 3.0 {
                    if let Some((size, rot)) = fit_label_oriented(c.refdes.chars().count(), pw, ph) {
                        fonts.draw_centered(
                            pm, &c.refdes, ((x0 + x1) / 2.0) as f32, ((y0 + y1) / 2.0) as f32,
                            size as f32, LABEL, Style::Bold, rot,
                        );
                    }
                }
            }
            None => {
                let (sx, sy) = self.project(c.x, c.y);
                gfx::fill_circle(pm, sx as f32, sy as f32, dot_r, SELECTED);
            }
        }
    }

    fn draw_net(&mut self, pm: &mut Pixmap, w: f64, h: f64) {
        let Some(net) = self.sel_net else { return };
        // Components of the net.
        let comps: Vec<usize> = self.net_components().clone();
        let mut polys: Vec<[(f64, f64); 4]> = Vec::new();
        for ci in comps {
            let Some(poly) = self.poly_screen(ci) else { continue };
            let (x0, y0, x1, y1) = Self::bbox_pts(&poly);
            if x1 < -10.0 || x0 > w + 10.0 || y1 < -10.0 || y0 > h + 10.0 {
                continue;
            }
            if (x1 - x0) < 3.0 && (y1 - y0) < 3.0 {
                continue;
            }
            polys.push(poly);
        }
        if let Some(p) = Self::poly_path(&polys) {
            gfx::stroke_path(pm, &p, 2.0, NET_COMP, true);
        }
        // Pins of the net on this layer, one dot size per footprint pitch.
        let ppu = self.ppu();
        let mut dots = PathBuilder::new();
        for &pi in &self.board.net_pins[net] {
            let p = &self.board.pins[pi as usize];
            let c = &self.board.components[p.comp as usize];
            if c.layer != self.layer {
                continue;
            }
            let (sx, sy) = self.project(p.x, p.y);
            let pad = pad_radius_px(c.pad_pitch, ppu, 0.0, PAD_PITCH_FRAC_ALL);
            let r = (3.0f64).max(0.85 * pad);
            if sx < -r || sx > w + r || sy < -r || sy > h + r {
                continue;
            }
            dots.push_circle(sx as f32, sy as f32, r as f32);
        }
        if let Some(p) = dots.finish() {
            gfx::fill_path(pm, &p, NET_PIN, true);
        }
    }

    fn pad_name_px(max_len: u32, pin_r: f64) -> Option<f64> {
        if pin_r < PAD_NAME_MIN_R {
            return None;
        }
        fit_label_font(max_len.max(1) as usize, 2.0 * pin_r, 2.0 * pin_r, 6.0, 14.0)
    }

    fn draw_pins(&self, pm: &mut Pixmap, fonts: &mut Fonts, ci: usize, w: f64, h: f64) {
        let c = &self.board.components[ci];
        let proto = self.proto_style && self.proto_r.len() == self.board.components.len();
        let pin_r = if proto {
            self.proto_r[ci] * self.ppu()
        } else {
            pad_radius_px(c.pad_pitch, self.ppu(), self.pad_floor(), PAD_PITCH_FRAC_ALL)
        };
        let ring_on = pin_r >= if proto { 1.5 } else { PAD_RING_MIN_R };
        let name_px = Self::pad_name_px(c.max_pin_name_len, pin_r);
        for pi in c.pin_start..c.pin_start + c.pin_count {
            let p = &self.board.pins[pi as usize];
            let (sx, sy) = self.project(p.x, p.y);
            if sx < -2.0 || sx > w + 2.0 || sy < -2.0 || sy > h + 2.0 {
                continue;
            }
            let chosen = self.sel_pin == Some(pi as usize);
            if ring_on {
                if chosen {
                    gfx::stroke_circle(pm, sx as f32, sy as f32, pin_r as f32, 2.0, SELECTED_PIN);
                } else {
                    gfx::stroke_circle(pm, sx as f32, sy as f32, pin_r as f32, 1.0, PAD_RING);
                }
                if let Some(px) = name_px {
                    fonts.draw_centered(pm, &p.name, sx as f32, sy as f32, px as f32, PIN_NAME, Style::Bold, false);
                    continue;
                }
            } else {
                let r = if chosen { pin_r.max(3.5) } else { pin_r.max(2.5) };
                gfx::fill_circle(pm, sx as f32, sy as f32, r as f32, if chosen { SELECTED_PIN } else { PAD_RING });
            }
            if chosen {
                let px = 10.0f32;
                let (a, d) = fonts.ascent_descent(px, Style::Bold);
                let baseline = sy as f32 + (a - d) / 2.0;
                fonts.draw(pm, &p.name, (sx + pin_r + 4.0) as f32, baseline, px, PIN_NAME, Style::Bold);
            }
        }
    }

    fn draw_measure(&self, pm: &mut Pixmap, fonts: &mut Fonts) {
        let mut endpoints = self.measure_pts.clone();
        if endpoints.len() == 1 {
            if let Some(h) = self.measure_hover {
                endpoints.push(h);
            }
        }
        const DOT_R: f32 = 4.0;
        for &(x, y) in &self.measure_pts {
            let (sx, sy) = self.project(x, y);
            gfx::fill_circle(pm, sx as f32, sy as f32, DOT_R, MEAS_COLOR);
            gfx::stroke_circle(pm, sx as f32, sy as f32, DOT_R, 1.0, 0x000000);
        }
        if endpoints.len() == 2 {
            let (x1, y1) = endpoints[0];
            let (x2, y2) = endpoints[1];
            let (sx1, sy1) = self.project(x1, y1);
            let (sx2, sy2) = self.project(x2, y2);
            gfx::line(pm, sx1 as f32, sy1 as f32, sx2 as f32, sy2 as f32, 4.0, 0x000000, true);
            gfx::line(pm, sx1 as f32, sy1 as f32, sx2 as f32, sy2 as f32, 2.0, MEAS_COLOR, true);
            if self.measure_pts.len() == 1 {
                gfx::stroke_circle(pm, sx2 as f32, sy2 as f32, DOT_R, 2.0, MEAS_COLOR);
            }
            let d = ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt();
            let label = self.format_distance(d);
            let (mx, my) = ((sx1 + sx2) / 2.0, (sy1 + sy2) / 2.0);
            let (dx, dy) = (sx2 - sx1, sy2 - sy1);
            let seg = (dx * dx + dy * dy).sqrt().max(1.0);
            let (tx, ty) = (mx + (-dy / seg) * 14.0, my + (dx / seg) * 14.0);
            let px = 9.0f32;
            let tw = fonts.width(&label, px, Style::Bold) as f64;
            let (a, d2) = fonts.ascent_descent(px, Style::Bold);
            let th = (a + d2) as f64;
            let pad = 3.0;
            let (bx0, by0) = (tx - tw / 2.0 - pad, ty - th / 2.0 - pad);
            gfx::fill_rect(pm, bx0 as f32, by0 as f32, (tw + 2.0 * pad) as f32, (th + 2.0 * pad) as f32, 0x1A1A1A);
            gfx::stroke_rect(pm, bx0 as f32, by0 as f32, (tw + 2.0 * pad) as f32, (th + 2.0 * pad) as f32, MEAS_COLOR);
            fonts.draw(pm, &label, (tx - tw / 2.0) as f32, (by0 + pad) as f32 + a, px, MEAS_COLOR, Style::Bold);
        }
    }

    // ------------------------------------------------------------ tooltip

    /// Lines for the pin tooltip: (header, body) like `_eval_hover`.
    pub fn tooltip_text(&self, ci: usize, pi: usize) -> (String, Vec<String>) {
        const MAX_ROWS: usize = 10;
        let c = &self.board.components[ci];
        let pin = &self.board.pins[pi];
        let net_name = |p: &bv_core::Pin| -> String {
            if p.net == NO_NET { String::new() } else { self.board.nets[p.net as usize].clone() }
        };
        let rows: Vec<(String, String)> = self
            .board
            .comp_pins(c)
            .iter()
            .map(|p| (p.name.clone(), net_name(p)))
            .collect();
        let cur = rows.iter().position(|r| r.0 == pin.name).unwrap_or(0);
        let n = rows.len();
        let lo = if n > MAX_ROWS {
            (cur as i64 - (MAX_ROWS / 2) as i64).clamp(0, (n - MAX_ROWS) as i64) as usize
        } else {
            0
        };
        let hi = (lo + MAX_ROWS).min(n);
        let mut lines = Vec::new();
        let net = net_name(pin);
        lines.push(format!(" Pin: {}", pin.name));
        lines.push(format!(" Net: {}", if net.is_empty() { "-" } else { &net }));
        lines.push(format!(" Info: {}", if c.device.is_empty() { "\u{2014}" } else { &c.device }));
        lines.push("\u{2500}".repeat(22));
        if lo > 0 {
            lines.push("  ...".to_string());
        }
        for r in &rows[lo..hi] {
            let mark = if r.0 == pin.name { '\u{25B6}' } else { ' ' };
            lines.push(format!("{} {}: {}", mark, r.0, if r.1.is_empty() { "-" } else { &r.1 }));
        }
        if hi < n {
            lines.push("  ...".to_string());
        }
        (c.refdes.clone(), lines)
    }
}
