// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Small drawing helpers on top of tiny-skia (colours are 0xRRGGBB).

use tiny_skia::{FillRule, Paint, Path, PathBuilder, PixmapMut, Rect, Stroke, Transform};

pub fn paint(rgb: u32, aa: bool) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(((rgb >> 16) & 0xFF) as u8, ((rgb >> 8) & 0xFF) as u8, (rgb & 0xFF) as u8, 255);
    p.anti_alias = aa;
    p
}

pub fn fill_rect(pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32, rgb: u32) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(r) = Rect::from_xywh(x, y, w, h) {
        pm.fill_rect(r, &paint(rgb, false), Transform::identity(), None);
    }
}

/// 1 px rectangle outline inside (x, y, w, h).
pub fn stroke_rect(pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32, rgb: u32) {
    fill_rect(pm, x, y, w, 1.0, rgb);
    fill_rect(pm, x, y + h - 1.0, w, 1.0, rgb);
    fill_rect(pm, x, y, 1.0, h, rgb);
    fill_rect(pm, x + w - 1.0, y, 1.0, h, rgb);
}

pub fn hline(pm: &mut PixmapMut, x: f32, y: f32, w: f32, rgb: u32) {
    fill_rect(pm, x, y, w, 1.0, rgb);
}

pub fn vline(pm: &mut PixmapMut, x: f32, y: f32, h: f32, rgb: u32) {
    fill_rect(pm, x, y, 1.0, h, rgb);
}

pub fn line(pm: &mut PixmapMut, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, rgb: u32, round: bool) {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    if let Some(p) = pb.finish() {
        let mut s = Stroke { width, ..Stroke::default() };
        if round {
            s.line_cap = tiny_skia::LineCap::Round;
        }
        pm.stroke_path(&p, &paint(rgb, true), &s, Transform::identity(), None);
    }
}

pub fn stroke_path(pm: &mut PixmapMut, p: &Path, width: f32, rgb: u32, aa: bool) {
    let s = Stroke { width, ..Stroke::default() };
    pm.stroke_path(p, &paint(rgb, aa), &s, Transform::identity(), None);
}

pub fn fill_path(pm: &mut PixmapMut, p: &Path, rgb: u32, aa: bool) {
    pm.fill_path(p, &paint(rgb, aa), FillRule::Winding, Transform::identity(), None);
}

pub fn circle_path(cx: f32, cy: f32, r: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, r);
    pb.finish()
}

pub fn stroke_circle(pm: &mut PixmapMut, cx: f32, cy: f32, r: f32, width: f32, rgb: u32) {
    if let Some(p) = circle_path(cx, cy, r) {
        stroke_path(pm, &p, width, rgb, true);
    }
}

pub fn fill_circle(pm: &mut PixmapMut, cx: f32, cy: f32, r: f32, rgb: u32) {
    if let Some(p) = circle_path(cx, cy, r) {
        fill_path(pm, &p, rgb, true);
    }
}
