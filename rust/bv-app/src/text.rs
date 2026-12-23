// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Text rendering: ab_glyph rasterises glyphs (cached per style/char/size)
//! and they are blended straight into a tiny-skia pixmap. Fonts are read
//! from the Windows font folder at start-up; nothing is embedded.

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use std::cell::OnceCell;
use std::collections::HashMap;
use tiny_skia::PixmapMut;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Style {
    Regular,
    Bold,
    Mono,
    MonoBold,
    Italic,
}

const REGULAR: &[&str] = &[
    "C:\\Windows\\Fonts\\segoeui.ttf",
    "C:\\Windows\\Fonts\\arial.ttf",
    "C:\\Windows\\Fonts\\tahoma.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

// Only the file bytes are kept: ab_glyph reads a glyph's outline when it is
// first drawn, so thousands of unused characters cost nothing.
fn load(paths: &[&str]) -> Option<FontVec> {
    paths.iter().find_map(|p| FontVec::try_from_vec(std::fs::read(p).ok()?).ok())
}

/// ab_glyph sizes by line height; the UI sizes by em, like CSS.
fn scale(f: &FontVec, px: f32) -> PxScale {
    PxScale::from(px * f.height_unscaled() / f.units_per_em().unwrap_or(2048.0))
}

/// A rasterised glyph. `top` is the y offset of the first row from the
/// baseline (negative above it).
#[derive(Clone, Copy)]
struct Metrics {
    xmin: i32,
    top: i32,
    width: usize,
    height: usize,
    advance_width: f32,
}

fn rasterize(f: &FontVec, c: char, px: f32) -> (Metrics, Vec<u8>) {
    let sc = scale(f, px);
    let id = f.glyph_id(c);
    let mut m = Metrics { xmin: 0, top: 0, width: 0, height: 0, advance_width: f.as_scaled(sc).h_advance(id) };
    let mut bitmap = Vec::new();
    if let Some(o) = f.outline_glyph(id.with_scale(sc)) {
        let b = o.px_bounds();
        (m.xmin, m.top) = (b.min.x as i32, b.min.y as i32);
        (m.width, m.height) = (b.width() as usize, b.height() as usize);
        bitmap = vec![0u8; m.width * m.height];
        o.draw(|x, y, cov| {
            if let Some(v) = bitmap.get_mut(y as usize * m.width + x as usize) {
                *v = (cov.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        });
    }
    (m, bitmap)
}

/// One single font (Segoe UI regular) serves every style. "Bold" is made by
/// drawing the glyph a second time one pixel to the right, so no second font
/// file ever has to be parsed (each one costs several MB of RAM).
pub struct Fonts {
    regular: OnceCell<Option<FontVec>>,
    cache: HashMap<(char, u32), (Metrics, Vec<u8>)>,
}

fn is_bold(st: Style) -> bool {
    matches!(st, Style::Bold | Style::MonoBold)
}

/// Pixel offset of the second pass that fakes bold.
fn bold_off(px: u32) -> f32 {
    if px >= 28 { 2.0 } else { 1.0 }
}

impl Fonts {
    pub fn new() -> Self {
        Fonts { regular: OnceCell::new(), cache: HashMap::new() }
    }

    fn regular(&self) -> Option<&FontVec> {
        self.regular.get_or_init(|| load(REGULAR)).as_ref()
    }

    pub fn available(&self) -> bool {
        self.regular().is_some()
    }

    fn font(&self, _st: Style) -> Option<&FontVec> {
        self.regular()
    }

    fn glyph(&mut self, c: char, px: u32) -> Option<&(Metrics, Vec<u8>)> {
        if !self.cache.contains_key(&(c, px)) {
            let g = rasterize(self.regular()?, c, px as f32);
            if self.cache.len() > 8192 {
                self.cache.clear();
            }
            self.cache.insert((c, px), g);
        }
        self.cache.get(&(c, px))
    }

    pub fn width(&mut self, s: &str, px: f32, st: Style) -> f32 {
        let px = px.round().max(1.0) as u32;
        let mut w = 0.0;
        let extra = if is_bold(st) { bold_off(px) } else { 0.0 };
        for c in s.chars() {
            if let Some((m, _)) = self.glyph(c, px) {
                w += m.advance_width + extra;
            }
        }
        w
    }

    /// (ascent, descent) in px; descent is positive.
    pub fn ascent_descent(&self, px: f32, st: Style) -> (f32, f32) {
        match self.font(st) {
            Some(f) => {
                let s = f.as_scaled(scale(f, px.round().max(1.0)));
                (s.ascent(), -s.descent())
            }
            None => (px * 0.9, px * 0.25),
        }
    }

    /// Line height in px.
    pub fn line_height(&self, px: f32, st: Style) -> f32 {
        let (a, d) = self.ascent_descent(px, st);
        (a + d).ceil()
    }

    /// Shorten `s` with an ellipsis so it is at most `max_w` px wide.
    pub fn ellipsize(&mut self, s: &str, px: f32, st: Style, max_w: f32) -> String {
        if max_w <= 0.0 {
            return String::new();
        }
        if self.width(s, px, st) <= max_w {
            return s.to_string();
        }
        let chars: Vec<char> = s.chars().collect();
        let mut lo = 0usize;
        let mut hi = chars.len();
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            let cand: String = chars[..mid].iter().collect::<String>().trim_end().to_string() + "…";
            if self.width(&cand, px, st) <= max_w {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        if lo == 0 {
            return String::new();
        }
        chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
    }

    /// Draw `s` with its left edge at `x` and baseline at `baseline`.
    pub fn draw(&mut self, pm: &mut PixmapMut, s: &str, x: f32, baseline: f32, px: f32, rgb: u32, st: Style) {
        self.draw_inner(pm, s, x, baseline, px, rgb, st, None, 0.0, 0.0);
    }

    /// Draw `s` centred on (cx, cy) (vertically by ascent/descent like Skia
    /// code in the Python viewer). `rotated` reads bottom-to-top.
    pub fn draw_centered(&mut self, pm: &mut PixmapMut, s: &str, cx: f32, cy: f32, px: f32, rgb: u32, st: Style, rotated: bool) {
        let angle = if rotated { -std::f32::consts::FRAC_PI_2 } else { 0.0 };
        self.draw_centered_angle(pm, s, cx, cy, px, rgb, st, angle);
    }

    /// Like `draw_centered`, the text running along `angle` radians
    /// (screen space, y down; 0 = left to right, -pi/2 = bottom to top).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_centered_angle(&mut self, pm: &mut PixmapMut, s: &str, cx: f32, cy: f32, px: f32, rgb: u32, st: Style, angle: f32) {
        let w = self.width(s, px, st);
        let (a, d) = self.ascent_descent(px, st);
        if angle.abs() > 1e-4 {
            // Local frame: text runs along +lx, baseline offset ly from centre.
            let lx0 = -w / 2.0;
            let ly_base = (a - d) / 2.0;
            self.draw_inner(pm, s, lx0, ly_base, px, rgb, st, Some((angle.sin(), angle.cos())), cx, cy);
        } else {
            self.draw_inner(pm, s, cx - w / 2.0, cy + (a - d) / 2.0, px, rgb, st, None, 0.0, 0.0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_inner(
        &mut self,
        pm: &mut PixmapMut,
        s: &str,
        x: f32,
        baseline: f32,
        px: f32,
        rgb: u32,
        st: Style,
        ang: Option<(f32, f32)>,
        cx: f32,
        cy: f32,
    ) {
        let pxi = px.round().max(1.0) as u32;
        let (pw, ph) = (pm.width() as i32, pm.height() as i32);
        let (cr, cg, cb) = ((rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF);
        let mut pen = x;
        let bold = is_bold(st);
        let off = if bold { bold_off(pxi) } else { 0.0 };
        let data = pm.data_mut();
        for c in s.chars() {
            let Some((m, bitmap)) = self.glyph(c, pxi) else { continue };
            let m = *m;
            let gy0 = baseline + m.top as f32;
            for pass in 0..(if bold { 2 } else { 1 }) {
                let gx0 = pen + m.xmin as f32 + pass as f32 * off;
                for row in 0..m.height {
                    for col in 0..m.width {
                        let a = bitmap[row * m.width + col] as u32;
                        if a == 0 {
                            continue;
                        }
                        let lx = gx0 + col as f32;
                        let ly = gy0 + row as f32;
                        let (sx, sy) = match ang {
                            Some((sn, cs)) => (cx + lx * cs - ly * sn, cy + lx * sn + ly * cs),
                            None => (lx, ly),
                        };
                        let (sx, sy) = (sx.round() as i32, sy.round() as i32);
                        if sx < 0 || sy < 0 || sx >= pw || sy >= ph {
                            continue;
                        }
                        let i = ((sy * pw + sx) * 4) as usize;
                        let (dr, dg, db) = (data[i] as u32, data[i + 1] as u32, data[i + 2] as u32);
                        data[i] = ((cr * a + dr * (255 - a)) / 255) as u8;
                        data[i + 1] = ((cg * a + dg * (255 - a)) / 255) as u8;
                        data[i + 2] = ((cb * a + db * (255 - a)) / 255) as u8;
                        data[i + 3] = 255;
                    }
                }
            }
            pen += m.advance_width + off;
        }
    }
}
