// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! World (mils, Y up) <-> screen (pixels, Y down) transform with mirror.

pub const WHEEL_FACTOR: f64 = 1.32; // same as the Python viewer
pub const MIN_ZOOM: f64 = 0.4;
pub const MAX_ZOOM: f64 = 60.0;

#[derive(Clone, Copy, Debug)]
pub struct View {
    /// Pixels per mil.
    pub scale: f64,
    pub ox: f64,
    pub oy: f64,
    pub mirror: bool,
    /// Scale that fits the whole board; zoom limits are relative to it.
    pub fit_scale: f64,
}

impl Default for View {
    fn default() -> Self {
        View { scale: 1.0, ox: 0.0, oy: 0.0, mirror: false, fit_scale: 1.0 }
    }
}

impl View {
    #[inline]
    pub fn to_screen(&self, x: f64, y: f64) -> (f64, f64) {
        let wx = if self.mirror { -x } else { x };
        (wx * self.scale + self.ox, -y * self.scale + self.oy)
    }

    /// Screen rectangle (x0, y0, x1, y1) of a world bounding box.
    #[inline]
    pub fn rect_to_screen(&self, b: [f64; 4]) -> (f64, f64, f64, f64) {
        let (ax, ay) = self.to_screen(b[0], b[1]);
        let (bx, by) = self.to_screen(b[2], b[3]);
        (ax.min(bx), ay.min(by), ax.max(bx), ay.max(by))
    }

    /// Fit `extent` (min_x, min_y, max_x, max_y) into a w*h window.
    pub fn fit(&mut self, extent: [f64; 4], w: f64, h: f64) {
        let bw = (extent[2] - extent[0]).max(1.0);
        let bh = (extent[3] - extent[1]).max(1.0);
        let s = ((w * 0.92) / bw).min((h * 0.92) / bh);
        self.fit_scale = s;
        self.scale = s;
        let cx = (extent[0] + extent[2]) / 2.0;
        let cy = (extent[1] + extent[3]) / 2.0;
        let wx = if self.mirror { -cx } else { cx };
        self.ox = w / 2.0 - wx * s;
        self.oy = h / 2.0 + cy * s;
    }

    /// Zoom by `factor` keeping the world point under (cx, cy) fixed.
    pub fn zoom_at(&mut self, cx: f64, cy: f64, factor: f64) {
        let lo = self.fit_scale * MIN_ZOOM;
        let hi = self.fit_scale * MAX_ZOOM;
        let new = (self.scale * factor).clamp(lo, hi);
        let k = new / self.scale;
        if (k - 1.0).abs() < 1e-12 {
            return;
        }
        self.ox = cx - (cx - self.ox) * k;
        self.oy = cy - (cy - self.oy) * k;
        self.scale = new;
    }

    /// Flip the mirror flag keeping the screen centre fixed.
    pub fn set_mirror(&mut self, mirror: bool, w: f64) {
        if self.mirror != mirror {
            // x -> -x about the screen centre.
            self.ox = w - self.ox;
            self.mirror = mirror;
        }
    }
}
