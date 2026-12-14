// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Software renderer: tiny-skia strokes batched into one path per style,
//! viewport culling and level-of-detail, then labels via `text`.

use crate::text::Text;
use crate::view::View;
use bv_core::{Board, Layer};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

pub struct Scene {
    pub board: Board,
    /// Pad radius per component (mils), precomputed once.
    pub pad_r: Vec<f32>,
}

impl Scene {
    pub fn new(board: Board) -> Self {
        let pad_r = board
            .components
            .iter()
            .map(|c| pad_radius(board.comp_pins(c)))
            .collect();
        Scene { board, pad_r }
    }
}

fn pad_radius(pins: &[bv_core::Pin]) -> f32 {
    if pins.len() < 2 {
        return 12.0;
    }
    let n = pins.len().min(100);
    let mut best = f64::MAX;
    for i in 0..n {
        for j in (i + 1)..n {
            let dx = pins[i].x - pins[j].x;
            let dy = pins[i].y - pins[j].y;
            let d = (dx * dx + dy * dy).sqrt();
            if d > 0.0 && d < best {
                best = d;
            }
        }
    }
    if best == f64::MAX {
        return 12.0;
    }
    ((best * 0.4) as f32).clamp(3.0, 40.0)
}

pub struct Stats {
    pub drawn: usize,
    pub total: usize,
}

fn paint(r: u8, g: u8, b: u8, aa: bool) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(r, g, b, 255);
    p.anti_alias = aa;
    p
}

/// Draw one frame for `layer` into `pm`, then copy to `out` (0x00RRGGBB)
/// and add the text labels.
pub fn draw(
    scene: &Scene,
    view: &View,
    layer: Layer,
    pm: &mut Pixmap,
    out: &mut [u32],
    text: &mut Text,
) -> Stats {
    let w = pm.width() as f64;
    let h = pm.height() as f64;
    pm.fill(Color::BLACK);

    let board = &scene.board;
    let mut outline = PathBuilder::new();
    for s in &board.outline {
        let (x0, y0) = view.to_screen(s[0], s[1]);
        let (x1, y1) = view.to_screen(s[2], s[3]);
        if (x0 < 0.0 && x1 < 0.0) || (y0 < 0.0 && y1 < 0.0) || (x0 > w && x1 > w) || (y0 > h && y1 > h) {
            continue;
        }
        outline.move_to(x0 as f32, y0 as f32);
        outline.line_to(x1 as f32, y1 as f32);
    }

    let mut rects = PathBuilder::new();
    let mut rings = PathBuilder::new();
    let mut dots = PathBuilder::new();
    let mut labels: Vec<(usize, f32, f32, f32, f32)> = Vec::new();
    let mut drawn = 0usize;

    for (i, c) in board.components.iter().enumerate() {
        if c.layer != layer {
            continue;
        }
        let r = scene.pad_r[i] as f64;
        let b = [c.bbox[0] - r, c.bbox[1] - r, c.bbox[2] + r, c.bbox[3] + r];
        let (x0, y0, x1, y1) = view.rect_to_screen(b);
        if x1 < 0.0 || y1 < 0.0 || x0 > w || y0 > h {
            continue;
        }
        drawn += 1;
        let (bw, bh) = (x1 - x0, y1 - y0);
        if bw.max(bh) < 2.0 {
            if let Some(rc) = Rect::from_xywh(x0 as f32, y0 as f32, 1.5, 1.5) {
                dots.push_rect(rc);
            }
            continue;
        }
        if let Some(rc) = Rect::from_ltrb(x0 as f32, y0 as f32, x1 as f32, y1 as f32) {
            rects.push_rect(rc);
        }
        let pr = (r * view.scale) as f32;
        if pr >= 1.5 {
            for p in board.comp_pins(c) {
                let (px, py) = view.to_screen(p.x, p.y);
                if px >= -pr as f64 && py >= -pr as f64 && px <= w + pr as f64 && py <= h + pr as f64 {
                    rings.push_circle(px as f32, py as f32, pr);
                }
            }
        }
        if bw >= 14.0 && bh >= 8.0 {
            labels.push((i, ((x0 + x1) / 2.0) as f32, ((y0 + y1) / 2.0) as f32, bw as f32, bh as f32));
        }
    }

    let stroke = Stroke { width: 1.0, ..Stroke::default() };
    let id = Transform::identity();
    if let Some(p) = outline.finish() {
        pm.stroke_path(&p, &paint(255, 255, 255, true), &stroke, id, None);
    }
    if let Some(p) = rects.finish() {
        pm.stroke_path(&p, &paint(255, 255, 255, false), &stroke, id, None);
    }
    if let Some(p) = rings.finish() {
        pm.stroke_path(&p, &paint(255, 255, 255, true), &stroke, id, None);
    }
    if let Some(p) = dots.finish() {
        pm.fill_path(&p, &paint(255, 255, 255, false), FillRule::Winding, id, None);
    }

    // RGBA (premultiplied, opaque here) -> 0x00RRGGBB
    for (dst, px) in out.iter_mut().zip(pm.data().chunks_exact(4)) {
        *dst = ((px[0] as u32) << 16) | ((px[1] as u32) << 8) | px[2] as u32;
    }

    if text.available() {
        let (bw_px, bh_px) = (pm.width() as usize, pm.height() as usize);
        for (i, cx, cy, bw, bh) in labels {
            let name = &board.components[i].refdes;
            let px = ((bh * 0.45) as u32).clamp(8, 16);
            let tw = text.width(name, px);
            if tw <= bw {
                text.draw_centered(out, bw_px, bh_px, name, cx, cy, px, 0x00FF_FF00);
            }
        }
    }

    Stats { drawn, total: board.components.len() }
}
