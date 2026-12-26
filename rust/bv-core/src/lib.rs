// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! Boardview core: flat model + format parsers. No UI, no dependencies.

pub mod allegro;
pub mod asc;
pub mod bdv;
pub mod brd;
pub mod bv;
pub mod mdb;
pub mod gencad;
pub mod dump;
pub mod fz;
pub mod model;
pub mod outline;
pub mod tvw;
mod tvw_compal;

pub use model::{Board, Component, Layer, Pin, NO_NET};

use std::path::Path;

/// Open a boardview file by extension.
pub fn load(path: &Path) -> Result<Board, String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut board = match if path.is_dir() { "asc" } else { ext.as_str() } {
        "bdv" => {
            let data = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
            bdv::parse_bytes(&data, &name)
        }
        "bv" => {
            let data = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
            if bv::is_mdb(&data) {
                bv::parse_bytes(&data, &name)
            } else {
                brd::parse_bytes(&data, &name)
            }
        }
        "brd" | "brd2" | "gr" => {
            let data = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
            if allegro::is_allegro(&data) {
                allegro::parse_bytes(&data, &name)
            } else {
                brd::parse_bytes(&data, &name)
            }
        }
        "cad" => {
            let data = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
            gencad::parse_bytes(&data, &name)
        }
        "fz" => {
            let data = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
            fz::parse_bytes(&data, &name, fz::load_key().as_deref())
        }
        "tvw" => {
            let data = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
            tvw::parse_bytes(&data, &name)
        }
        "asc" => asc::parse_path(path),
        other => Err(format!("{name}: format '.{other}' is not supported yet")),
    }?;
    board.finalize();
    Ok(board)
}
