// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Tiny label renderer: fontdue rasterises glyphs, cached per (char, size),
//! blended straight into the 0x00RRGGBB framebuffer. The font file is read
//! from the Windows font folder at start-up (nothing is embedded).

use fontdue::{Font, FontSettings, Metrics};
use std::collections::HashMap;

pub struct Text {
    font: Option<Font>,
    cache: HashMap<(char, u32), (Metrics, Vec<u8>)>,
}

const FONT_CANDIDATES: &[&str] = &[
    "C:\\Windows\\Fonts\\segoeui.ttf",
    "C:\\Windows\\Fonts\\arial.ttf",
    "C:\\Windows\\Fonts\\tahoma.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

impl Text {
    pub fn new() -> Self {
        let mut font = None;
        for path in FONT_CANDIDATES {
            if let Ok(bytes) = std::fs::read(path) {
                if let Ok(f) = Font::from_bytes(bytes, FontSettings::default()) {
                    font = Some(f);
                    break;
                }
            }
        }
        Text { font, cache: HashMap::new() }
    }

    pub fn available(&self) -> bool {
        self.font.is_some()
    }

    fn glyph(&mut self, c: char, px: u32) -> Option<&(Metrics, Vec<u8>)> {
        let font = self.font.as_ref()?;
        if !self.cache.contains_key(&(c, px)) {
            let g = font.rasterize(c, px as f32);
            if self.cache.len() > 4096 {
                self.cache.clear();
            }
            self.cache.insert((c, px), g);
        }
        self.cache.get(&(c, px))
    }

    pub fn width(&mut self, s: &str, px: u32) -> f32 {
        let mut w = 0.0;
        for c in s.chars() {
            if let Some((m, _)) = self.glyph(c, px) {
                w += m.advance_width;
            }
        }
        w
    }

    /// Draw `s` centred on (cx, cy). `rgb` is 0x00RRGGBB.
    pub fn draw_centered(
        &mut self,
        buf: &mut [u32],
        bw: usize,
        bh: usize,
        s: &str,
        cx: f32,
        cy: f32,
        px: u32,
        rgb: u32,
    ) {
        if self.font.is_none() {
            return;
        }
        let total = self.width(s, px);
        let mut pen = cx - total / 2.0;
        let baseline = cy + px as f32 * 0.35;
        let (cr, cg, cb) = ((rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF);
        for c in s.chars() {
            let Some((m, bitmap)) = self.glyph(c, px) else { continue };
            let gx = (pen + m.xmin as f32).round() as i32;
            let gy = (baseline - m.ymin as f32 - m.height as f32).round() as i32;
            for row in 0..m.height {
                let y = gy + row as i32;
                if y < 0 || y >= bh as i32 {
                    continue;
                }
                for col in 0..m.width {
                    let x = gx + col as i32;
                    if x < 0 || x >= bw as i32 {
                        continue;
                    }
                    let a = bitmap[row * m.width + col] as u32;
                    if a == 0 {
                        continue;
                    }
                    let dst = &mut buf[y as usize * bw + x as usize];
                    let (dr, dg, db) = ((*dst >> 16) & 0xFF, (*dst >> 8) & 0xFF, *dst & 0xFF);
                    let r = (cr * a + dr * (255 - a)) / 255;
                    let g = (cg * a + dg * (255 - a)) / 255;
                    let b = (cb * a + db * (255 - a)) / 255;
                    *dst = (r << 16) | (g << 8) | b;
                }
            }
            pen += m.advance_width;
        }
    }
}
