// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Flat board model: three parallel arrays (components, pins, nets) and
//! integer indices instead of one object per element. This is what keeps
//! RAM small compared with the Python object model.

pub const NO_NET: u32 = u32::MAX;

use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Top,
    Bottom,
}

impl Layer {
    pub fn as_str(self) -> &'static str {
        match self {
            Layer::Top => "TOP",
            Layer::Bottom => "BOTTOM",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Component {
    pub refdes: String,
    pub device: Arc<str>,
    /// Footprint/shape name as shown in the panels.
    pub shape: Arc<str>,
    /// Centre of the pin extents (file units converted to mils).
    pub x: f64,
    pub y: f64,
    pub layer: Layer,
    /// Range of this component's pins in `Board::pins`.
    pub pin_start: u32,
    pub pin_count: u32,
    /// Axis-aligned bounding box of the pins (or of the part box): min_x,
    /// min_y, max_x, max_y in board coordinates. Used for culling.
    pub bbox: [f64; 4],
    /// Rotation in degrees (pins are already absolute; this is only needed
    /// to rebuild the body outline in the shape's own frame).
    pub rot: f64,
    /// Explicit part box relative to (x, y) before rotation (BRD2); when
    /// `None` the body comes from the pin extents like Python's Shape.bbox().
    pub local_bbox: Option<[f64; 4]>,
    /// Body outline polygon in board coordinates, filled by
    /// `Board::finalize`. `None` = too small, draw as a dot.
    pub poly: Option<[[f64; 2]; 4]>,
    /// Pad pitch used to size pad rings (0 = unknown). Filled by `finalize`.
    pub pad_pitch: f64,
    /// Longest pin name on this part, in chars (sizes the name inside a ring).
    pub max_pin_name_len: u32,
}

#[derive(Clone, Debug)]
pub struct Pin {
    pub name: Arc<str>,
    /// Absolute board coordinates (mils).
    pub x: f64,
    pub y: f64,
    /// Index into `Board::nets`, or `NO_NET`.
    pub net: u32,
    pub comp: u32,
}

/// A stand-alone probe point: a test via or ICT nail that is not part of any
/// component.
#[derive(Clone, Copy, Debug)]
pub struct TestPoint {
    pub x: f64,
    pub y: f64,
    pub layer: Layer,
    /// Index into `Board::nets`, or `NO_NET`.
    pub net: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Board {
    pub components: Vec<Component>,
    pub pins: Vec<Pin>,
    /// Probe points outside every component, filled by `finalize`.
    pub test_points: Vec<TestPoint>,
    /// Probe points as read from the file (x, y, layer, net name); `finalize`
    /// turns them into `test_points` and empties this.
    pub(crate) raw_tests: Vec<(f64, f64, Layer, String)>,
    pub nets: Vec<String>,
    /// Outline segments: x1, y1, x2, y2.
    pub outline: Vec<[f64; 4]>,
    pub warnings: Vec<String>,
    /// File units per mm (mils vs centi-mils), set by `finalize`.
    pub units_per_mm: f64,
    /// Component-centre bounds (min_x, min_y, max_x, max_y) like Python's `bounds`.
    pub bounds: [f64; 4],
    pub comp_index: std::collections::HashMap<String, u32>,
    pub net_index: std::collections::HashMap<String, u32>,
    /// Pin indices of every net.
    pub net_pins: Vec<Vec<u32>>,
}

impl Board {
    pub fn comp_pins(&self, c: &Component) -> &[Pin] {
        let s = c.pin_start as usize;
        &self.pins[s..s + c.pin_count as usize]
    }

    /// Bounding box of everything: min_x, min_y, max_x, max_y.
    pub fn extent(&self) -> Option<[f64; 4]> {
        let mut e: Option<[f64; 4]> = None;
        let mut add = |x: f64, y: f64| {
            e = Some(match e {
                None => [x, y, x, y],
                Some(b) => [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)],
            });
        };
        for c in &self.components {
            add(c.bbox[0], c.bbox[1]);
            add(c.bbox[2], c.bbox[3]);
        }
        for s in &self.outline {
            add(s[0], s[1]);
            add(s[2], s[3]);
        }
        e
    }
}
