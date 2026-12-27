// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! The board canvas: view state (zoom, pan, rotation, mirror, layer),
//! selection, hit-testing and drawing. A port of the shared
//! behaviour in `src/board_canvas.py` (CanvasCommon + BoardCanvasGL), with
//! the same constants and rules.

use crate::gfx;
use crate::text::{Fonts, Style};
use bv_core::{Board, Component, Layer, NO_NET};
use tiny_skia::{Path, PathBuilder, PixmapMut};

// ---- palette (board_canvas.py THEME_*) ---------------------------------
pub const BG: u32 = 0x000000;
pub const OUTLINE: u32 = 0xD0D0D0;
pub const SELECTED: u32 = 0xFF4040;
pub const SELECTED_PIN: u32 = 0xFF3B3B;
pub const LABEL: u32 = 0x8C8C8C;
pub const PIN_NAME: u32 = 0xFFFFFF;
pub const PAD_RING: u32 = 0xD0D0D0;
/// Stand-alone test points: the old viewer's teal.
pub const TEST_POINT: u32 = 0x008080;
/// Drawn radius of a test point on the board, in mm.
const TEST_POINT_R_MM: f64 = 0.23;
pub const NET_PIN: u32 = 0xFFF000;
pub const NET_COMP: u32 = 0xFFE800;

// ---- constants ---------------------------------------------------------
pub const MIN_ZOOM: f64 = 0.4;
pub const MAX_ZOOM: f64 = 60.0;
pub const WHEEL_FACTOR: f64 = 1.32;
const DRAG_THRESHOLD_PX: f64 = 3.0;
const CLICK_RADIUS_PX: f64 = 18.0;
const PIN_CLICK_RADIUS_PX: f64 = 10.0;
const NEAR_MISS_PX: f64 = 6.0;
const PAD_PITCH_FRAC_ALL: f64 = 0.30;
/// Largest pad ring on the board, in mm: parts with few, far apart pins would
/// otherwise get huge circles.
const PAD_MAX_R_MM: f64 = 0.25;
/// A part with at most this many pins that has at least this many other parts
/// inside its frame (a mounting-hole pattern) gets a small name.
const HOLE_FRAME_MAX_PINS: u32 = 4;
const HOLE_FRAME_MIN_INSIDE: usize = 5;
const HOLE_FRAME_LABEL: f64 = 0.35;
/// Smaller frames are not looked at (keeps the per-frame work tiny).
const HOLE_FRAME_MIN_SIDE_MM: f64 = 5.0;
const PAD_RING_MIN_R: f64 = 2.0;
const PAD_NAME_MIN_R: f64 = 7.0;
const DOT_RADIUS: f64 = 1.4;
const LABEL_MIN_PX: f64 = 7.0;
const LABEL_MAX_PX: f64 = 220.0;
const LABEL_H_FRAC: f64 = 0.7;
const LABEL_CHAR_W: f64 = 0.62;
const LABEL_BIG_PX: f64 = 36.0;
const PAD: f64 = 12.0;

pub const DRAG_THRESHOLD: f64 = DRAG_THRESHOLD_PX;

/// Tooltip body line that stands for a horizontal rule.
pub const TIP_RULE: &str = "\u{1}";

/// What a click did, so the window can update panels and search boxes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClickResult {
    None,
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

/// A stand-alone dot under the pointer.
#[derive(Clone, Copy)]
pub enum TestHit {
    Point(usize),
    Part(usize),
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
    pub hover_enabled: bool,
    pub show_all_pins: bool,
    /// Stand-alone test points (probe points and parts without a frame).
    pub show_tests: bool,
    /// Straight lines from the picked pin to the rest of its net.
    pub show_lines: bool,
    /// Like `show_lines`, but only the line to the nearest pin. At most one
    /// of the two is on.
    pub show_line1: bool,
    pub w: f64,
    pub h: f64,
    proj: Proj,
    /// Net-component cache: (net, layer) -> component indices.
    net_comp_cache: Option<(usize, Layer, Vec<usize>)>,
}

const LINES_MAX_PINS: usize = 50;
const DASH_LEN: f64 = 7.0;
const DASH_STEP: f64 = 13.0;
const LINE_END_R: f32 = 4.0;

