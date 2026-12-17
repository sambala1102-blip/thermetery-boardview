// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Text rendering: fontdue rasterises glyphs (cached per style/char/size)
//! and they are blended straight into a tiny-skia pixmap. Fonts are read
//! from the Windows font folder at start-up; nothing is embedded.

use fontdue::{Font, FontSettings, Metrics};
use std::cell::OnceCell;
use std::collections::HashMap;
use tiny_skia::Pixmap;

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
const BOLD: &[&str] = &[
    "C:\\Windows\\Fonts\\segoeuib.ttf",
    "C:\\Windows\\Fonts\\arialbd.ttf",
    "C:\\Windows\\Fonts\\tahomabd.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
];
const MONO: &[&str] = &[
    "C:\\Windows\\Fonts\\consola.ttf",
    "C:\\Windows\\Fonts\\cour.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
];
const MONO_BOLD: &[&str] = &[
    "C:\\Windows\\Fonts\\consolab.ttf",
    "C:\\Windows\\Fonts\\courbd.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf",
];

fn load(paths: &[&str]) -> Option<Font> {
    for p in paths {
        if let Ok(bytes) = std::fs::read(p) {
            // fontdue keeps every glyph outline in memory; skipping the
            // substitution tables trims a little more.
            let settings = FontSettings { load_substitutions: false, ..FontSettings::default() };
            if let Ok(f) = Font::from_bytes(bytes, settings) {
                return Some(f);
            }
        }
    }
    None
}

/// Fonts are loaded lazily, one file per style, the first time the style is
/// drawn (each parsed font costs several MB of RAM). Italic is not used by
/// the UI and maps to Regular.
pub struct Fonts {
    regular: OnceCell<Option<Font>>,
    bold: OnceCell<Option<Font>>,
    mono: OnceCell<Option<Font>>,
    mono_bold: OnceCell<Option<Font>>,
    cache: HashMap<(Style, char, u32), (Metrics, Vec<u8>)>,
}

impl Fonts {
    pub fn new() -> Self {
        Fonts {
            regular: OnceCell::new(),
            bold: OnceCell::new(),
            mono: OnceCell::new(),
            mono_bold: OnceCell::new(),
            cache: HashMap::new(),
        }
    }

    fn regular(&self) -> Option<&Font> {
        self.regular.get_or_init(|| load(REGULAR)).as_ref()
    }

    pub fn available(&self) -> bool {
        self.regular().is_some()
    }

    fn font(&self, st: Style) -> Option<&Font> {
        match st {
            Style::Regular | Style::Italic => self.regular(),
            Style::Bold => self.bold.get_or_init(|| load(BOLD)).as_ref().or_else(|| self.regular()),
            Style::Mono => self.mono.get_or_init(|| load(MONO)).as_ref().or_else(|| self.regular()),
            Style::MonoBold => self
                .mono_bold
                .get_or_init(|| load(MONO_BOLD))
                .as_ref()
                .or_else(|| self.font(Style::Mono)),
        }
    }

    fn glyph(&mut self, st: Style, c: char, px: u32) -> Option<&(Metrics, Vec<u8>)> {
        if !self.cache.contains_key(&(st, c, px)) {
            let g = self.font(st)?.rasterize(c, px as f32);
            if self.cache.len() > 8192 {
                self.cache.clear();
            }
            self.cache.insert((st, c, px), g);
        }
        self.cache.get(&(st, c, px))
    }

    pub fn width(&mut self, s: &str, px: f32, st: Style) -> f32 {
        let px = px.round().max(1.0) as u32;
        let mut w = 0.0;
        for c in s.chars() {
            if let Some((m, _)) = self.glyph(st, c, px) {
                w += m.advance_width;
            }
        }
        w
    }

    /// (ascent, descent) in px; descent is positive.
    pub fn ascent_descent(&self, px: f32, st: Style) -> (f32, f32) {
        match self.font(st).and_then(|f| f.horizontal_line_metrics(px.round().max(1.0))) {
            Some(m) => (m.ascent, -m.descent),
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
    pub fn draw(&mut self, pm: &mut Pixmap, s: &str, x: f32, baseline: f32, px: f32, rgb: u32, st: Style) {
        self.draw_inner(pm, s, x, baseline, px, rgb, st, false, 0.0, 0.0);
    }

    /// Draw `s` centred on (cx, cy) (vertically by ascent/descent like Skia
    /// code in the Python viewer). `rotated` reads bottom-to-top.
    pub fn draw_centered(&mut self, pm: &mut Pixmap, s: &str, cx: f32, cy: f32, px: f32, rgb: u32, st: Style, rotated: bool) {
        let w = self.width(s, px, st);
        let (a, d) = self.ascent_descent(px, st);
        if rotated {
            // Local frame: text runs along +lx, baseline offset ly from centre.
            let lx0 = -w / 2.0;
            let ly_base = (a - d) / 2.0;
            self.draw_inner(pm, s, lx0, ly_base, px, rgb, st, true, cx, cy);
        } else {
            self.draw_inner(pm, s, cx - w / 2.0, cy + (a - d) / 2.0, px, rgb, st, false, 0.0, 0.0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_inner(
        &mut self,
        pm: &mut Pixmap,
        s: &str,
        x: f32,
        baseline: f32,
        px: f32,
        rgb: u32,
        st: Style,
        rotated: bool,
        cx: f32,
        cy: f32,
    ) {
        let pxi = px.round().max(1.0) as u32;
        let (pw, ph) = (pm.width() as i32, pm.height() as i32);
        let (cr, cg, cb) = ((rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF);
        let mut pen = x;
        let data = pm.data_mut();
        for c in s.chars() {
            let Some((m, bitmap)) = self.glyph(st, c, pxi) else { continue };
            let m = *m;
            let gx0 = pen + m.xmin as f32;
            let gy0 = baseline - m.ymin as f32 - m.height as f32;
            for row in 0..m.height {
                for col in 0..m.width {
                    let a = bitmap[row * m.width + col] as u32;
                    if a == 0 {
                        continue;
                    }
                    let lx = gx0 + col as f32;
                    let ly = gy0 + row as f32;
                    let (sx, sy) = if rotated {
                        (cx + ly, cy - lx)
                    } else {
                        (lx, ly)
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
            pen += m.advance_width;
        }
    }
}
