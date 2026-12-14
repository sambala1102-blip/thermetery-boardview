// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

use std::path::PathBuf;

fn main() {
    let Some(arg) = std::env::args_os().nth(1) else {
        eprintln!("usage: bv-dump <boardfile>");
        std::process::exit(2);
    };
    let t = std::time::Instant::now();
    match bv_core::load(&PathBuf::from(arg)) {
        Ok(board) => {
            eprintln!("parsed in {:?}", t.elapsed());
            println!("{}", bv_core::dump::to_json(&board));
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}