/// Part of the segment a-b inside the w x h window, as two positions 0..1.
fn clip_segment(a: (f64, f64), b: (f64, f64), w: f64, h: f64) -> Option<(f64, f64)> {
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (start, delta, max) in [(a.0, b.0 - a.0, w), (a.1, b.1 - a.1, h)] {
        if delta == 0.0 {
            if start < 0.0 || start > max {
                return None;
            }
        } else {
            let (u, v) = (-start / delta, (max - start) / delta);
            t0 = t0.max(u.min(v));
            t1 = t1.min(u.max(v));
        }
    }
    (t0 < t1).then_some((t0, t1))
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

/// Label placement for a component frame: centre, font size and the angle the
/// text runs along (radians, screen space). Frames drawn at an oblique angle
/// get a label along their long edge.
fn poly_label(poly: &[(f64, f64); 4], len: usize) -> Option<(f32, f32, f64, f32)> {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(x, y) in poly {
        x0 = x0.min(x);
        x1 = x1.max(x);
        y0 = y0.min(y);
        y1 = y1.max(y);
    }
    let (cx, cy) = (((x0 + x1) / 2.0) as f32, ((y0 + y1) / 2.0) as f32);
    let e1 = (poly[1].0 - poly[0].0, poly[1].1 - poly[0].1);
    let e2 = (poly[3].0 - poly[0].0, poly[3].1 - poly[0].1);
    let (l1, l2) = ((e1.0 * e1.0 + e1.1 * e1.1).sqrt(), (e2.0 * e2.0 + e2.1 * e2.1).sqrt());
    let oblique = |e: (f64, f64), l: f64| l > 1e-6 && e.0.abs().min(e.1.abs()) / l > 0.03;
    if oblique(e1, l1) || oblique(e2, l2) {
        let (long, ll, ls) = if l1 >= l2 { (e1, l1, l2) } else { (e2, l2, l1) };
        let size = fit_label_font(len, ll, ls, LABEL_MIN_PX, LABEL_MAX_PX)?;
        let mut a = long.1.atan2(long.0);
        if a > std::f64::consts::FRAC_PI_2 {
            a -= std::f64::consts::PI;
        } else if a <= -std::f64::consts::FRAC_PI_2 {
            a += std::f64::consts::PI;
        }
        return Some((cx, cy, size, a as f32));
    }
    let (size, rot) = fit_label_oriented(len, x1 - x0, y1 - y0)?;
    Some((cx, cy, size, if rot { -std::f32::consts::FRAC_PI_2 } else { 0.0 }))
}

fn pad_radius_px(pitch: f64, ppu: f64, floor: f64, frac: f64) -> f64 {
    if pitch <= 0.0 || ppu <= 0.0 {
        return floor;
    }
    // follows the zoom smoothly; never below a 1 px dot
    (pitch * ppu * frac).max(floor.min(0.5))
}

/// Centre of the pixel holding `v`, so 1 px lines stay sharp.
fn snap(v: f64) -> f32 {
    v.floor() as f32 + 0.5
}

/// Component frame in screen space: origin, unit edge vectors and lengths.
struct Frame {
    o: (f64, f64),
    u: (f64, f64),
    v: (f64, f64),
    lu: f64,
    lv: f64,
}

impl Frame {
    fn clamp(t: f64, r: f64, len: f64) -> f64 {
        if len <= 2.0 * r { len / 2.0 } else { t.clamp(r, len - r) }
    }

    /// Move (sx, sy) inside the frame so a circle of radius `r` fits.
    fn place(&self, sx: f64, sy: f64, r: f64) -> (f64, f64) {
        let (dx, dy) = (sx - self.o.0, sy - self.o.1);
        let a = Self::clamp(dx * self.u.0 + dy * self.u.1, r, self.lu);
        let b = Self::clamp(dx * self.v.0 + dy * self.v.1, r, self.lv);
        (self.o.0 + self.u.0 * a + self.v.0 * b, self.o.1 + self.u.1 * a + self.v.1 * b)
    }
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
            hover_enabled: true,
            show_all_pins: false,
            show_tests: false,
            show_lines: false,
            show_line1: false,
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
                let (x, y) = self.comp_centre(i);
                self.center_on(x, y);
            }
        }
    }

    fn comp_centre(&self, ci: usize) -> (f64, f64) {
        let b = self.board.components[ci].bbox;
        ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0)
    }

    /// Zoom in on the selected component (about a quarter of the canvas
    /// wide) and centre it.
    pub fn zoom_to_selected(&mut self) {
        let Some(ci) = self.sel_comp else { return };
        if self.w < 30.0 || self.h < 30.0 {
            return;
        }
        let l = self.board.components[ci].layer;
        if l != self.layer {
            self.set_layer(l);
        }
        if let Some(q) = self.poly_screen(ci) {
            let (x0, y0, x1, y1) = Self::bbox_pts(&q);
            let factor = (self.w * 0.25 / (x1 - x0).max(1e-6)).min(self.h * 0.35 / (y1 - y0).max(1e-6));
            self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        } else {
            self.zoom = 12.0f64.clamp(MIN_ZOOM, MAX_ZOOM);
        }
        let (x, y) = self.comp_centre(ci);
        self.center_on(x, y);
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

    /// Pads smaller than this on screen are drawn but not clickable.
    const ALL_PINS_MIN_PITCH_PX: f64 = 2.0;

    /// Components whose pads the "Pads" overlay shows: all on this layer
    /// that are in view (no pin budget, so pads never come and go).
    fn overlay_comps(&self) -> Vec<usize> {
        let (w, h) = (self.w, self.h);
        let mut out = Vec::new();
        for (i, c) in self.board.components.iter().enumerate() {
            if c.layer != self.layer || c.pin_count == 0 {
                continue;
            }
            let p0 = self.project(c.bbox[0], c.bbox[1]);
            let p1 = self.project(c.bbox[2], c.bbox[3]);
            let (x0, x1) = (p0.0.min(p1.0), p0.0.max(p1.0));
            let (y0, y1) = (p0.1.min(p1.1), p0.1.max(p1.1));
            if x1 < -8.0 || x0 > w + 8.0 || y1 < -8.0 || y0 > h + 8.0 {
                continue;
            }
            out.push(i);
        }
        out
    }

    /// Pin under (cx, cy) among all overlay components: (component, pin).
    fn find_overlay_pin(&self, cx: f64, cy: f64) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        let mut best_d = f64::MAX;
        let ppu = self.ppu();
        for ci in self.overlay_comps() {
            if self.hidden(ci) {
                continue;
            }
            let pitch = self.board.components[ci].pad_pitch;
            if pitch > 0.0 && pitch * ppu < Self::ALL_PINS_MIN_PITCH_PX {
                continue;
            }
            if let Some(pi) = self.find_pin_at(ci, cx, cy) {
                let p = &self.board.pins[pi];
                let (sx, sy) = self.pin_screen(&self.frame_of(ci), p.x, p.y, self.ring_r(ci));
                let d = ((sx - cx).powi(2) + (sy - cy).powi(2)).sqrt();
                if d < best_d {
                    best_d = d;
                    best = Some((ci, pi));
                }
            }
        }
        best
    }

    /// A part without a frame counts as a test point and goes with them.
    fn hidden(&self, ci: usize) -> bool {
        !self.show_tests && self.board.components[ci].poly.is_none() && self.sel_comp != Some(ci)
    }

    fn test_r(&self) -> f64 {
        (TEST_POINT_R_MM * self.board.units_per_mm * self.ppu()).max(1.0)
    }

    /// Add one test point: a ring, or a small dot when too small for one.
    fn push_test(&self, x: f64, y: f64, r: f64, rings: &mut PathBuilder, dots: &mut PathBuilder) {
        let (sx, sy) = self.project(x, y);
        if sx < -r || sx > self.w + r || sy < -r || sy > self.h + r {
            return;
        }
        if r >= PAD_RING_MIN_R {
            rings.push_circle(sx as f32, sy as f32, r as f32);
        } else {
            dots.push_circle(sx as f32, sy as f32, r as f32);
        }
    }

    // ------------------------------------------------------------ polygons

    fn poly_screen(&self, ci: usize) -> Option<[(f64, f64); 4]> {
        let p = self.board.components[ci].poly?;
        Some([
            self.project(p[0][0], p[0][1]),
            self.project(p[1][0], p[1][1]),
            self.project(p[2][0], p[2][1]),
            self.project(p[3][0], p[3][1]),
        ])
    }

    /// Screen-space frame of a component, used to pull pad rings inside it.
    fn frame_of(&self, ci: usize) -> Option<Frame> {
        let q = self.poly_screen(ci)?;
        let e1 = (q[1].0 - q[0].0, q[1].1 - q[0].1);
        let e2 = (q[3].0 - q[0].0, q[3].1 - q[0].1);
        let (lu, lv) = ((e1.0 * e1.0 + e1.1 * e1.1).sqrt(), (e2.0 * e2.0 + e2.1 * e2.1).sqrt());
        if lu < 1e-6 || lv < 1e-6 {
            return None;
        }
        Some(Frame { o: q[0], u: (e1.0 / lu, e1.1 / lu), v: (e2.0 / lv, e2.1 / lv), lu, lv })
    }

    /// Pad pitch of `ci` as used for drawing its pads.
    fn pad_pitch_of(&self, ci: usize) -> f64 {
        let cap = PAD_MAX_R_MM * self.board.units_per_mm / PAD_PITCH_FRAC_ALL;
        self.board.components[ci].pad_pitch.min(cap)
    }

    /// Does the frame of `ci` surround many other parts of its side?
    fn is_hole_frame(&self, ci: usize) -> bool {
        let c = &self.board.components[ci];
        if c.pin_count > HOLE_FRAME_MAX_PINS {
            return false;
        }
        let Some(poly) = &c.poly else { return false };
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &[x, y] in poly {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        if (x1 - x0).min(y1 - y0) < HOLE_FRAME_MIN_SIDE_MM * self.board.units_per_mm {
            return false;
        }
        let inside = |o: &Component| o.layer == c.layer && o.x > x0 && o.x < x1 && o.y > y0 && o.y < y1;
        // `ci` itself is one of them
        self.board.components.iter().filter(|o| inside(o)).take(HOLE_FRAME_MIN_INSIDE + 1).count() > HOLE_FRAME_MIN_INSIDE
    }

    /// Ring radius in px for the pads of component `ci`.
    fn ring_r(&self, ci: usize) -> f64 {
        pad_radius_px(self.pad_pitch_of(ci), self.ppu(), self.pad_floor(), PAD_PITCH_FRAC_ALL)
    }

    /// Where a pin is drawn and hit-tested: its real position, moved inwards
    /// just enough for the whole ring to lie inside the component frame.
    fn pin_screen(&self, frame: &Option<Frame>, x: f64, y: f64, r: f64) -> (f64, f64) {
        let (sx, sy) = self.project(x, y);
        match frame {
            Some(f) => f.place(sx, sy, r),
            None => (sx, sy),
        }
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
        // only used for parts whose pad pitch is unknown (single pads)
        (1.2 * self.zoom.powf(0.35)).clamp(0.8, 6.0)
    }

    // ------------------------------------------------------------ hit tests

    fn pin_reach_px(&self, ci: usize) -> f64 {
        let pad = pad_radius_px(self.pad_pitch_of(ci), self.ppu(), self.pad_floor(), PAD_PITCH_FRAC_ALL);
        // the whole ring (plus a little slack) counts as the pin
        PIN_CLICK_RADIUS_PX.max(pad * 1.15 + 1.0)
    }

    /// Index (into `board.pins`) of the pin of component `ci` under (cx, cy).
    pub fn find_pin_at(&self, ci: usize, cx: f64, cy: f64) -> Option<usize> {
        let c = &self.board.components[ci];
        let reach = self.pin_reach_px(ci);
        let frame = self.frame_of(ci);
        let ring = self.ring_r(ci);
        let mut best: Option<usize> = None;
        let mut best_d = reach;
        for pi in c.pin_start..c.pin_start + c.pin_count {
            let p = &self.board.pins[pi as usize];
            let (sx, sy) = self.pin_screen(&frame, p.x, p.y, ring);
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

    /// Test point (or part without a frame) under the pointer.
    pub fn test_hit(&self, cx: f64, cy: f64) -> Option<TestHit> {
        if !self.show_tests || cx < 0.0 || cy < 0.0 || cx >= self.w || cy >= self.h {
            return None;
        }
        let mut best = None;
        let mut best_d = self.test_r().max(4.0);
        let mut near = |x: f64, y: f64, hit: TestHit| {
            let (sx, sy) = self.project(x, y);
            let d = (sx - cx).hypot(sy - cy);
            if d <= best_d {
                best_d = d;
                best = Some(hit);
            }
        };
        for (i, t) in self.board.test_points.iter().enumerate() {
            if t.layer == self.layer {
                near(t.x, t.y, TestHit::Point(i));
            }
        }
        for (i, c) in self.board.components.iter().enumerate() {
            if c.layer == self.layer && c.poly.is_none() {
                near(c.x, c.y, TestHit::Part(i));
            }
        }
        best
    }

    /// Header and lines of the tooltip for `test_hit`: the net name.
    pub fn test_tooltip(&self, hit: TestHit) -> (String, Vec<String>) {
        let name = |n: u32| if n == NO_NET { "NC".to_string() } else { self.board.nets[n as usize].clone() };
        let (header, net) = match hit {
            TestHit::Point(i) => ("Test point".to_string(), name(self.board.test_points[i].net)),
            TestHit::Part(ci) => {
                let c = &self.board.components[ci];
                let mut nets: Vec<u32> = self.board.comp_pins(c).iter().map(|p| p.net).filter(|&n| n != NO_NET).collect();
                nets.sort_unstable();
                nets.dedup();
                let text = if nets.is_empty() {
                    "NC".to_string()
                } else {
                    nets.iter().take(4).map(|&n| name(n)).collect::<Vec<_>>().join(", ")
                };
                (c.refdes.clone(), text)
            }
        };
        (header, vec![format!(" Net: {net}")])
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
    pub fn draw(&mut self, pm: &mut PixmapMut, fonts: &mut Fonts) {
        // the image may be wider than the canvas (the panel is drawn over it)
        let (w, h) = (self.w, self.h);
        pm.fill(tiny_skia::Color::BLACK);
        let layer = self.layer;
        let zoom = self.zoom;
        let dot_r = (DOT_RADIUS * zoom.powf(0.4)).max(1.0) as f32;

        // Pass 1: bulk outlines, dots, auto-labels.
        let mut bulk = PathBuilder::new();
        let mut dots = PathBuilder::new();
        let mut corners: Vec<(f32, f32)> = Vec::new();
        let mut labels: Vec<(usize, f32, f32, f64, f32)> = Vec::new();
        let sel = self.sel_comp;
        let test_r = self.test_r();
        let mut test_rings = PathBuilder::new();
        let mut test_dots = PathBuilder::new();
        if self.show_tests {
            for t in self.board.test_points.iter().filter(|t| t.layer == layer) {
                self.push_test(t.x, t.y, test_r, &mut test_rings, &mut test_dots);
            }
        }
        for (i, c) in self.board.components.iter().enumerate() {
            if c.layer != layer || Some(i) == sel {
                continue;
            }
            match self.poly_screen(i) {
                None => {
                    if self.show_tests {
                        self.push_test(c.x, c.y, test_r, &mut test_rings, &mut test_dots);
                    }
                }
                Some(poly) => {
                    let (x0, y0, x1, y1) = Self::bbox_pts(&poly);
                    if x1 < -10.0 || x0 > w + 10.0 || y1 < -10.0 || y0 > h + 10.0 {
                        continue;
                    }
                    bulk.move_to(snap(poly[0].0), snap(poly[0].1));
                    for q in &poly[1..] {
                        bulk.line_to(snap(q.0), snap(q.1));
                    }
                    bulk.close();
                    // A 1 px stroke only part-covers the corner pixel of an
                    // upright rectangle; remember it and fill it afterwards.
                    let at: [(f32, f32); 4] = std::array::from_fn(|k| (snap(poly[k].0), snap(poly[k].1)));
                    for k in 0..4 {
                        let (prev, here, next) = (at[(k + 3) % 4], at[k], at[(k + 1) % 4]);
                        let square = (prev.0 == here.0 && next.1 == here.1) || (prev.1 == here.1 && next.0 == here.0);
                        if square && prev != here && next != here {
                            corners.push(here);
                        }
                    }
                    let (pw, ph) = (x1 - x0, y1 - y0);
                    if pw >= 3.0 || ph >= 3.0 {
                        if pw.max(ph) >= LABEL_MIN_PX / LABEL_H_FRAC {
                            if let Some((lx, ly, size, ang)) = poly_label(&poly, c.refdes.chars().count()) {
                                let small = if self.is_hole_frame(i) { HOLE_FRAME_LABEL } else { 1.0 };
                                labels.push((i, lx, ly, size * small, ang));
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
        for (x, y) in corners {
            gfx::fill_rect(pm, x - 0.5, y - 0.5, 1.0, 1.0, OUTLINE);
        }
        if let Some(p) = dots.finish() {
            gfx::fill_path(pm, &p, OUTLINE, true);
        }
        if let Some(p) = test_rings.finish() {
            gfx::stroke_path(pm, &p, 1.0, TEST_POINT, true);
        }
        if let Some(p) = test_dots.finish() {
            gfx::fill_path(pm, &p, TEST_POINT, true);
        }
        for (i, cx, cy, size, ang) in &labels {
            let name = self.board.components[*i].refdes.clone();
            fonts.draw_centered_angle(pm, &name, *cx, *cy, *size as f32, LABEL, Style::Bold, *ang);
        }

        // Pads overlay: pads of every component on this layer in view.
        if self.show_all_pins {
            let mut rings = PathBuilder::new();
            for ci in self.overlay_comps() {
                if Some(ci) != sel && self.board.components[ci].poly.is_some() {
                    self.draw_pins(pm, fonts, ci, w, h, &mut rings);
                }
            }
            if let Some(p) = rings.finish() {
                gfx::stroke_path(pm, &p, 1.0, PAD_RING, true);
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

        if self.show_lines || self.show_line1 {
            self.draw_net_lines(pm, w, h);
        }

        // Selected component's pads.
        if let Some(ci) = sel {
            if self.board.components[ci].layer == layer {
                let mut rings = PathBuilder::new();
                self.draw_pins(pm, fonts, ci, w, h, &mut rings);
                if let Some(p) = rings.finish() {
                    gfx::stroke_path(pm, &p, 1.0, PAD_RING, true);
                }
            }
        }
    }

    fn draw_selected_comp(&self, pm: &mut PixmapMut, fonts: &mut Fonts, ci: usize, dot_r: f32) {
        let c = &self.board.components[ci];
        match self.poly_screen(ci) {
            Some(poly) => {
                let (x0, y0, x1, y1) = Self::bbox_pts(&poly);
                if let Some(p) = Self::poly_path(&[poly]) {
                    gfx::stroke_path(pm, &p, 2.0, SELECTED, true);
                }
                let (pw, ph) = (x1 - x0, y1 - y0);
                if pw >= 3.0 || ph >= 3.0 {
                    if let Some((lx, ly, size, ang)) = poly_label(&poly, c.refdes.chars().count()) {
                        let size = if self.is_hole_frame(ci) { size * HOLE_FRAME_LABEL } else { size };
                        fonts.draw_centered_angle(pm, &c.refdes, lx, ly, size as f32, LABEL, Style::Bold, ang);
                    }
                }
            }
            None => {
                let (sx, sy) = self.project(c.x, c.y);
                gfx::fill_circle(pm, sx as f32, sy as f32, dot_r, SELECTED);
            }
        }
    }

    fn draw_net(&mut self, pm: &mut PixmapMut, w: f64, h: f64) {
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
            let ring = pad_radius_px(self.pad_pitch_of(p.comp as usize), ppu, self.pad_floor(), PAD_PITCH_FRAC_ALL);
            let (sx, sy) = self.pin_screen(&self.frame_of(p.comp as usize), p.x, p.y, ring);
            let pad = pad_radius_px(self.pad_pitch_of(p.comp as usize), ppu, 0.0, PAD_PITCH_FRAC_ALL);
            let r = (3.0f64).max(0.85 * pad);
            if sx < -r || sx > w + r || sy < -r || sy > h + r {
                continue;
            }
            dots.push_circle(sx as f32, sy as f32, r as f32);
        }
        // test points on the net light up like its pins
        if self.show_tests {
            let r = (3.0f64).max(self.test_r());
            for t in &self.board.test_points {
                if t.layer != self.layer || t.net as usize != net {
                    continue;
                }
                let (sx, sy) = self.project(t.x, t.y);
                if sx >= -r && sx <= w + r && sy >= -r && sy <= h + r {
                    dots.push_circle(sx as f32, sy as f32, r as f32);
                }
            }
        }
        if let Some(p) = dots.finish() {
            gfx::fill_path(pm, &p, NET_PIN, true);
        }
    }

    /// The picked pin, when it sits on the highlighted net and that net has
    /// somewhere else to go.
    fn picked_on_net(&self) -> Option<usize> {
        let (net, pi) = (self.sel_net?, self.sel_pin?);
        (self.board.pins[pi].net as usize == net && self.board.net_pins[net].len() > 1).then_some(pi)
    }

    /// Where "Lines" starts from. Ground and very large nets get no lines (a
    /// solid mat of them would hide the board).
    pub fn line_origin(&self) -> Option<usize> {
        let pi = self.picked_on_net()?;
        let net = self.board.pins[pi].net as usize;
        let ok = self.board.net_pins[net].len() <= LINES_MAX_PINS && !self.board.nets[net].to_ascii_uppercase().contains("GND");
        ok.then_some(pi)
    }

    /// Where "Lines 1" starts from: any net, since it draws only one line.
    pub fn line1_origin(&self) -> Option<usize> {
        self.picked_on_net()
    }

    /// The point to run a jumper wire to: the closest pin (or shown test
    /// point) of the same net, on another part and on the same side of the
    /// board if there is one. Returns its position and side.
    fn nearest_on_net(&self, from: usize) -> Option<(f64, f64, Layer)> {
        let a = &self.board.pins[from];
        let side = self.board.components[a.comp as usize].layer;
        let pins = self.board.net_pins.get(a.net as usize)?.iter().map(|&pi| pi as usize).filter(|&pi| pi != from).map(|pi| {
            let p = &self.board.pins[pi];
            (p.comp == a.comp, self.board.components[p.comp as usize].layer, p.x, p.y)
        });
        let tests = self
            .board
            .test_points
            .iter()
            .filter(|t| self.show_tests && t.net == a.net)
            .map(|t| (false, t.layer, t.x, t.y));
        pins.chain(tests)
            .min_by(|i, j| {
                let key = |t: &(bool, Layer, f64, f64)| (t.0, t.1 != side, (t.2 - a.x).hypot(t.3 - a.y));
                let (x, y) = (key(i), key(j));
                (x.0, x.1).cmp(&(y.0, y.1)).then(x.2.total_cmp(&y.2))
            })
            .map(|t| (t.2, t.3, t.1))
    }

    /// Solid to pins on the side in view, dashed with a ring to the far side.
    fn draw_net_lines(&self, pm: &mut PixmapMut, w: f64, h: f64) {
        let origin = if self.show_line1 { self.line1_origin() } else { self.line_origin() };
        let Some(from) = origin else { return };
        let net = self.board.pins[from].net as usize;
        let ppu = self.ppu();
        let at = |pi: usize| {
            let p = &self.board.pins[pi];
            let ci = p.comp as usize;
            let ring = pad_radius_px(self.pad_pitch_of(ci), ppu, self.pad_floor(), PAD_PITCH_FRAC_ALL);
            let far = self.board.components[ci].layer != self.layer;
            (self.pin_screen(&self.frame_of(ci), p.x, p.y, ring), far)
        };
        let (a, a_far) = at(from);
        let mut solid = PathBuilder::new();
        let mut dashed = PathBuilder::new();
        let mut ends = PathBuilder::new();
        let mut line = |b: (f64, f64), far: bool| {
            let len = (b.0 - a.0).hypot(b.1 - a.1);
            if len < 1.0 {
                return;
            }
            // a single suggestion is always ringed so it stands out
            if far || self.show_line1 {
                ends.push_circle(b.0 as f32, b.1 as f32, LINE_END_R);
            }
            // Only the part inside the window, so a deep zoom stays cheap.
            let Some((t0, t1)) = clip_segment(a, b, w, h) else { return };
            let point = |t: f64| ((a.0 + (b.0 - a.0) * t) as f32, (a.1 + (b.1 - a.1) * t) as f32);
            let seg = |pb: &mut PathBuilder, s: f64, e: f64| {
                let (p, q) = (point(s), point(e));
                pb.move_to(p.0, p.1);
                pb.line_to(q.0, q.1);
            };
            if !far {
                seg(&mut solid, t0, t1);
                return;
            }
            let mut d = (t0 * len / DASH_STEP).floor() * DASH_STEP;
            while d < t1 * len {
                seg(&mut dashed, d / len, ((d + DASH_LEN) / len).min(1.0));
                d += DASH_STEP;
            }
        };
        if self.show_line1 {
            if let Some((x, y, side)) = self.nearest_on_net(from) {
                // prefer the drawn pad's position when the target is a pin
                let pin = self.board.net_pins[net].iter().map(|&p| p as usize).find(|&p| {
                    let q = &self.board.pins[p];
                    p != from && q.x == x && q.y == y && self.board.components[q.comp as usize].layer == side
                });
                match pin {
                    Some(pi) => {
                        let (b, far) = at(pi);
                        line(b, far);
                    }
                    None => line(self.project(x, y), side != self.layer),
                }
            }
        } else {
            for &pi in &self.board.net_pins[net] {
                if pi as usize != from {
                    let (b, far) = at(pi as usize);
                    line(b, far);
                }
            }
            for t in self.board.test_points.iter().filter(|t| self.show_tests && t.net as usize == net) {
                line(self.project(t.x, t.y), t.layer != self.layer);
            }
        }
        // the starting pin itself may be on the far side after a flip
        if a_far {
            ends.push_circle(a.0 as f32, a.1 as f32, LINE_END_R);
        }
        for path in [solid.finish(), dashed.finish(), ends.finish()].into_iter().flatten() {
            gfx::stroke_path(pm, &path, 1.0, NET_PIN, true);
        }
    }

    fn pad_name_px(max_len: u32, pin_r: f64) -> Option<f64> {
        if pin_r < PAD_NAME_MIN_R {
            return None;
        }
        fit_label_font(max_len.max(1) as usize, 2.0 * pin_r, 2.0 * pin_r, 6.0, 14.0)
    }

    /// One pad style at every zoom: a 1 px ring that grows with the zoom,
    /// shrinking to a 1-2 px dot when too small to be a ring. Rings are
    /// collected in `rings` and stroked together by the caller.
    fn draw_pins(&self, pm: &mut PixmapMut, fonts: &mut Fonts, ci: usize, w: f64, h: f64, rings: &mut PathBuilder) {
        let c = &self.board.components[ci];
        let pin_r = pad_radius_px(self.pad_pitch_of(ci), self.ppu(), self.pad_floor(), PAD_PITCH_FRAC_ALL);
        let ring_on = pin_r >= PAD_RING_MIN_R;
        let name_px = Self::pad_name_px(c.max_pin_name_len, pin_r);
        let frame = self.frame_of(ci);
        for pi in c.pin_start..c.pin_start + c.pin_count {
            let p = &self.board.pins[pi as usize];
            let (sx, sy) = self.pin_screen(&frame, p.x, p.y, pin_r);
            if sx < -pin_r || sx > w + pin_r || sy < -pin_r || sy > h + pin_r {
                continue;
            }
            let chosen = self.sel_pin == Some(pi as usize);
            if chosen {
                if ring_on {
                    gfx::stroke_circle(pm, snap(sx), snap(sy), pin_r as f32, 2.0, SELECTED_PIN);
                } else {
                    gfx::fill_circle(pm, snap(sx), snap(sy), 3.0, SELECTED_PIN);
                }
            } else if ring_on {
                rings.push_circle(snap(sx), snap(sy), pin_r as f32);
            } else {
                let d: f32 = if pin_r < 1.0 { 1.0 } else { 2.0 };
                gfx::fill_rect(pm, (sx as f32 - d / 2.0).round(), (sy as f32 - d / 2.0).round(), d, d, PAD_RING);
            }
            if let (true, Some(px)) = (ring_on, name_px) {
                fonts.draw_centered(pm, &p.name, sx as f32, sy as f32, px as f32, PIN_NAME, Style::Bold, false);
            } else if chosen {
                let px = 10.0f32;
                let (a, d) = fonts.ascent_descent(px, Style::Bold);
                let baseline = sy as f32 + (a - d) / 2.0;
                fonts.draw(pm, &p.name, (sx + pin_r + 4.0) as f32, baseline, px, PIN_NAME, Style::Bold);
            }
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
            .map(|p| (p.name.to_string(), net_name(p)))
            .collect();
        let cur = rows.iter().position(|r| r.0[..] == pin.name[..]).unwrap_or(0);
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
        (c.refdes.clone(), lines)
    }
}
