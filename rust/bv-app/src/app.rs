// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! The window contents: tab strip, toolbar, board canvas, Component/Net
//! info panels, status bar, Recent Files page. Everything is drawn by hand
//! on one pixmap (immediate mode) and hit-tested against the list of
//! clickable rectangles produced by the last draw. This mirrors the Tk UI
//! in `src/viewer.py`, `src/ui_panels.py` and `src/tab_bar.py`.

use crate::canvas::{BoardView, ClickResult, MAX_ZOOM, TIP_RULE, WHEEL_FACTOR};
use crate::clip;
use crate::gfx;
use crate::text::{Fonts, Style};
use bv_core::{Layer, NO_NET};
use std::sync::Arc;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tiny_skia::PixmapMut;

pub const BUILD: &str = match option_env!("BV_BUILD") {
    Some(b) => b,
    None => "dev",
};

// ---- palette (tab_bar.py / Windows "vista" look) ------------------------
const BAR_BG: u32 = 0xD6D9DE;
const TAB_BG: u32 = 0xE6E8EC;
const TAB_HOVER_BG: u32 = 0xF0F1F4;
const TAB_SEL_BG: u32 = 0xFFFFFF;
const ACCENT: u32 = 0xD9A400;
const BORDER: u32 = 0xB4B8BF;
const TEXT: u32 = 0x202124;
const TEXT_DIM: u32 = 0x4A4D52;
const CLOSE_FG: u32 = 0x5F6368;
const CLOSE_HOVER_BG: u32 = 0xCFD2D8;
const CLOSE_HOVER_FG: u32 = 0xB42318;
const FACE: u32 = 0xF0F0F0;
const BTN_BG: u32 = 0xE1E1E1;
const BTN_BORDER: u32 = 0xADADAD;
const BTN_HOVER_BG: u32 = 0xE5F1FB;
const BTN_HOVER_BORDER: u32 = 0x0078D7;
const BTN_ON_BG: u32 = 0xCCE4F7;
const ENTRY_BORDER: u32 = 0x7A7A7A;

const TAB_H: f32 = 30.0;
const TOOLBAR_H: f32 = 36.0;
const STATUS_H: f32 = 22.0;
const SASH_W: f32 = 5.0;
const ROW_H: f32 = 18.0;
const PANEL_ROW_H: f32 = 22.0;
const POPUP_H: f32 = 180.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Tab(usize),
    TabList,
    Close(usize),
    CompEntry,
    NetEntry,
    CompDrop,
    NetDrop,
    PopupItem(usize),
    Mirror,
    RotL,
    RotR,
    Reset,
    Tooltip,
    Pads,
    Tests,
    Lines,
    Line1,
    Top,
    Bottom,
    InfoTab(u8),
    CompRow(usize), // row index in the displayed (sorted) list
    NetRow(usize),
    Sort(u8, u8), // panel, column
    HeadSel(u8),  // click on the part / net title text
    Canvas,
    Sash,
    Browse,
    Recent(usize),
    Thumb(u8),
    Track(u8),
    PopupArea,
    CtxCopy,
    CtxPaste,
    CtxArea,
}

#[derive(Clone, Copy)]
struct Hit {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    act: Act,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum NamedK {
    Enter,
    Escape,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Tab,
    PageUp,
    PageDown,
    Space,
}

#[derive(Default, Clone)]
struct Entry {
    text: String,
    cur: usize, // caret position in chars
    anchor: Option<usize>, // selection runs between anchor and cur
}

impl Entry {
    fn set(&mut self, s: &str) {
        self.text = s.to_string();
        self.cur = self.text.chars().count();
        self.anchor = None;
    }
    fn selected_text(&self) -> String {
        match self.sel_range() {
            Some((a, b)) => self.text.chars().skip(a).take(b - a).collect(),
            None => String::new(),
        }
    }
    fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cur = self.text.chars().count();
    }
    fn sel_range(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        if a == self.cur {
            None
        } else {
            Some((a.min(self.cur), a.max(self.cur)))
        }
    }
    /// Remove the selected text; true if something was removed.
    fn delete_sel(&mut self) -> bool {
        let Some((a, b)) = self.sel_range() else {
            self.anchor = None;
            return false;
        };
        let (b0, b1) = (self.byte(a), self.byte(b));
        self.text.replace_range(b0..b1, "");
        self.cur = a;
        self.anchor = None;
        true
    }
    fn byte(&self, ci: usize) -> usize {
        self.text.char_indices().nth(ci).map(|(i, _)| i).unwrap_or(self.text.len())
    }
    fn insert(&mut self, s: &str) {
        self.delete_sel();
        let b = self.byte(self.cur);
        self.text.insert_str(b, s);
        self.cur += s.chars().count();
    }
    fn backspace(&mut self) {
        if self.delete_sel() {
            return;
        }
        if self.cur > 0 {
            let b0 = self.byte(self.cur - 1);
            let b1 = self.byte(self.cur);
            self.text.replace_range(b0..b1, "");
            self.cur -= 1;
        }
    }
    fn delete(&mut self) {
        if self.delete_sel() {
            return;
        }
        if self.cur < self.text.chars().count() {
            let b0 = self.byte(self.cur);
            let b1 = self.byte(self.cur + 1);
            self.text.replace_range(b0..b1, "");
        }
    }
}

struct Popup {
    which: u8, // 0 component, 1 net, 2 list of tabs
    items: Vec<String>,
    sel: Option<usize>,
    x: f32,
    y: f32,
    w: f32,
    scroll: f32,
}

struct NetRow {
    refdes: String,
    pin: Arc<str>, // shared with the board
    layer: char,
    device: Arc<str>,
    pin_idx: usize,
}

struct CompRow {
    pin: Arc<str>,
    net: String,
    pin_idx: usize,
}

struct Drag {
    sx: f64,
    sy: f64,
    pan_x: f64,
    pan_y: f64,
    moved: bool,
}

struct BoardTab {
    view: BoardView,
    name: String,
    path: PathBuf,
    comp: Entry,
    net: Entry,
    comp_names: Vec<String>,
    net_names: Vec<String>,
    info_tab: u8,
    comp_ref: String,
    comp_desc: String,
    comp_shape: String,
    sel_rows: Option<(u8, usize, usize)>, // text selection in a panel: panel, first row, last row
    head_sel: Option<u8>,                 // selected title text: 0 refdes, 1 net name, 2 description
    comp_sort: (u8, bool), // column, ascending
    net_sort: (u8, bool),
    comp_rows: Vec<CompRow>,
    net_title: String,
    net_rows: Vec<NetRow>,
    panels_key: (Option<usize>, Option<usize>, Option<usize>),
    scroll: [f32; 2],
    pads: bool,
    tests: bool,
    drag: Option<Drag>,
    hover: Option<(usize, usize)>,
    tip_shown: bool, // the last frame had a tooltip
    mouse: (f64, f64),
    last_canvas: (f32, f32, f32, f32),
}

struct Home {
    rows: Vec<(PathBuf, bool)>,
    sel: usize,
    scroll: f32,
    last_click: Option<(usize, Instant)>,
}

enum Tab {
    Home(Home),
    Board(Box<BoardTab>),
}

pub struct App {
    fonts: Fonts,
    tabs: Vec<Tab>,
    cur: usize,
    hits: Vec<Hit>,
    s: f64,
    w: f32,
    h: f32,
    mouse: (f32, f32),
    focus: Option<u8>,
    popup: Option<Popup>,
    panel_w: f64,
    /// Horizontal padding of the buttons being drawn (tighter on narrow windows).
    btn_pad: f32,
    sash_drag: Option<(f64, f64)>,
    thumb: Option<(u8, f32)>,
    thumbs: [Option<[f32; 6]>; 3], // x, y, h, track_y, track_h, (content-view)
    pub notice: String,
    pub quit: bool,
    recent: Vec<String>,
    scroll_misc: [f32; 2], // popup, home
    last_entry_click: Option<(u8, Instant)>,
    row_drag: Option<u8>,
    tab_rects: Vec<(f32, f32)>,     // x, width of every tab as last drawn
    tab_scroll: f32,                // how far the scrolling tabs are shifted left
    tab_seen: (usize, usize),       // (current tab, tab count) the strip was last fitted to
    /// Areas of the last frame whose look depends on the pointer being inside.
    hot: std::cell::RefCell<Vec<[f32; 4]>>,
    ctx_menu: Option<(u8, f32, f32)>, // right-click menu of an entry box: which, x, y
    tab_drag: Option<(usize, f32, f32, bool)>, // tab index, grab offset in the tab, press x, moved
}

fn recent_file() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            return d.join("recent-rs.txt");
        }
    }
    PathBuf::from("recent-rs.txt")
}

fn load_recent() -> Vec<String> {
    std::fs::read_to_string(recent_file())
        .map(|t| t.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).take(10).collect())
        .unwrap_or_default()
}

fn pin_sort_key(p: &str) -> (u8, String, i64, String, String) {
    if let Ok(n) = p.trim().parse::<i64>() {
        return (0, String::new(), n, String::new(), String::new());
    }
    let up = p.to_uppercase();
    let a: String = up.chars().take_while(|c| c.is_ascii_uppercase()).collect();
    let rest = &up[a.len()..];
    let d: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let suf = &rest[d.len()..];
    if !a.is_empty() && !d.is_empty() && suf.chars().all(|c| c.is_ascii_uppercase()) {
        if let Ok(n) = d.parse::<i64>() {
            return (1, a, n, suf.to_string(), String::new());
        }
    }
    (2, String::new(), 0, String::new(), p.to_string())
}

fn inside(x: f32, y: f32, h: &Hit) -> bool {
    x >= h.x && x < h.x + h.w && y >= h.y && y < h.y + h.h
}

fn text_mid(fonts: &mut Fonts, pm: &mut PixmapMut, s: &str, x: f32, cy: f32, px: f32, rgb: u32, st: Style) {
    let (a, d) = fonts.ascent_descent(px, st);
    fonts.draw(pm, s, x, (cy + (a - d) / 2.0).round(), px, rgb, st);
}

/// Greedy word wrap into at most `max_lines` lines (last one ellipsized).
fn wrap_text(fonts: &mut Fonts, text: &str, px: f32, max_w: f32, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let cand = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
        if fonts.width(&cand, px, Style::Regular) <= max_w || cur.is_empty() {
            cur = cand;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur = word.to_string();
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        let last = lines.pop().unwrap_or_default();
        lines.push(format!("{last} \u{2026}"));
    }
    lines.into_iter().map(|l| fonts.ellipsize(&l, px, Style::Regular, max_w)).collect()
}

fn text_right(fonts: &mut Fonts, pm: &mut PixmapMut, s: &str, xr: f32, cy: f32, px: f32, rgb: u32, st: Style) {
    let w = fonts.width(s, px, st);
    text_mid(fonts, pm, s, xr - w, cy, px, rgb, st);
}

fn candidates(names: &[String], q: &str) -> Vec<String> {
    if q.is_empty() {
        return names.to_vec();
    }
    let ql = q.to_lowercase();
    let mut pre: Vec<String> = Vec::new();
    let mut sub: Vec<String> = Vec::new();
    for n in names {
        let nl = n.to_lowercase();
        if nl.starts_with(&ql) {
            pre.push(n.clone());
        } else if nl.contains(&ql) {
            sub.push(n.clone());
        }
    }
    pre.sort();
    sub.sort();
    pre.extend(sub);
    pre.truncate(200);
    pre
}

impl BoardTab {
    fn new(view: BoardView, path: PathBuf) -> Self {
        let mut comp_names: Vec<String> = view.board.components.iter().map(|c| c.refdes.clone()).collect();
        comp_names.sort();
        comp_names.dedup();
        let mut net_names: Vec<String> = view.board.nets.iter().filter(|n| !n.is_empty()).cloned().collect();
        net_names.sort();
        net_names.dedup();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut view = view;
        view.show_all_pins = true;
        BoardTab {
            view,
            name,
            path,
            comp: Entry::default(),
            net: Entry::default(),
            comp_names,
            net_names,
            info_tab: 0,
            comp_ref: String::new(),
            comp_desc: String::new(),
            comp_shape: String::new(),
            sel_rows: None,
            head_sel: None,
            comp_sort: (0, true),
            net_sort: (1, true),
            comp_rows: Vec::new(),
            net_title: String::new(),
            net_rows: Vec::new(),
            panels_key: (None, None, None),
            scroll: [0.0, 0.0],
            pads: true,
            tests: false,
            drag: None,
            hover: None,
            tip_shown: false,
            mouse: (0.0, 0.0),
            last_canvas: (0.0, 0.0, 1.0, 1.0),
        }
    }

    fn find_comp(&self, text: &str) -> Option<usize> {
        let t = text.trim();
        if t.is_empty() {
            return None;
        }
        if let Some(&i) = self.view.board.comp_index.get(t) {
            return Some(i as usize);
        }
        let tl = t.to_lowercase();
        self.view.board.components.iter().position(|c| c.refdes.to_lowercase() == tl)
    }

    fn find_net(&self, text: &str) -> Option<usize> {
        let t = text.trim();
        if t.is_empty() {
            return None;
        }
        if let Some(&i) = self.view.board.net_index.get(t) {
            return Some(i as usize);
        }
        let tl = t.to_lowercase();
        self.view.board.nets.iter().position(|n| n.to_lowercase() == tl)
    }

    /// Rebuild the panel row lists when the selection changed.
    fn sync_panels(&mut self) {
        let key = (self.view.sel_comp, self.view.sel_net, Some(self.view.board.components.len()));
        if key == self.panels_key {
            return;
        }
        let old = self.panels_key;
        self.panels_key = key;
        if old.0 != key.0 {
            self.scroll[0] = 0.0;
            self.rebuild_comp();
        }
        if old.1 != key.1 {
            self.scroll[1] = 0.0;
            self.rebuild_net();
        }
    }

    fn rebuild_comp(&mut self) {
        self.comp_ref.clear();
        self.comp_desc.clear();
        self.comp_shape.clear();
        self.comp_rows.clear();
        if matches!(self.sel_rows, Some((0, _, _))) {
            self.sel_rows = None;
        }
        self.head_sel = None;
        let Some(ci) = self.view.sel_comp else { return };
        let b = &self.view.board;
        let c = &b.components[ci];
        self.comp_ref = c.refdes.clone();
        self.comp_desc = c.device.to_string();
        // .cad: the description is the part line, the shape adds nothing
        let is_cad = self.path.extension().map_or(false, |e| e.eq_ignore_ascii_case("cad"));
        self.comp_shape = if is_cad && !c.device.is_empty() { String::new() } else { c.shape.to_string() };
        let pins = b.comp_pins(c);
        let rows: Vec<CompRow> = pins
            .iter()
            .enumerate()
            .map(|(k, p)| {
                let net = if p.net == NO_NET { "NC".to_string() } else { b.nets[p.net as usize].clone() };
                CompRow { pin: p.name.clone(), net, pin_idx: c.pin_start as usize + k }
            })
            .collect();
        self.comp_rows = rows;
        self.sort_comp();
    }

    fn sort_comp(&mut self) {
        let (col, asc) = self.comp_sort;
        self.comp_rows.sort_by(|a, b| {
            let o = if col == 0 {
                pin_sort_key(&a.pin).cmp(&pin_sort_key(&b.pin))
            } else {
                (a.net.to_lowercase(), pin_sort_key(&a.pin)).cmp(&(b.net.to_lowercase(), pin_sort_key(&b.pin)))
            };
            if asc { o } else { o.reverse() }
        });
    }

    fn rebuild_net(&mut self) {
        self.net_rows.clear();
        self.net_title.clear();
        if matches!(self.sel_rows, Some((1, _, _))) {
            self.sel_rows = None;
        }
        if self.head_sel == Some(1) {
            self.head_sel = None;
        }
        let Some(n) = self.view.sel_net else { return };
        let b = &self.view.board;
        self.net_title = b.nets[n].clone();
        let mut rows = Vec::new();
        for &pi in &b.net_pins[n] {
            let p = &b.pins[pi as usize];
            let c = &b.components[p.comp as usize];
            rows.push(NetRow {
                refdes: c.refdes.clone(),
                pin: p.name.clone(),
                layer: if c.layer == Layer::Top { 'T' } else { 'B' },
                device: c.device.clone(),
                pin_idx: pi as usize,
            });
        }
        self.net_rows = rows;
        self.sort_net();
    }

    fn sort_net(&mut self) {
        let (col, asc) = self.net_sort;
        self.net_rows.sort_by(|a, b| {
            let o = match col {
                0 => a.layer.cmp(&b.layer).then_with(|| (a.refdes.as_str(), pin_sort_key(&a.pin)).cmp(&(b.refdes.as_str(), pin_sort_key(&b.pin)))),
                2 => (pin_sort_key(&a.pin), a.refdes.as_str()).cmp(&(pin_sort_key(&b.pin), b.refdes.as_str())),
                3 => a.device.to_lowercase().cmp(&b.device.to_lowercase()).then_with(|| a.refdes.cmp(&b.refdes)),
                _ => (a.refdes.as_str(), pin_sort_key(&a.pin)).cmp(&(b.refdes.as_str(), pin_sort_key(&b.pin))),
            };
            if asc { o } else { o.reverse() }
        });
    }

    /// Mirror the selected pin's net into the Net box and highlight.
    fn sync_net_from_pin(&mut self, pi: usize) {
        let net = self.view.board.pins[pi].net;
        if net == NO_NET {
            self.view.set_net(None);
            self.net.set("");
        } else {
            let n = net as usize;
            self.view.set_net(Some(n));
            let name = self.view.board.nets[n].clone();
            self.net.set(&name);
            self.rebuild_net_now();
            // scroll the net list so the pin's row is visible
            if let Some(r) = self.net_rows.iter().position(|r| r.pin_idx == pi) {
                self.scroll[1] = (r as f32 * PANEL_ROW_H - 60.0).max(0.0);
            }
        }
    }

    /// Text to put on the clipboard for the selection in the Part / Net lists.
    fn panel_copy_text(&self) -> Option<String> {
        match self.head_sel {
            Some(0) if !self.comp_ref.is_empty() => return Some(self.comp_ref.clone()),
            Some(2) if !self.comp_desc.is_empty() || !self.comp_shape.is_empty() => {
                let v: Vec<&str> = [self.comp_shape.as_str(), self.comp_desc.as_str()].into_iter().filter(|t| !t.is_empty()).collect();
                return Some(v.join("\n"));
            }
            Some(1) if !self.net_title.is_empty() => return Some(self.net_title.clone()),
            _ => {}
        }
        let panel = self.info_tab;
        let row = |p: u8, i: usize| -> Option<String> {
            if p == 0 {
                self.comp_rows.get(i).map(|r| format!("{}\t{}", r.pin, r.net))
            } else {
                self.net_rows.get(i).map(|r| format!("{}\t{}\t{}\t{}", r.layer, r.refdes, r.pin, r.device))
            }
        };
        if let Some((p, a, c)) = self.sel_rows {
            let lines: Vec<String> = (a.min(c)..=a.max(c)).filter_map(|i| row(p, i)).collect();
            if !lines.is_empty() {
                return Some(lines.join("\n"));
            }
        }
        let pin = self.view.sel_pin?;
        let idx = if panel == 0 {
            self.comp_rows.iter().position(|r| r.pin_idx == pin)
        } else {
            self.net_rows.iter().position(|r| r.pin_idx == pin)
        }?;
        row(panel, idx)
    }

    fn rebuild_net_now(&mut self) {
        self.panels_key.1 = self.view.sel_net;
        self.rebuild_net();
    }
}

impl App {
    pub fn new(initial: Option<PathBuf>) -> Self {
        let mut app = App {
            fonts: Fonts::new(),
            tabs: vec![Tab::Home(Home { rows: Vec::new(), sel: 0, scroll: 0.0, last_click: None })],
            cur: 0,
            hits: Vec::new(),
            s: 1.0,
            w: 1280.0,
            h: 800.0,
            mouse: (-1.0, -1.0),
            focus: None,
            popup: None,
            panel_w: 135.0,
            btn_pad: 20.0,
            sash_drag: None,
            thumb: None,
            thumbs: [None; 3],
            notice: String::new(),
            quit: false,
            recent: load_recent(),
            scroll_misc: [0.0, 0.0],
            last_entry_click: None,
            row_drag: None,
            tab_rects: Vec::new(),
            tab_scroll: 0.0,
            tab_seen: (usize::MAX, 0),
            hot: Default::default(),
            ctx_menu: None,
            tab_drag: None,
        };
        app.refresh_home();
        if let Some(p) = initial {
            app.open_path(p);
        }
        app
    }

    pub fn resize(&mut self, w: u32, h: u32, scale: f64) {
        self.w = w as f32;
        self.h = h as f32;
        self.s = scale.max(0.5);
    }

    pub fn title(&self) -> String {
        match &self.tabs[self.cur] {
            Tab::Home(_) => format!("Thermetery Boardview [{BUILD}] - Recent Files"),
            Tab::Board(b) => format!("Thermetery Boardview [{BUILD}] - {}", b.path.display()),
        }
    }

    fn refresh_home(&mut self) {
        let rows: Vec<(PathBuf, bool)> = self
            .recent
            .iter()
            .map(|r| {
                let p = PathBuf::from(r);
                let e = p.is_file() || p.is_dir();
                (p, e)
            })
            .collect();
        if let Some(Tab::Home(h)) = self.tabs.get_mut(0) {
            h.sel = rows.iter().position(|r| r.1).unwrap_or(0);
            h.rows = rows;
        }
    }

    fn remember(&mut self, p: &Path) {
        let s = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let mut s = s.to_string_lossy().into_owned();
        if let Some(r) = s.strip_prefix("\\\\?\\") {
            s = r.to_string();
        }
        self.recent.retain(|r| *r != s);
        self.recent.insert(0, s);
        self.recent.truncate(10);
        let _ = std::fs::write(recent_file(), self.recent.join("\n"));
        self.refresh_home();
    }

    pub fn open_path(&mut self, path: PathBuf) {
        let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        for (i, t) in self.tabs.iter().enumerate() {
            if let Tab::Board(b) = t {
                let k2 = std::fs::canonicalize(&b.path).unwrap_or_else(|_| b.path.clone());
                if k2 == key {
                    self.cur = i;
                    self.notice.clear();
                    return;
                }
            }
        }
        match bv_core::load(&path) {
            Ok(board) => {
                let mut view = BoardView::new(board);
                let (cw, ch) = (self.w as f64 * 0.8, self.h as f64 * 0.8);
                view.set_size(cw, ch);
                self.remember(&path);
                self.tabs.push(Tab::Board(Box::new(BoardTab::new(view, path))));
                self.cur = self.tabs.len() - 1;
                self.notice.clear();
                self.popup = None;
                self.focus = None;
            }
            Err(e) => {
                self.notice = format!("{}: {}", path.display(), e);
            }
        }
    }

    fn close_tab(&mut self, i: usize) {
        if i == 0 || i >= self.tabs.len() {
            return;
        }
        self.tabs.remove(i);
        self.tab_drag = None; // its index is stale now
        self.popup = None;
        self.focus = None;
        let n = self.tabs.len();
        if n == 1 {
            self.cur = 0;
            self.refresh_home();
        } else if self.cur == i {
            self.cur = i.min(n - 1);
        } else if self.cur > i {
            self.cur -= 1;
        }
    }

    fn switch_tab(&mut self, delta: i32) {
        let n = self.tabs.len() as i32;
        self.cur = ((self.cur as i32 + delta).rem_euclid(n)) as usize;
        self.popup = None;
        self.focus = None;
    }

    fn board(&mut self) -> Option<&mut BoardTab> {
        match self.tabs.get_mut(self.cur) {
            Some(Tab::Board(b)) => Some(b),
            _ => None,
        }
    }

    // ------------------------------------------------------------ drawing

    fn u(&self, v: f32) -> f32 {
        v * self.s as f32
    }

    pub fn draw(&mut self, pm: &mut PixmapMut) {
        pm.fill(tiny_skia::Color::from_rgba8(0xF0, 0xF0, 0xF0, 255));
        self.hits.clear();
        self.hot.borrow_mut().clear();
        self.thumbs = [None; 3];
        for (i, t) in self.tabs.iter_mut().enumerate() {
            if let Tab::Board(b) = t {
                if i != self.cur {
                    (b.drag, b.hover, b.mouse) = (None, None, (-1.0, -1.0));
                }
            }
        }
        self.draw_tabbar(pm);
        let top = self.u(TAB_H);
        let kind = match self.tabs.get(self.cur) {
            Some(Tab::Home(_)) => 1,
            Some(Tab::Board(_)) => 2,
            None => 0,
        };
        if kind == 1 {
            self.draw_home(pm, top);
        } else if kind == 2 {
            self.draw_board(pm, top);
        }
        self.draw_popup(pm);
        self.draw_ctx_menu(pm);
    }

    /// Run `f`; an internal error (panic) inside it is shown in the app
    /// instead of closing it.
    pub fn guard(&mut self, f: impl FnOnce(&mut App)) -> bool {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self))) {
            Ok(()) => true,
            Err(_) => {
                self.recover();
                false
            }
        }
    }

    /// `draw` under the same protection. A board that cannot be drawn at all
    /// is closed so that the other tabs stay usable.
    pub fn draw_guarded(&mut self, pm: &mut PixmapMut) {
        if self.guard(|a| a.draw(pm)) || self.guard(|a| a.draw(pm)) {
            return;
        }
        self.close_tab(self.cur);
        self.guard(|a| a.draw(pm));
    }

    /// Drop everything half-done and tell the user what happened.
    fn recover(&mut self) {
        self.popup = None;
        self.ctx_menu = None;
        self.focus = None;
        self.thumb = None;
        self.sash_drag = None;
        self.row_drag = None;
        self.tab_drag = None;
        self.cur = self.cur.min(self.tabs.len().saturating_sub(1));
        if let Some(Tab::Board(b)) = self.tabs.get_mut(self.cur) {
            b.drag = None;
            b.hover = None;
        }
        let what = LAST_PANIC.lock().map(|m| m.clone()).unwrap_or_default();
        self.notice = format!("{INTERNAL_ERROR} (please send a screenshot): {what}");
    }

    /// Copy / Paste menu opened by right-clicking the Component or Net box.
    fn draw_ctx_menu(&mut self, pm: &mut PixmapMut) {
        let Some((which, mx, my)) = self.ctx_menu else { return };
        let s = self.s as f32;
        let px = 12.0 * s;
        let has_text = self.board().is_some_and(|b| if which == 0 { !b.comp.text.is_empty() } else { !b.net.text.is_empty() });
        let can_paste = clip::get_text().is_some_and(|t| !t.trim().is_empty());
        let (w, row) = (120.0 * s, 24.0 * s);
        let h = 2.0 * row + 4.0;
        let x = mx.min(self.w - w - 2.0).max(0.0);
        let y = my.min(self.h - h - 2.0).max(0.0);
        gfx::fill_rect(pm, x, y, w, h, 0xF9F9F9);
        gfx::stroke_rect(pm, x, y, w, h, 0xA0A0A0);
        self.hits.push(Hit { x, y, w, h, act: Act::CtxArea });
        for (i, (label, on, act)) in [("Copy", has_text, Act::CtxCopy), ("Paste", can_paste, Act::CtxPaste)].into_iter().enumerate() {
            let iy = y + 2.0 + i as f32 * row;
            if on && self.hovered(x, iy, w, row) {
                gfx::fill_rect(pm, x + 2.0, iy, w - 4.0, row, 0xB3D7FF);
            }
            let color = if on { 0x000000 } else { 0x9A9A9A };
            text_mid(&mut self.fonts, pm, label, x + 24.0 * s, iy + row / 2.0, px, color, Style::Regular);
            if on {
                self.hits.push(Hit { x, y: iy, w, h: row, act });
            }
        }
    }

    /// Copy (or cut) an entry box: the selection, else everything.
    fn entry_copy(&mut self, which: u8, cut: bool) {
        let mut changed = false;
        if let Some(b) = self.board() {
            let e = if which == 0 { &mut b.comp } else { &mut b.net };
            let sel = e.selected_text();
            let t = if sel.is_empty() { e.text.clone() } else { sel };
            if !t.is_empty() {
                clip::set_text(&t);
            }
            if cut && e.delete_sel() {
                changed = true;
            }
        }
        if changed {
            self.open_entry_popup(which, false);
        }
    }

    fn entry_paste(&mut self, which: u8) {
        let Some(t) = clip::get_text() else { return };
        let t: String = t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let t = t.trim();
        if t.is_empty() {
            return;
        }
        if let Some(b) = self.board() {
            let e = if which == 0 { &mut b.comp } else { &mut b.net };
            e.insert(t);
        }
        self.open_entry_popup(which, false);
    }

    fn hovered(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.hot.borrow_mut().push([x, y, w, h]);
        inside_rect(self.mouse, [x, y, w, h])
    }

    /// One tab, drawn at `x`. Its hit areas are clipped to [clip.0, clip.1].
    #[allow(clippy::too_many_arguments)]
    fn tab_item(&mut self, pm: &mut PixmapMut, i: usize, x: f32, tab_w: f32, h: f32, clip: (f32, f32)) {
        let s = self.s as f32;
        let px = 12.0 * s;
        let (ty, th) = (3.0 * s, h - 3.0 * s);
        let (label, closable) = match &self.tabs[i] {
            Tab::Home(_) => ("Recent Files".to_string(), false),
            Tab::Board(b) => (b.name.clone(), true),
        };
        let pad = 10.0 * s;
        let close_w = if closable { 22.0 * s } else { 0.0 };
        let sel = i == self.cur;
        let dragging = matches!(self.tab_drag, Some((d, _, _, true)) if d == i);
        let hov = self.hovered(x, ty, tab_w, th) && x + tab_w > clip.0 && x < clip.1;
        let bg = if sel { TAB_SEL_BG } else if hov || dragging { TAB_HOVER_BG } else { TAB_BG };
        gfx::fill_rect(pm, x, ty, tab_w, th, bg);
        gfx::stroke_rect(pm, x + 0.5, ty + 0.5, tab_w - 1.0, th - 1.0, BORDER);
        if sel {
            gfx::fill_rect(pm, x, ty, tab_w, 2.0 * s, ACCENT);
            gfx::fill_rect(pm, x + 1.0, h - 1.0, tab_w - 2.0, 1.0, TAB_SEL_BG);
        }
        let avail = tab_w - 2.0 * pad - close_w;
        let text = self.fonts.ellipsize(&label, px, Style::Regular, avail);
        let col = if sel { TEXT } else { TEXT_DIM };
        text_mid(&mut self.fonts, pm, &text, x + pad, ty + th / 2.0 + s, px, col, Style::Regular);
        // hit areas clipped to the visible strip
        let clipped = |hx: f32, hw: f32| -> Option<(f32, f32)> {
            let (a, b) = (hx.max(clip.0), (hx + hw).min(clip.1));
            if b > a { Some((a, b - a)) } else { None }
        };
        if let Some((hx, hw)) = clipped(x, tab_w - close_w) {
            self.hits.push(Hit { x: hx, y: ty, w: hw, h: th, act: Act::Tab(i) });
        }
        if closable {
            let cx = x + tab_w - close_w;
            let chov = self.hovered(cx, ty + 4.0 * s, close_w - 4.0 * s, th - 8.0 * s) && cx + close_w <= clip.1 && cx >= clip.0;
            if chov {
                gfx::fill_rect(pm, cx, ty + 5.0 * s, close_w - 5.0 * s, th - 10.0 * s, CLOSE_HOVER_BG);
            }
            let mid_x = cx + (close_w - 5.0 * s) / 2.0;
            let mid_y = ty + th / 2.0 + s;
            let d = 3.5 * s;
            let col = if chov { CLOSE_HOVER_FG } else { CLOSE_FG };
            gfx::line(pm, mid_x - d, mid_y - d, mid_x + d, mid_y + d, 1.2 * s, col, false);
            gfx::line(pm, mid_x - d, mid_y + d, mid_x + d, mid_y - d, 1.2 * s, col, false);
            if let Some((hx, hw)) = clipped(cx, close_w) {
                self.hits.push(Hit { x: hx, y: ty, w: hw, h: th, act: Act::Close(i) });
            }
        }
    }

    fn tab_width(&mut self, i: usize) -> f32 {
        let s = self.s as f32;
        let px = 12.0 * s;
        let (label, closable) = match &self.tabs[i] {
            Tab::Home(_) => ("Recent Files".to_string(), false),
            Tab::Board(b) => (b.name.clone(), true),
        };
        let close_w = if closable { 22.0 * s } else { 0.0 };
        let tw = self.fonts.width(&label, px, Style::Regular);
        (tw + 20.0 * s + close_w).clamp(90.0 * s, 220.0 * s)
    }

    /// Tab strip: "Recent Files" stays pinned at the left, the other tabs
    /// scroll (mouse wheel, or automatically to keep the current one in view)
    /// and a button at the right lists every tab.
    fn draw_tabbar(&mut self, pm: &mut PixmapMut) {
        let s = self.s as f32;
        let (w, h) = (self.w, self.u(TAB_H));
        gfx::fill_rect(pm, 0.0, 0.0, w, h, BAR_BG);
        gfx::hline(pm, 0.0, h - 1.0, w, BORDER);
        let n = self.tabs.len();
        if n == 0 {
            return;
        }
        let btn_w = 26.0 * s;
        let area_end = w - btn_w - 4.0 * s;
        let w0 = self.tab_width(0);
        let start = 2.0 * s + w0 + 1.0;
        let view_w = (area_end - start).max(10.0);
        let mut ws: Vec<f32> = Vec::with_capacity(n);
        let mut rel: Vec<f32> = Vec::with_capacity(n);
        let mut acc = 0.0f32;
        for i in 0..n {
            let tw = self.tab_width(i);
            ws.push(tw);
            if i == 0 {
                rel.push(0.0);
            } else {
                rel.push(acc);
                acc += tw + 1.0;
            }
        }
        let total = acc;
        let max_scroll = (total - view_w).max(0.0);
        if self.tab_seen != (self.cur, n) {
            self.tab_seen = (self.cur, n);
            if self.cur >= 1 && self.cur < n {
                let (l, r) = (rel[self.cur], rel[self.cur] + ws[self.cur]);
                if l < self.tab_scroll {
                    self.tab_scroll = l;
                } else if r > self.tab_scroll + view_w {
                    self.tab_scroll = r - view_w;
                }
            }
        }
        self.tab_scroll = self.tab_scroll.clamp(0.0, max_scroll);
        let mut rects = vec![(0.0f32, 0.0f32); n];
        // scrolling tabs first, then cover the margins and draw the pinned one
        for i in 1..n {
            let x = start + rel[i] - self.tab_scroll;
            rects[i] = (x, ws[i]);
            if x + ws[i] > start && x < area_end {
                self.tab_item(pm, i, x, ws[i], h, (start, area_end));
            }
        }
        gfx::fill_rect(pm, 0.0, 0.0, start, h - 1.0, BAR_BG);
        gfx::fill_rect(pm, area_end, 0.0, w - area_end, h - 1.0, BAR_BG);
        rects[0] = (2.0 * s, w0);
        self.tab_item(pm, 0, 2.0 * s, w0, h, (0.0, start));
        self.tab_rects = rects;
        // list of all tabs
        let bx = w - btn_w - 2.0 * s;
        let (by, bh) = (3.0 * s, h - 3.0 * s);
        let hov = self.hovered(bx, by, btn_w, bh);
        let open = matches!(&self.popup, Some(p) if p.which == 2);
        gfx::fill_rect(pm, bx, by, btn_w, bh, if open || hov { BTN_HOVER_BG } else { BTN_BG });
        gfx::stroke_rect(pm, bx + 0.5, by + 0.5, btn_w - 1.0, bh - 1.0, if open || hov { BTN_HOVER_BORDER } else { BTN_BORDER });
        let (cx, cy, d) = (bx + btn_w / 2.0, by + bh / 2.0 + s, 4.0 * s);
        gfx::line(pm, cx - d, cy - d / 2.0, cx, cy + d / 2.0, 1.4 * s, 0x404040, false);
        gfx::line(pm, cx, cy + d / 2.0, cx + d, cy - d / 2.0, 1.4 * s, 0x404040, false);
        self.hits.push(Hit { x: bx, y: by, w: btn_w, h: bh, act: Act::TabList });
    }

    /// Open (or close) the drop-down listing every tab.
    fn toggle_tab_list(&mut self) {
        if matches!(&self.popup, Some(p) if p.which == 2) {
            self.popup = None;
            return;
        }
        let s = self.s as f32;
        let px = 12.0 * s;
        let items: Vec<String> = self
            .tabs
            .iter()
            .map(|t| match t {
                Tab::Home(_) => "Recent Files".to_string(),
                Tab::Board(b) => b.name.clone(),
            })
            .collect();
        let mut wmax = 0.0f32;
        for it in &items {
            wmax = wmax.max(self.fonts.width(it, px, Style::Regular));
        }
        let pw = (wmax + 24.0 * s).clamp(160.0 * s, (self.w - 8.0 * s).max(160.0 * s));
        let x = (self.w - pw - 2.0 * s).max(0.0);
        let y = self.u(TAB_H);
        self.open_popup(2, items, x, y, pw, "");
        let cur = self.cur;
        if let Some(p) = self.popup.as_mut() {
            p.sel = Some(cur);
            let rh = ROW_H * s;
            p.scroll = (cur as f32 * rh - 2.0 * rh).max(0.0);
        }
    }

    /// Dragging a tab: move it to where the pointer is (never before the pinned first tab).
    fn drag_tab_to(&mut self, fx: f32) {
        let Some((idx, grab, _sx, moved)) = self.tab_drag else { return };
        if !moved || idx == 0 || self.tab_rects.len() != self.tabs.len() {
            return;
        }
        let _ = grab;
        // the tab under the pointer is where the dragged tab goes
        let mut target = 1;
        for (j, &(x, w)) in self.tab_rects.iter().enumerate().skip(1) {
            if fx >= x {
                target = j;
            }
            let _ = w;
        }
        let target = target.min(self.tabs.len() - 1);
        if target == idx || idx >= self.tabs.len() {
            return;
        }
        let t = self.tabs.remove(idx);
        self.tabs.insert(target, t);
        if self.cur == idx {
            self.cur = target;
        } else if idx < self.cur && self.cur <= target {
            self.cur -= 1;
        } else if target <= self.cur && self.cur < idx {
            self.cur += 1;
        }
        self.tab_drag = Some((target, grab, _sx, true));
        self.tab_rects.clear();
    }

    fn button(&mut self, pm: &mut PixmapMut, label: &str, x: f32, y: f32, h: f32, on: bool, act: Act) -> f32 {
        let s = self.s as f32;
        let px = 12.0 * s;
        let w = self.fonts.width(label, px, Style::Regular) + self.btn_pad;
        let hov = self.hovered(x, y, w, h);
        let (bg, bd) = if hov { (BTN_HOVER_BG, BTN_HOVER_BORDER) } else if on { (BTN_ON_BG, BTN_HOVER_BORDER) } else { (BTN_BG, BTN_BORDER) };
        gfx::fill_rect(pm, x, y, w, h, bg);
        gfx::stroke_rect(pm, x + 0.5, y + 0.5, w - 1.0, h - 1.0, bd);
        let tw = self.fonts.width(label, px, Style::Regular);
        text_mid(&mut self.fonts, pm, label, x + (w - tw) / 2.0, y + h / 2.0, px, 0x000000, Style::Regular);
        self.hits.push(Hit { x, y, w, h, act });
        w
    }

    /// A greyed button that does nothing when clicked.
    fn disabled_button(&mut self, pm: &mut PixmapMut, label: &str, x: f32, y: f32, h: f32) -> f32 {
        let px = 12.0 * self.s as f32;
        let tw = self.fonts.width(label, px, Style::Regular);
        let w = tw + self.btn_pad;
        gfx::fill_rect(pm, x, y, w, h, FACE);
        gfx::stroke_rect(pm, x + 0.5, y + 0.5, w - 1.0, h - 1.0, BTN_BORDER);
        text_mid(&mut self.fonts, pm, label, x + (w - tw) / 2.0, y + h / 2.0, px, 0x9A9A9A, Style::Regular);
        w
    }

    #[allow(clippy::too_many_arguments)]
    fn entry_box(&mut self, pm: &mut PixmapMut, e: &Entry, hint: &str, x: f32, y: f32, w: f32, h: f32, focused: bool, act: Act) {
        let s = self.s as f32;
        let px = 12.0 * s;
        gfx::fill_rect(pm, x, y, w, h, 0xFFFFFF);
        gfx::stroke_rect(pm, x + 0.5, y + 0.5, w - 1.0, h - 1.0, if focused { BTN_HOVER_BORDER } else { ENTRY_BORDER });
        if let Some((a, b)) = e.sel_range() {
            let pre: String = e.text.chars().take(a).collect();
            let upto: String = e.text.chars().take(b).collect();
            let x0 = x + 4.0 * s + self.fonts.width(&pre, px, Style::Regular);
            let x1 = (x + 4.0 * s + self.fonts.width(&upto, px, Style::Regular)).min(x + w - 2.0);
            gfx::fill_rect(pm, x0, y + 3.0 * s, (x1 - x0).max(1.0), h - 6.0 * s, 0xB3D7FF);
        }
        if e.text.is_empty() {
            text_mid(&mut self.fonts, pm, hint, x + 4.0 * s, y + h / 2.0, px, 0x9A9A9A, Style::Regular);
        } else {
            let t = self.fonts.ellipsize(&e.text, px, Style::Regular, w - 8.0 * s);
            text_mid(&mut self.fonts, pm, &t, x + 4.0 * s, y + h / 2.0, px, 0x000000, Style::Regular);
        }
        if focused {
            let before: String = e.text.chars().take(e.cur).collect();
            let cx = x + 4.0 * s + self.fonts.width(&before, px, Style::Regular);
            gfx::vline(pm, cx.round(), y + 4.0 * s, h - 8.0 * s, 0x000000);
        }
        self.hits.push(Hit { x, y, w, h, act });
    }

    fn drop_btn(&mut self, pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32, act: Act) {
        let s = self.s as f32;
        let hov = self.hovered(x, y, w, h);
        gfx::fill_rect(pm, x, y, w, h, if hov { BTN_HOVER_BG } else { BTN_BG });
        gfx::stroke_rect(pm, x + 0.5, y + 0.5, w - 1.0, h - 1.0, if hov { BTN_HOVER_BORDER } else { BTN_BORDER });
        let (cx, cy) = (x + w / 2.0, y + h / 2.0);
        let d = 3.5 * s;
        gfx::line(pm, cx - d, cy - d / 2.0, cx, cy + d / 2.0, 1.2 * s, 0x404040, false);
        gfx::line(pm, cx, cy + d / 2.0, cx + d, cy - d / 2.0, 1.2 * s, 0x404040, false);
        self.hits.push(Hit { x, y, w, h, act });
    }

    fn draw_board(&mut self, pm: &mut PixmapMut, top: f32) {
        let s = self.s as f32;
        let (win_w, win_h) = (self.w, self.h);
        let tool_h = self.u(TOOLBAR_H);
        let status_h = self.u(STATUS_H);
        let focus = self.focus;
        // ---- toolbar -----
        gfx::fill_rect(pm, 0.0, top, win_w, tool_h, FACE);
        gfx::hline(pm, 0.0, top + tool_h - 1.0, win_w, 0xD9D9D9);
        let by = top + 5.0 * s;
        let bh = tool_h - 10.0 * s;
        let px = 12.0 * s;
        let (comp, net, flags) = {
            let Some(Tab::Board(b)) = self.tabs.get(self.cur) else { return };
            (
                b.comp.clone(),
                b.net.clone(),
                (b.view.is_mirrored(), b.view.hover_enabled, b.pads, b.view.layer == Layer::Top, b.view.layer == Layer::Bottom, b.tests, b.view.show_lines, b.view.line_origin().is_some(), b.view.show_line1, b.view.line1_origin().is_some()),
            )
        };
        let mut x = 8.0 * s;
        text_mid(&mut self.fonts, pm, "Component:", x, top + tool_h / 2.0, px, 0x000000, Style::Regular);
        x += self.fonts.width("Component:", px, Style::Regular) + 6.0 * s;
        let ew = 140.0 * s;
        self.entry_box(pm, &comp, "(refdes)", x, by, ew, bh, focus == Some(0), Act::CompEntry);
        x += ew;
        self.drop_btn(pm, x, by, 18.0 * s, bh, Act::CompDrop);
        x += 18.0 * s + 14.0 * s;
        text_mid(&mut self.fonts, pm, "Net:", x, top + tool_h / 2.0, px, 0x000000, Style::Regular);
        x += self.fonts.width("Net:", px, Style::Regular) + 6.0 * s;
        let ew2 = 160.0 * s;
        self.entry_box(pm, &net, "(net name)", x, by, ew2, bh, focus == Some(1), Act::NetEntry);
        x += ew2;
        self.drop_btn(pm, x, by, 18.0 * s, bh, Act::NetDrop);
        x += 18.0 * s + 14.0 * s;
        let left_end = x;

        // right group, laid out right-to-left so it hugs the window edge
        let onoff = |b: bool| if b { "ON" } else { "OFF" };
        let labels: [(String, bool, Act); 11] = [
            (format!("Mirror: {}", onoff(flags.0)), flags.0, Act::Mirror),
            ("Rotate L".to_string(), false, Act::RotL),
            ("Rotate R".to_string(), false, Act::RotR),
            ("Reset view".to_string(), false, Act::Reset),
            (format!("Tooltip: {}", onoff(flags.1)), flags.1, Act::Tooltip),
            (format!("Pads: {}", onoff(flags.2)), flags.2, Act::Pads),
            (format!("Test: {}", onoff(flags.5)), flags.5, Act::Tests),
            (format!("Lines: {}", onoff(flags.6)), flags.6, Act::Lines),
            (format!("Lines 1: {}", onoff(flags.8)), flags.8, Act::Line1),
            ("TOP".to_string(), flags.3, Act::Top),
            ("BOTTOM".to_string(), flags.4, Act::Bottom),
        ];
        let mut texts = 0.0;
        for (l, _, _) in &labels {
            texts += self.fonts.width(l, px, Style::Regular);
        }
        let n = labels.len() as f32;
        let room = win_w - left_end - 8.0 * s - texts - n * 4.0 * s;
        self.btn_pad = (room / n).clamp(10.0 * s, 20.0 * s);
        let total = 8.0 * s + texts + n * (self.btn_pad + 4.0 * s);
        let mut rx = (win_w - total).max(left_end);
        for (l, on, act) in labels.iter() {
            // Lines can only be switched while a net pin is picked.
            let w = if (*act == Act::Lines && !flags.7) || (*act == Act::Line1 && !flags.9) {
                self.disabled_button(pm, l, rx, by, bh)
            } else {
                self.button(pm, l, rx, by, bh, *on, *act)
            };
            rx += w + 4.0 * s;
        }

        // ---- body -----
        let body_y = top + tool_h;
        let show_status = !self.notice.is_empty();
        let body_h = (win_h - body_y - if show_status { status_h } else { 0.0 }).max(10.0);
        let max_pw = (win_w as f64 * 0.6) / self.s;
        self.panel_w = self.panel_w.clamp(90.0, max_pw.max(90.0));
        let pw = (self.panel_w * self.s) as f32;
        let canvas_w = (win_w - pw - self.u(SASH_W)).max(50.0);
        let sash_x = canvas_w;
        let panel_x = canvas_w + self.u(SASH_W);

        // canvas
        {
            let (cw, ch) = (canvas_w as u32, body_h as u32);
            let Some(Tab::Board(b)) = self.tabs.get_mut(self.cur) else { return };
            b.sync_panels();
            b.view.set_size(cw as f64, ch as f64);
            // The board is drawn straight into the window image: the full-width
            // rows under the toolbar, whose right part the panel then covers.
            let (full_w, full_h) = (pm.width(), pm.height());
            let by = (body_y as u32).min(full_h);
            let rows = ch.max(1).min(full_h - by);
            let start = by as usize * full_w as usize * 4;
            let end = start + rows as usize * full_w as usize * 4;
            if let Some(mut cpm) = PixmapMut::from_bytes(&mut pm.data_mut()[start..end], full_w, rows) {
                b.view.draw(&mut cpm, &mut self.fonts);
                // tooltip
                b.tip_shown = false;
                if b.view.hover_enabled && b.drag.as_ref().map(|d| !d.moved).unwrap_or(true) {
                    let tip = match b.hover {
                        Some((ci, pi)) => Some(b.view.tooltip_text(ci, pi)),
                        None => b.view.test_hit(b.mouse.0, b.mouse.1).map(|h| b.view.test_tooltip(h)),
                    };
                    if let Some((hdr, lines)) = tip {
                        draw_tooltip(&mut cpm, &mut self.fonts, &hdr, &lines, b.mouse.0 as f32, b.mouse.1 as f32, s, cw as f32);
                        b.tip_shown = true;
                    }
                }
                // clear what the board pass painted right of the canvas
                gfx::fill_rect(&mut cpm, cw as f32, 0.0, (full_w.saturating_sub(cw)) as f32, rows as f32, FACE);
            }
            b.last_canvas = (0.0, body_y, canvas_w, body_h);
        }
        self.hits.push(Hit { x: 0.0, y: body_y, w: canvas_w, h: body_h, act: Act::Canvas });

        // sash
        gfx::fill_rect(pm, sash_x, body_y, self.u(SASH_W), body_h, FACE);
        gfx::vline(pm, sash_x + self.u(SASH_W) / 2.0, body_y, body_h, 0xB0B0B0);
        self.hits.push(Hit { x: sash_x - 2.0 * s, y: body_y, w: self.u(SASH_W) + 4.0 * s, h: body_h, act: Act::Sash });

        // panel
        self.draw_panel(pm, panel_x, body_y, pw, body_h);

        // status bar: only shown for a notice (errors)
        let st = self.notice.clone();
        if !st.is_empty() {
            let sy = win_h - status_h;
            gfx::fill_rect(pm, 0.0, sy, win_w, status_h, FACE);
            gfx::hline(pm, 0.0, sy, win_w, 0xA0A0A0);
            let st = self.fonts.ellipsize(&st, 12.0 * s, Style::Regular, win_w - 12.0 * s);
            text_mid(&mut self.fonts, pm, &st, 6.0 * s, sy + status_h / 2.0 + 1.0, 12.0 * s, 0x000000, Style::Regular);
        }
    }

    fn draw_panel(&mut self, pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32) {
        let s = self.s as f32;
        let px = 12.0 * s;
        let tab_h = 24.0 * s;
        gfx::fill_rect(pm, x, y, w, h, FACE);
        let (info_tab, net_n) = match self.tabs.get(self.cur) {
            Some(Tab::Board(b)) => (b.info_tab, if b.view.sel_net.is_some() { Some(b.net_rows.len()) } else { None }),
            _ => return,
        };
        // notebook tabs: "Part" and "Net (n)"
        let labels = ["Part".to_string(), match net_n { Some(n) => format!("Net ({n})"), None => "Net".to_string() }];
        let mut tx = x + 2.0 * s;
        for (i, label) in labels.iter().enumerate() {
            let tw = self.fonts.width(label, px, Style::Regular) + 16.0 * s;
            let sel = info_tab as usize == i;
            let hov = self.hovered(tx, y + 2.0 * s, tw, tab_h);
            let (ty, th) = if sel { (y + 1.0 * s, tab_h) } else { (y + 3.0 * s, tab_h - 2.0 * s) };
            gfx::fill_rect(pm, tx, ty, tw, th, if sel { 0xFFFFFF } else if hov { 0xEAF6FD } else { 0xF0F0F0 });
            gfx::stroke_rect(pm, tx + 0.5, ty + 0.5, tw - 1.0, th - 1.0, 0xD9D9D9);
            text_mid(&mut self.fonts, pm, label, tx + 8.0 * s, ty + th / 2.0 + 1.0, px, 0x000000, Style::Regular);
            self.hits.push(Hit { x: tx, y: ty, w: tw, h: th, act: Act::InfoTab(i as u8) });
            tx += tw;
        }
        let cy = y + tab_h + 1.0 * s;
        let ch = (h - tab_h - 1.0 * s).max(10.0);
        gfx::fill_rect(pm, x, cy, w, ch, 0xFFFFFF);
        gfx::stroke_rect(pm, x + 0.5, cy + 0.5, w - 1.0, ch - 1.0, 0xD9D9D9);
        if info_tab == 0 {
            self.draw_comp_panel(pm, x, cy, w, ch);
        } else {
            self.draw_net_panel(pm, x, cy, w, ch);
        }
    }

    /// Scrolling row area with a scrollbar. Returns (first row, y offset of
    /// that row, number of visible rows, scrollbar width).
    #[allow(clippy::too_many_arguments)]
    fn list_area(&mut self, pm: &mut PixmapMut, id: u8, x: f32, y: f32, w: f32, h: f32, n: usize, rh: f32, scroll: &mut f32) -> (usize, f32, usize, f32) {
        let s = self.s as f32;
        let content = n as f32 * rh;
        let max_scroll = (content - h).max(0.0);
        *scroll = scroll.clamp(0.0, max_scroll);
        let first = (*scroll / rh) as usize;
        let off = first as f32 * rh - *scroll;
        let vis = ((h - off) / rh).ceil() as usize + 1;
        let mut sw = 0.0;
        if max_scroll > 0.0 {
            sw = 14.0 * s;
            let tx = x + w - sw;
            gfx::fill_rect(pm, tx, y, sw, h, 0xF0F0F0);
            let th = (h * h / content).max(20.0 * s).min(h);
            let ty = y + (h - th) * (*scroll / max_scroll);
            let hov = self.hovered(tx, ty, sw, th) || self.thumb.map(|t| t.0 == id).unwrap_or(false);
            gfx::fill_rect(pm, tx + 2.0 * s, ty, sw - 4.0 * s, th, if hov { 0x858585 } else { 0xC1C1C1 });
            self.hits.push(Hit { x: tx, y, w: sw, h, act: Act::Track(id) });
            self.hits.push(Hit { x: tx, y: ty, w: sw, h: th, act: Act::Thumb(id) });
            if (id as usize) < 3 {
                self.thumbs[id as usize] = Some([tx, ty, th, y, h, max_scroll]);
            }
        }
        (first, off, vis, sw)
    }

    /// Text of one row cell in the Part (panel 0) or Net (panel 1) list, and
    /// the pin it stands for.
    fn tab_cells(&self, panel: u8, idx: usize) -> Option<(Vec<String>, usize)> {
        let Some(Tab::Board(b)) = self.tabs.get(self.cur) else { return None };
        if panel == 0 {
            let r = b.comp_rows.get(idx)?;
            Some((vec![r.pin.to_string(), r.net.clone()], r.pin_idx))
        } else {
            let r = b.net_rows.get(idx)?;
            Some((vec![r.layer.to_string(), r.refdes.clone(), r.pin.to_string(), r.device.to_string()], r.pin_idx))
        }
    }

    /// The old software's list: a sortable header, banded rows (also when
    /// empty), blue selected row. `cols`: (header, width px or 0 = rest, centred).
    #[allow(clippy::too_many_arguments)]
    fn draw_tree(&mut self, pm: &mut PixmapMut, panel: u8, x: f32, y: f32, w: f32, h: f32, cols: &[(&str, f32, bool)], n: usize) {
        let s = self.s as f32;
        let px = 12.0 * s;
        let hh = 22.0 * s;
        let rh = PANEL_ROW_H * s;
        let (mut scroll, sel_pin, sort, range) = match self.tabs.get(self.cur) {
            Some(Tab::Board(b)) => (
                b.scroll[panel as usize],
                b.view.sel_pin,
                if panel == 0 { b.comp_sort } else { b.net_sort },
                b.sel_rows.and_then(|(p, a, c)| if p == panel && a != c { Some((a.min(c), a.max(c))) } else { None }),
            ),
            _ => return,
        };
        let area_y = y + hh;
        let area_h = (h - hh).max(10.0);
        let (first, off, vis, sw) = self.list_area(pm, panel, x, area_y, w, area_h, n, rh, &mut scroll);
        if let Some(Tab::Board(b)) = self.tabs.get_mut(self.cur) {
            b.scroll[panel as usize] = scroll;
        }
        let inner_w = w - sw;
        // column geometry
        let fixed: f32 = cols.iter().map(|c| c.1 * s).sum();
        let rest = (inner_w - fixed).max(30.0 * s);
        let mut xs: Vec<(f32, f32)> = Vec::new();
        let mut cx = x;
        for c in cols {
            let cw = if c.1 > 0.0 { c.1 * s } else { rest };
            xs.push((cx, cw));
            cx += cw;
        }
        let right_edge = x + inner_w;
        let mut hits: Vec<Hit> = Vec::new();
        for k in 0..vis {
            let idx = first + k;
            let ry = area_y + off + k as f32 * rh;
            let (y0, y1) = (ry.max(area_y), (ry + rh).min(area_y + area_h));
            if y1 <= y0 {
                continue;
            }
            let row = if idx < n { self.tab_cells(panel, idx) } else { None };
            let selr = matches!(&row, Some((_, pi)) if Some(*pi) == sel_pin);
            let inr = matches!(range, Some((a, b)) if idx >= a && idx <= b) && row.is_some();
            let hov = row.is_some() && self.hovered(x, y0, right_edge - x, y1 - y0);
            let bg = if inr {
                0xB3D7FF
            } else if selr {
                0x0078D7
            } else if hov {
                0xE5F3FB
            } else if idx % 2 == 1 {
                0xF0F4FA
            } else {
                0xFFFFFF
            };
            gfx::fill_rect(pm, x, y0, inner_w, y1 - y0, bg);
            if panel == 1 {
                gfx::hline(pm, x, y1 - 1.0, inner_w, 0xE6E6E6);
            }
            if let Some((cells, _)) = row {
                let col = if selr && !inr { 0xFFFFFF } else { 0x000000 };
                for (i, cell) in cells.iter().enumerate() {
                    let (cx0, cw) = xs[i];
                    let avail = (right_edge - cx0).min(cw) - 10.0 * s;
                    let t = self.fonts.ellipsize(cell, px, Style::Regular, avail);
                    let tx = if cols[i].2 { cx0 + (cw - self.fonts.width(&t, px, Style::Regular)) / 2.0 } else { cx0 + 6.0 * s };
                    if y0 >= ry - 0.5 && y1 <= ry + rh + 0.5 {
                        text_mid(&mut self.fonts, pm, &t, tx, ry + rh / 2.0, px, col, Style::Regular);
                    }
                }
                hits.push(Hit { x, y: y0, w: inner_w, h: y1 - y0, act: if panel == 0 { Act::CompRow(idx) } else { Act::NetRow(idx) } });
            }
        }
        // column separators over the rows
        for (i, &(cx0, _cw)) in xs.iter().enumerate().skip(1) {
            gfx::vline(pm, cx0, area_y, area_h, 0xE3E3E3);
            let _ = i;
        }
        // header (drawn last so rows scrolled underneath are hidden)
        gfx::fill_rect(pm, x, y, inner_w + sw, hh, 0xFFFFFF);
        gfx::hline(pm, x, y + hh - 1.0, inner_w + sw, 0xD9D9D9);
        for (i, c) in cols.iter().enumerate() {
            let (cx0, cw) = xs[i];
            if i > 0 {
                gfx::vline(pm, cx0, y + 3.0 * s, hh - 6.0 * s, 0xE3E3E3);
            }
            if c.0.is_empty() {
                continue;
            }
            let tw = self.fonts.width(c.0, px, Style::Regular);
            let tx = if c.2 { cx0 + (cw - tw) / 2.0 } else { cx0 + 6.0 * s };
            text_mid(&mut self.fonts, pm, c.0, tx, y + hh / 2.0, px, 0x000000, Style::Regular);
            if sort.0 as usize == i {
                let ax = (tx + tw + 8.0 * s).min(cx0 + cw - 6.0 * s);
                let ay = y + hh / 2.0;
                let d = 3.5 * s;
                let (y_far, y_near) = if sort.1 { (ay + d / 2.0, ay - d / 2.0) } else { (ay - d / 2.0, ay + d / 2.0) };
                gfx::line(pm, ax - d, y_far, ax, y_near, 1.2 * s, 0x808080, false);
                gfx::line(pm, ax, y_near, ax + d, y_far, 1.2 * s, 0x808080, false);
            }
            hits.push(Hit { x: cx0, y, w: cw, h: hh, act: Act::Sort(panel, i as u8) });
        }
        self.hits.extend(hits);
    }

    fn draw_comp_panel(&mut self, pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32) {
        let s = self.s as f32;
        let px = 12.0 * s;
        let (rf, desc, shape, n, head_sel) = {
            let Some(Tab::Board(b)) = self.tabs.get(self.cur) else { return };
            (b.comp_ref.clone(), b.comp_desc.clone(), b.comp_shape.clone(), b.comp_rows.len(), b.head_sel)
        };
        let mut cy = y + 8.0 * s;
        if rf.is_empty() {
            text_mid(&mut self.fonts, pm, "Select a component", x + 8.0 * s, cy + 8.0 * s, px, 0x707070, Style::Regular);
            return;
        }
        // part name: bold red text in a grey button-like box
        let big = 15.0 * s;
        let name_w = self.fonts.width(&rf, big, Style::Bold);
        let bw = (name_w + 24.0 * s).min(w - 16.0 * s).max(40.0 * s);
        let bh = 26.0 * s;
        let bx = x + 8.0 * s;
        gfx::fill_rect(pm, bx, cy, bw, bh, if head_sel == Some(0) { 0xB3D7FF } else { 0xE1E1E1 });
        gfx::stroke_rect(pm, bx + 0.5, cy + 0.5, bw - 1.0, bh - 1.0, 0xADADAD);
        let t = self.fonts.ellipsize(&rf, big, Style::Bold, bw - 12.0 * s);
        let tw = self.fonts.width(&t, big, Style::Bold);
        text_mid(&mut self.fonts, pm, &t, bx + (bw - tw) / 2.0, cy + bh / 2.0, big, 0xE00000, Style::Bold);
        self.hits.push(Hit { x: bx, y: cy, w: bw, h: bh, act: Act::HeadSel(0) });
        cy += bh + 10.0 * s;
        // description (wrapped, up to 3 lines)
        // two lines like before: shape, then device
        let mut lines = wrap_text(&mut self.fonts, &shape, px, w - 16.0 * s, 2);
        lines.extend(wrap_text(&mut self.fonts, &desc, px, w - 16.0 * s, 3));
        let lh = 16.0 * s;
        let dy0 = cy;
        for l in &lines {
            if head_sel == Some(2) {
                let lw = self.fonts.width(l, px, Style::Regular);
                gfx::fill_rect(pm, x + 8.0 * s, cy, lw.max(1.0), lh, 0xB3D7FF);
            }
            text_mid(&mut self.fonts, pm, l, x + 8.0 * s, cy + lh / 2.0, px, 0x000000, Style::Regular);
            cy += lh;
        }
        if !lines.is_empty() {
            self.hits.push(Hit { x: x + 8.0 * s, y: dy0, w: w - 16.0 * s, h: lh * lines.len() as f32, act: Act::HeadSel(2) });
        }
        cy += 8.0 * s;
        let cols = [("Pin", 62.0f32, true), ("NetName", 0.0, false)];
        let th = (y + h - cy - 8.0 * s).max(30.0);
        self.draw_tree(pm, 0, x + 8.0 * s, cy, w - 16.0 * s, th, &cols, n);
    }

    fn draw_net_panel(&mut self, pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32) {
        let s = self.s as f32;
        let px = 12.0 * s;
        let (title, n, head_sel) = {
            let Some(Tab::Board(b)) = self.tabs.get(self.cur) else { return };
            (b.net_title.clone(), b.net_rows.len(), b.head_sel)
        };
        let mut cy = y + 8.0 * s;
        if title.is_empty() {
            text_mid(&mut self.fonts, pm, "Select a net", x + 8.0 * s, cy + 8.0 * s, px, 0x707070, Style::Regular);
            return;
        }
        let big = 14.0 * s;
        let t = self.fonts.ellipsize(&title, big, Style::Bold, w - 16.0 * s);
        let tw = self.fonts.width(&t, big, Style::Bold);
        let th = 20.0 * s;
        if head_sel == Some(1) {
            gfx::fill_rect(pm, x + 8.0 * s, cy, tw.max(1.0), th, 0xB3D7FF);
        }
        text_mid(&mut self.fonts, pm, &t, x + 8.0 * s, cy + th / 2.0, big, 0xE00000, Style::Bold);
        self.hits.push(Hit { x: x + 8.0 * s, y: cy, w: (w - 16.0 * s).min(tw.max(20.0 * s)), h: th, act: Act::HeadSel(1) });
        cy += th + 10.0 * s;
        let cols = [("", 24.0f32, true), ("Ref", 62.0, false), ("Pin", 48.0, true), ("Info", 0.0, false)];
        let tree_h = (y + h - cy - 8.0 * s).max(30.0);
        self.draw_tree(pm, 1, x + 8.0 * s, cy, w - 16.0 * s, tree_h, &cols, n);
    }

    fn draw_home(&mut self, pm: &mut PixmapMut, top: f32) {
        let s = self.s as f32;
        let px = 12.0 * s;
        let (win_w, win_h) = (self.w, self.h);
        gfx::fill_rect(pm, 0.0, top, win_w, win_h - top, FACE);
        text_mid(&mut self.fonts, pm, "Recent Files", 14.0 * s, top + 22.0 * s, 15.0 * s, 0x666666, Style::Regular);
        let lx = 14.0 * s;
        let ly = top + 42.0 * s;
        let lw = win_w - 28.0 * s;
        let bar_h = 44.0 * s;
        let lh = (win_h - ly - bar_h).max(40.0);
        gfx::fill_rect(pm, lx, ly, lw, lh, 0xFFFFFF);
        gfx::stroke_rect(pm, lx + 0.5, ly + 0.5, lw - 1.0, lh - 1.0, 0xABABAB);
        let hh = 22.0 * s;
        gfx::fill_rect(pm, lx + 1.0, ly + 1.0, lw - 2.0, hh, 0xF0F0F0);
        gfx::hline(pm, lx + 1.0, ly + hh, lw - 2.0, 0xD9D9D9);
        let col2 = lx + 440.0 * s;
        text_mid(&mut self.fonts, pm, "File", lx + 8.0 * s, ly + hh / 2.0 + 1.0, px, 0x000000, Style::Regular);
        text_mid(&mut self.fonts, pm, "Folder", col2 + 8.0 * s, ly + hh / 2.0 + 1.0, px, 0x000000, Style::Regular);
        gfx::vline(pm, col2, ly + 1.0, hh, 0xD9D9D9);
        let (rows, sel, mut scroll) = match self.tabs.get(0) {
            Some(Tab::Home(h)) => (h.rows.clone(), h.sel, self.scroll_misc[1]),
            _ => return,
        };
        let ry0 = ly + hh + 1.0;
        let area_h = (ly + lh - ry0 - 2.0).max(10.0);
        let rh = 22.0 * s;
        let n = rows.len();
        let content = n as f32 * rh;
        let max_scroll = (content - area_h).max(0.0);
        scroll = scroll.clamp(0.0, max_scroll);
        self.scroll_misc[1] = scroll;
        for (i, (p, exists)) in rows.iter().enumerate() {
            let ry = ry0 + i as f32 * rh - scroll;
            if ry + rh < ry0 || ry > ry0 + area_h {
                continue;
            }
            let selr = i == sel;
            if selr {
                gfx::fill_rect(pm, lx + 1.0, ry, lw - 2.0, rh, 0xCCE8FF);
            } else if self.hovered(lx, ry, lw, rh) {
                gfx::fill_rect(pm, lx + 1.0, ry, lw - 2.0, rh, 0xE5F3FB);
            }
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let name = if *exists { name } else { format!("{name}  (missing)") };
            let folder = p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
            let col = if *exists { 0x000000 } else { 0x9A9A9A };
            let t1 = self.fonts.ellipsize(&name, px, Style::Regular, col2 - lx - 16.0 * s);
            let t2 = self.fonts.ellipsize(&folder, px, Style::Regular, lx + lw - col2 - 16.0 * s);
            text_mid(&mut self.fonts, pm, &t1, lx + 8.0 * s, ry + rh / 2.0, px, col, Style::Regular);
            text_mid(&mut self.fonts, pm, &t2, col2 + 8.0 * s, ry + rh / 2.0, px, col, Style::Regular);
            let (hy, hh2) = (ry.max(ry0), (ry + rh).min(ry0 + area_h) - ry.max(ry0));
            if hh2 > 0.0 {
                self.hits.push(Hit { x: lx, y: hy, w: lw, h: hh2, act: Act::Recent(i) });
            }
        }
        if n == 0 {
            text_mid(&mut self.fonts, pm, "No recent files yet \u{2014} use Browse\u{2026} or drop a board file here", lx + 10.0 * s, ry0 + 16.0 * s, px, 0x808080, Style::Regular);
        }
        self.btn_pad = 20.0 * s;
        self.button(pm, "Browse\u{2026}", lx, ly + lh + 10.0 * s, 26.0 * s, false, Act::Browse);
        if !self.notice.is_empty() {
            let t = self.fonts.ellipsize(&self.notice.clone(), px, Style::Regular, win_w - 140.0 * s);
            text_mid(&mut self.fonts, pm, &t, lx + 100.0 * s, ly + lh + 23.0 * s, px, 0xB42318, Style::Regular);
        }
    }

    fn draw_popup(&mut self, pm: &mut PixmapMut) {
        let s = self.s as f32;
        let px = 12.0 * s;
        let Some(p) = self.popup.as_mut() else { return };
        let rh = ROW_H * s;
        let h = (POPUP_H * s).min(p.items.len().max(1) as f32 * rh + 2.0).min(self.h - p.y - 2.0).max(rh);
        let w = p.w;
        let content = p.items.len() as f32 * rh;
        let max_scroll = (content - (h - 2.0)).max(0.0);
        p.scroll = p.scroll.clamp(0.0, max_scroll);
        let (x, y) = (p.x, p.y);
        gfx::fill_rect(pm, x, y, w, h, 0xFFFFFF);
        gfx::stroke_rect(pm, x + 0.5, y + 0.5, w - 1.0, h - 1.0, 0x7A7A7A);
        let first = (p.scroll / rh) as usize;
        let off = first as f32 * rh - p.scroll;
        let sw = if max_scroll > 0.0 { 12.0 * s } else { 0.0 };
        let mut new_hits: Vec<Hit> = Vec::new();
        let n = p.items.len();
        for k in 0..((h / rh).ceil() as usize + 1) {
            let idx = first + k;
            if idx >= n {
                break;
            }
            let ry = y + 1.0 + off + k as f32 * rh;
            if ry + rh < y + 1.0 || ry > y + h - 1.0 {
                continue;
            }
            let (top, bottom) = (ry.max(y + 1.0), (ry + rh).min(y + h - 1.0));
            let area = [x, top, w - sw, bottom - top];
            self.hot.borrow_mut().push(area);
            let hov = inside_rect(self.mouse, area);
            let sel = p.sel == Some(idx);
            if sel {
                gfx::fill_rect(pm, x + 1.0, ry, w - 2.0 - sw, rh, 0x0078D7);
            } else if hov {
                gfx::fill_rect(pm, x + 1.0, ry, w - 2.0 - sw, rh, 0xE5F3FB);
            }
            let t = self.fonts.ellipsize(&p.items[idx], px, Style::Regular, w - 10.0 * s - sw);
            text_mid(&mut self.fonts, pm, &t, x + 5.0 * s, ry + rh / 2.0, px, if sel { 0xFFFFFF } else { 0x000000 }, Style::Regular);
            let (hy, hh2) = (ry.max(y + 1.0), (ry + rh).min(y + h - 1.0) - ry.max(y + 1.0));
            if hh2 > 0.0 {
                new_hits.push(Hit { x: x + 1.0, y: hy, w: w - 2.0 - sw, h: hh2, act: Act::PopupItem(idx) });
            }
        }
        if max_scroll > 0.0 {
            let tx = x + w - sw - 1.0;
            gfx::fill_rect(pm, tx, y + 1.0, sw, h - 2.0, 0xF0F0F0);
            let th = ((h - 2.0) * (h - 2.0) / content).max(20.0 * s).min(h - 2.0);
            let ty = y + 1.0 + (h - 2.0 - th) * (p.scroll / max_scroll);
            gfx::fill_rect(pm, tx + 2.0 * s, ty, sw - 4.0 * s, th, 0xC1C1C1);
            new_hits.push(Hit { x: tx, y: y + 1.0, w: sw, h: h - 2.0, act: Act::Track(2) });
            new_hits.push(Hit { x: tx, y: ty, w: sw, h: th, act: Act::Thumb(2) });
            self.thumbs[2] = Some([tx, ty, th, y + 1.0, h - 2.0, max_scroll]);
        }
        self.hits.push(Hit { x, y, w, h, act: Act::PopupArea });
        self.hits.extend(new_hits);
    }

    // ------------------------------------------------------------ popups

    fn open_popup(&mut self, which: u8, items: Vec<String>, x: f32, y: f32, w: f32, current: &str) {
        let sel = items.iter().position(|i| i == current);
        let rh = ROW_H * self.s as f32;
        let scroll = sel.map(|i| (i as f32 * rh - 2.0 * rh).max(0.0)).unwrap_or(0.0);
        self.popup = Some(Popup { which, items, sel, x, y, w, scroll });
    }

    fn entry_geom(&self, which: u8) -> (f32, f32, f32) {
        // (x, y_bottom, w) of the entry for popups
        let s = self.s as f32;
        let top = self.u(TAB_H);
        let tool_h = self.u(TOOLBAR_H);
        let y = top + tool_h - 5.0 * s;
        // find from hits
        let want = if which == 0 { Act::CompEntry } else { Act::NetEntry };
        for h in &self.hits {
            if h.act == want {
                return (h.x, y, (h.w + 18.0 * s).max(200.0 * s));
            }
        }
        (0.0, y, 200.0 * s)
    }

    fn open_entry_popup(&mut self, which: u8, all: bool) {
        let (x, y, w) = self.entry_geom(which);
        let Some(b) = self.board() else { return };
        let (names, text) = if which == 0 { (b.comp_names.clone(), b.comp.text.clone()) } else { (b.net_names.clone(), b.net.text.clone()) };
        let items = if all { names } else { candidates(&names, &text) };
        if items.is_empty() {
            self.popup = None;
            return;
        }
        let cur = text;
        let cur_s: &str = if all { cur.as_str() } else { "" };
        self.open_popup(which, items, x, y, w, cur_s);
        if !all {
            if let Some(p) = self.popup.as_mut() {
                p.sel = None;
            }
        }
    }

    fn commit_comp(&mut self, text: &str) {
        let Some(b) = self.board() else { return };
        if let Some(ci) = b.find_comp(text) {
            b.view.select_comp(Some(ci), true);
            let name = b.view.board.components[ci].refdes.clone();
            b.comp.set(&name);
            b.info_tab = 0;
        }
        self.popup = None;
    }

    fn commit_net(&mut self, text: &str) {
        let Some(b) = self.board() else { return };
        if let Some(n) = b.find_net(text) {
            b.view.set_net(Some(n));
            let name = b.view.board.nets[n].clone();
            b.net.set(&name);
            b.info_tab = 1;
            b.sync_panels();
            b.rebuild_net_now();
            b.scroll[1] = 0.0;
        }
        self.popup = None;
    }

    fn popup_commit(&mut self, idx: usize) {
        let Some(p) = self.popup.take() else { return };
        let Some(item) = p.items.get(idx).cloned() else { return };
        match p.which {
            0 => self.commit_comp(&item),
            1 => self.commit_net(&item),
            2 => {
                if idx < self.tabs.len() {
                    self.cur = idx;
                    if idx == 0 {
                        self.refresh_home();
                    }
                    self.focus = None;
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ input

    /// Returns true when the screen needs repainting.
    pub fn mouse_move(&mut self, x: f64, y: f64) -> bool {
        let old = self.mouse;
        self.mouse = (x as f32, y as f32);
        // something lights up or goes dark
        let mut changed = self.hot.borrow().iter().any(|&r| inside_rect(old, r) != inside_rect(self.mouse, r));
        // scrollbar thumb drag
        if let Some((id, grab)) = self.thumb {
            if let Some(t) = self.thumbs.get(id as usize).copied().flatten() {
                let (_tx, _ty, th, track_y, track_h, max_scroll) = (t[0], t[1], t[2], t[3], t[4], t[5]);
                let frac = ((self.mouse.1 - grab - track_y) / (track_h - th).max(1.0)).clamp(0.0, 1.0);
                self.set_scroll(id, frac * max_scroll);
            }
            return true;
        }
        if let Some((sx, pw0)) = self.sash_drag {
            let dx = (sx - x) / self.s;
            self.panel_w = pw0 + dx;
            return true;
        }
        if let Some((idx, grab, sx, moved)) = self.tab_drag {
            if !moved && (self.mouse.0 - sx).abs() > 5.0 * self.s as f32 {
                self.tab_drag = Some((idx, grab, sx, true));
            }
            let fx = self.mouse.0;
            let dragged = matches!(self.tab_drag, Some((_, _, _, true)));
            self.drag_tab_to(fx);
            return changed || dragged;
        }
        if let Some(panel) = self.row_drag {
            let row = match self.hit_at(self.mouse.0, self.mouse.1) {
                Some(Act::CompRow(i)) if panel == 0 => Some(i),
                Some(Act::NetRow(i)) if panel == 1 => Some(i),
                _ => None,
            };
            if let Some(i) = row {
                if let Some(Tab::Board(b)) = self.tabs.get_mut(self.cur) {
                    if let Some((p, a, _)) = b.sel_rows {
                        if p == panel {
                            changed |= b.sel_rows != Some((p, a, i));
                            b.sel_rows = Some((p, a, i));
                        }
                    }
                }
            }
            return changed;
        }
        let s = self.s;
        if let Some(Tab::Board(b)) = self.tabs.get_mut(self.cur) {
            let (cx0, cy0, cw, ch) = b.last_canvas;
            let (lx, ly) = (x - cx0 as f64, y - cy0 as f64);
            let in_canvas = lx >= 0.0 && ly >= 0.0 && lx < cw as f64 && ly < ch as f64;
            b.mouse = (lx, ly);
            let _ = s;
            if let Some(d) = b.drag.as_mut() {
                let (dx, dy) = (lx - d.sx, ly - d.sy);
                if !d.moved && (dx * dx + dy * dy).sqrt() > crate::canvas::DRAG_THRESHOLD {
                    d.moved = true;
                }
                if d.moved {
                    b.view.pan_x = d.pan_x + dx;
                    b.view.pan_y = d.pan_y + dy;
                    changed = true;
                }
                b.hover = None;
            } else if in_canvas {
                b.hover = b.view.hover_hit(lx, ly);
            } else {
                b.hover = None;
            }
            // a tooltip follows the pointer, appears or disappears
            if b.view.hover_enabled && b.drag.is_none() {
                changed |= b.tip_shown || b.hover.is_some() || (in_canvas && b.view.test_hit(lx, ly).is_some());
            } else {
                changed |= b.tip_shown;
            }
        }
        changed
    }

    fn set_scroll(&mut self, id: u8, v: f32) {
        match id {
            0 | 1 => {
                if let Some(b) = self.board() {
                    b.scroll[id as usize] = v;
                }
            }
            2 => {
                if let Some(p) = self.popup.as_mut() {
                    p.scroll = v;
                }
            }
            _ => {}
        }
    }

    fn get_scroll(&mut self, id: u8) -> f32 {
        match id {
            0 | 1 => self.board().map(|b| b.scroll[id as usize]).unwrap_or(0.0),
            2 => self.popup.as_ref().map(|p| p.scroll).unwrap_or(0.0),
            _ => 0.0,
        }
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<Act> {
        self.hits.iter().rev().find(|h| inside(x, y, h)).map(|h| h.act)
    }

    pub fn mouse_down(&mut self, x: f64, y: f64, button: u8) {
        let (fx, fy) = (x as f32, y as f32);
        self.mouse = (fx, fy);
        let act = self.hit_at(fx, fy);
        if let Some((which, _, _)) = self.ctx_menu {
            match act {
                Some(Act::CtxArea) => return,
                Some(Act::CtxCopy) | Some(Act::CtxPaste) => {
                    if button == 0 {
                        self.ctx_menu = None;
                        if act == Some(Act::CtxCopy) {
                            self.entry_copy(which, false);
                        } else {
                            self.entry_paste(which);
                        }
                    }
                    return;
                }
                _ => self.ctx_menu = None,
            }
        }
        if button == 1 && matches!(act, Some(Act::CompEntry) | Some(Act::NetEntry)) {
            let which = if act == Some(Act::CompEntry) { 0 } else { 1 };
            self.popup = None;
            self.focus = Some(which);
            self.ctx_menu = Some((which, fx, fy));
            return;
        }
        // clicking anywhere outside an open popup closes it (the entry
        // or drop button then handles the click itself)
        if self.popup.is_some() {
            let keep = matches!(act, Some(Act::PopupItem(_)) | Some(Act::PopupArea) | Some(Act::Thumb(2)) | Some(Act::Track(2)));
            if !keep {
                self.popup = None;
                if matches!(act, Some(Act::CompDrop) | Some(Act::NetDrop) | Some(Act::TabList)) {
                    // toggling: the click that closed it should not reopen
                    return;
                }
            }
        }
        let Some(act) = act else {
            self.focus = None;
            return;
        };
        if button != 0 {
            return;
        }
        if !matches!(act, Act::CompEntry | Act::NetEntry) {
            if !matches!(act, Act::PopupItem(_) | Act::PopupArea | Act::Track(2) | Act::Thumb(2)) {
                self.focus = None;
            }
        }
        match act {
            Act::TabList => self.toggle_tab_list(),
            Act::Tab(i) => {
                if i >= 1 && i < self.tab_rects.len() {
                    self.tab_drag = Some((i, fx - self.tab_rects[i].0, fx, false));
                }
                if i < self.tabs.len() {
                    self.cur = i;
                    if i == 0 {
                        self.refresh_home();
                    }
                    self.popup = None;
                    self.focus = None;
                }
            }
            Act::Close(i) => self.close_tab(i),
            Act::CompEntry | Act::NetEntry => {
                let which = if act == Act::CompEntry { 0 } else { 1 };
                self.focus = Some(which);
                let px = 12.0 * self.s as f32;
                let ex = self.hits.iter().find(|h| h.act == act).map(|h| h.x).unwrap_or(0.0);
                let text = self.board().map(|b| if which == 0 { b.comp.text.clone() } else { b.net.text.clone() }).unwrap_or_default();
                let mut pos = text.chars().count();
                let rel = fx - ex - 4.0 * self.s as f32;
                let mut acc = String::new();
                for (i, ch) in text.chars().enumerate() {
                    let w0 = self.fonts.width(&acc, px, Style::Regular);
                    acc.push(ch);
                    let w1 = self.fonts.width(&acc, px, Style::Regular);
                    if rel < (w0 + w1) / 2.0 {
                        pos = i;
                        break;
                    }
                }
                let now = Instant::now();
                let dbl = matches!(self.last_entry_click, Some((w, t0)) if w == which && now.duration_since(t0).as_millis() < 500);
                self.last_entry_click = if dbl { None } else { Some((which, now)) };
                if let Some(b) = self.board() {
                    let e = if which == 0 { &mut b.comp } else { &mut b.net };
                    if dbl {
                        e.select_all();
                    } else {
                        e.cur = pos;
                        e.anchor = None;
                    }
                }
            }
            Act::CompDrop | Act::NetDrop => {
                let which = if act == Act::CompDrop { 0 } else { 1 };
                self.focus = Some(which);
                self.open_entry_popup(which, true);
            }
            Act::PopupItem(i) => self.popup_commit(i),
            Act::PopupArea => {}
            Act::CtxCopy | Act::CtxPaste | Act::CtxArea => {}
            Act::Mirror => self.on_board(|b| b.view.toggle_mirror()),
            Act::RotL => self.on_board(|b| b.view.rotate(1)),
            Act::RotR => self.on_board(|b| b.view.rotate(-1)),
            Act::Reset => self.on_board(|b| b.view.reset_view()),
            Act::Tooltip => self.on_board(|b| b.view.hover_enabled = !b.view.hover_enabled),
            Act::Pads => self.on_board(toggle_pads),
            Act::Tests => self.on_board(toggle_tests),
            Act::Lines => self.on_board(|b| {
                b.view.show_lines = !b.view.show_lines;
                b.view.show_line1 = false;
            }),
            Act::Line1 => self.on_board(|b| {
                b.view.show_line1 = !b.view.show_line1;
                b.view.show_lines = false;
            }),
            Act::Top => self.on_board(|b| b.view.set_layer(Layer::Top)),
            Act::Bottom => self.on_board(|b| b.view.set_layer(Layer::Bottom)),
            Act::InfoTab(i) => self.on_board(|b| b.info_tab = i),
            Act::CompRow(idx) | Act::NetRow(idx) => {
                let from_net = matches!(act, Act::NetRow(_));
                let panel = if from_net { 1 } else { 0 };
                self.row_drag = Some(panel);
                self.on_board(|b| {
                    let pi = if from_net { b.net_rows.get(idx).map(|r| r.pin_idx) } else { b.comp_rows.get(idx).map(|r| r.pin_idx) };
                    let Some(pi) = pi else { return };
                    b.head_sel = None;
                    if from_net {
                        let ci = b.view.board.pins[pi].comp as usize;
                        b.view.select_comp(Some(ci), false);
                        let name = b.view.board.components[ci].refdes.clone();
                        b.comp.set(&name);
                        b.view.select_pin(Some(pi), true);
                    } else {
                        b.view.select_pin(Some(pi), true);
                        b.sync_net_from_pin(pi);
                    }
                    // sync_net_from_pin may rebuild the Net list (clears its selection)
                    b.sel_rows = Some((panel, idx, idx));
                });
            }
            Act::Sort(panel, col) => self.on_board(|b| {
                b.sel_rows = None;
                if panel == 0 {
                    b.comp_sort = if b.comp_sort.0 == col { (col, !b.comp_sort.1) } else { (col, true) };
                    b.sort_comp();
                } else {
                    b.net_sort = if b.net_sort.0 == col { (col, !b.net_sort.1) } else { (col, true) };
                    b.sort_net();
                }
            }),
            Act::HeadSel(k) => self.on_board(|b| {
                b.head_sel = Some(k);
                b.sel_rows = None;
                if k == 0 {
                    b.view.zoom_to_selected();
                }
            }),
            Act::Canvas => {
                if let Some(Tab::Board(b)) = self.tabs.get_mut(self.cur) {
                    b.mouse = (x - b.last_canvas.0 as f64, y - b.last_canvas.1 as f64);
                    b.drag = Some(Drag { sx: b.mouse.0, sy: b.mouse.1, pan_x: b.view.pan_x, pan_y: b.view.pan_y, moved: false });
                }
            }
            Act::Sash => self.sash_drag = Some((x, self.panel_w)),
            Act::Thumb(id) => {
                if let Some(t) = self.thumbs.get(id as usize).copied().flatten() {
                    self.thumb = Some((id, fy - t[1]));
                }
            }
            Act::Track(id) => {
                if let Some(t) = self.thumbs.get(id as usize).copied().flatten() {
                    let page = t[4];
                    let cur = self.get_scroll(id);
                    self.set_scroll(id, if fy < t[1] { cur - page } else { cur + page });
                }
            }
            Act::Browse => {
                if let Some(p) = pick_file() {
                    self.open_path(p);
                }
            }
            Act::Recent(i) => {
                let mut open: Option<PathBuf> = None;
                if let Some(Tab::Home(h)) = self.tabs.get_mut(0) {
                    h.sel = i;
                    let now = Instant::now();
                    let dbl = matches!(h.last_click, Some((j, t)) if j == i && now.duration_since(t).as_millis() < 450);
                    h.last_click = Some((i, now));
                    if dbl {
                        if let Some((p, ok)) = h.rows.get(i) {
                            if *ok {
                                open = Some(p.clone());
                            } else {
                                self.notice = format!("{}: this recent entry no longer exists", p.display());
                            }
                        }
                    }
                }
                if let Some(p) = open {
                    self.open_path(p);
                }
            }
        }
    }

    fn on_board(&mut self, f: impl FnOnce(&mut BoardTab)) {
        if let Some(b) = self.board() {
            f(b);
        }
    }

    pub fn mouse_up(&mut self, x: f64, y: f64) {
        self.thumb = None;
        self.sash_drag = None;
        self.row_drag = None;
        self.tab_drag = None;
        let _ = (x, y);
        let mut result: Option<ClickResult> = None;
        if let Some(Tab::Board(b)) = self.tabs.get_mut(self.cur) {
            if let Some(d) = b.drag.take() {
                if !d.moved {
                    let (cx, cy) = b.mouse;
                    result = Some(b.view.click(cx, cy));
                }
            }
        }
        if let Some(r) = result {
            self.focus = None;
            self.after_click(r);
        }
    }

    fn after_click(&mut self, r: ClickResult) {
        let Some(b) = self.board() else { return };
        match r {
            ClickResult::Component(ci) => {
                let name = b.view.board.components[ci].refdes.clone();
                b.comp.set(&name);
                b.info_tab = 0;
            }
            ClickResult::Pin(pi) => {
                let ci = b.view.board.pins[pi].comp as usize;
                let name = b.view.board.components[ci].refdes.clone();
                b.comp.set(&name);
                b.sync_net_from_pin(pi);
            }
            ClickResult::Blank => {
                b.comp.set("");
                b.net.set("");
            }
            _ => {}
        }
    }

    pub fn wheel(&mut self, x: f64, y: f64, notches: f64) {
        let (fx, fy) = (x as f32, y as f32);
        if self.popup.is_some() {
            let rh = ROW_H * self.s as f32;
            if let Some(p) = self.popup.as_mut() {
                p.scroll -= notches as f32 * 3.0 * rh;
            }
            return;
        }
        if fy < self.u(TAB_H) {
            self.tab_scroll -= notches as f32 * 60.0 * self.s as f32;
            return;
        }
        match self.hit_at(fx, fy) {
            Some(Act::Canvas) => {
                if let Some(Tab::Board(b)) = self.tabs.get_mut(self.cur) {
                    let (lx, ly) = (x - b.last_canvas.0 as f64, y - b.last_canvas.1 as f64);
                    b.view.zoom_at(lx, ly, WHEEL_FACTOR.powf(notches));
                    let _ = MAX_ZOOM;
                    b.mouse = (lx, ly);
                    b.hover = b.view.hover_hit(lx, ly);
                }
            }
            Some(Act::CompRow(_)) | Some(Act::Track(0)) | Some(Act::Thumb(0)) => {
                let rh = ROW_H * self.s as f32;
                self.on_board(|b| b.scroll[0] -= notches as f32 * 3.0 * rh);
            }
            Some(Act::NetRow(_)) | Some(Act::Track(1)) | Some(Act::Thumb(1)) => {
                let rh = ROW_H * self.s as f32;
                self.on_board(|b| b.scroll[1] -= notches as f32 * 3.0 * rh);
            }
            Some(Act::Recent(_)) | None if self.cur == 0 => {
                let rh = 22.0 * self.s as f32;
                self.scroll_misc[1] -= notches as f32 * 3.0 * rh;
            }
            _ => {}
        }
    }

    /// Keyboard. `text` is the typed text (empty for non-printing keys).
    pub fn key(&mut self, named: Option<NamedK>, text: &str, ctrl: bool, shift: bool) {
        self.ctx_menu = None;
        if named == Some(NamedK::Escape) && self.notice.starts_with(INTERNAL_ERROR) {
            self.notice.clear();
        }
        // ---- app-wide shortcuts ----
        if ctrl {
            match named {
                Some(NamedK::Tab) => {
                    self.switch_tab(if shift { -1 } else { 1 });
                    return;
                }
                Some(NamedK::PageDown) => {
                    self.switch_tab(1);
                    return;
                }
                Some(NamedK::PageUp) => {
                    self.switch_tab(-1);
                    return;
                }
                _ => {}
            }
            match text.to_lowercase().as_str() {
                "o" => {
                    if let Some(p) = pick_file() {
                        self.open_path(p);
                    }
                    return;
                }
                "q" => {
                    self.quit = true;
                    return;
                }
                "w" => {
                    if self.cur == 0 {
                        self.quit = true;
                    } else {
                        let c = self.cur;
                        self.close_tab(c);
                    }
                    return;
                }
                _ => {}
            }
            let k = text.to_lowercase();
            if let Some(which) = self.focus {
                // text boxes: select all / copy / cut / paste through the clipboard
                match k.as_str() {
                    "a" => {
                        if let Some(b) = self.board() {
                            if which == 0 { b.comp.select_all() } else { b.net.select_all() }
                        }
                    }
                    "c" | "x" => self.entry_copy(which, k == "x"),
                    "v" => self.entry_paste(which),
                    _ => {}
                }
            } else if self.cur != 0 {
                // list panels: copy the selected text / rows, select all rows
                match k.as_str() {
                    "c" => {
                        let t = match self.tabs.get(self.cur) {
                            Some(Tab::Board(b)) => b.panel_copy_text(),
                            _ => None,
                        };
                        if let Some(t) = t {
                            clip::set_text(&t);
                        }
                    }
                    "a" => self.on_board(|b| {
                        b.head_sel = None;
                        let (panel, n) = if b.info_tab == 0 { (0u8, b.comp_rows.len()) } else { (1u8, b.net_rows.len()) };
                        if n > 0 {
                            b.sel_rows = Some((panel, 0, n - 1));
                        }
                    }),
                    _ => {}
                }
            }
            return;
        }
        // ---- Recent Files page ----
        if self.cur == 0 {
            let mut open = None;
            if let Some(Tab::Home(h)) = self.tabs.get_mut(0) {
                match named {
                    Some(NamedK::Down) => h.sel = (h.sel + 1).min(h.rows.len().saturating_sub(1)),
                    Some(NamedK::Up) => h.sel = h.sel.saturating_sub(1),
                    Some(NamedK::Enter) => {
                        if let Some((p, ok)) = h.rows.get(h.sel) {
                            if *ok {
                                open = Some(p.clone());
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let Some(p) = open {
                self.open_path(p);
            }
            return;
        }
        // ---- text entry focused ----
        if let Some(which) = self.focus {
            self.entry_key(which, named, text);
            return;
        }
        // ---- hotkeys ----
        let key = match named {
            Some(NamedK::Space) => " ".to_string(),
            _ => text.to_lowercase(),
        };
        match (named, key.as_str()) {
            (Some(NamedK::Escape), _) => self.on_board(|b| {
                b.sel_rows = None;
                b.head_sel = None;
            }),
            (Some(NamedK::Home), _) => self.on_board(|b| b.view.reset_view()),
            (_, " ") => self.on_board(|b| {
                let l = if b.view.layer == Layer::Top { Layer::Bottom } else { Layer::Top };
                b.view.set_layer(l);
            }),
            (_, "l") => self.on_board(|b| {
                let l = if b.view.layer == Layer::Top { Layer::Bottom } else { Layer::Top };
                b.view.set_layer(l);
            }),
            (_, "p") => self.on_board(toggle_pads),
            (_, "i") => self.on_board(|b| b.view.hover_enabled = !b.view.hover_enabled),
            (_, "m") => self.on_board(|b| b.view.toggle_mirror()),
            (_, "r") => self.on_board(|b| b.view.rotate(1)),
            _ => {}
        }
    }

    fn entry_key(&mut self, which: u8, named: Option<NamedK>, text: &str) {
        let popup_open = self.popup.is_some();
        let mut changed = false;
        match named {
            Some(NamedK::Escape) => {
                if popup_open {
                    self.popup = None;
                } else {
                    self.focus = None;
                }
                return;
            }
            Some(NamedK::Enter) => {
                let sel = self.popup.as_ref().and_then(|p| p.sel);
                if let (true, Some(i)) = (popup_open, sel) {
                    self.popup_commit(i);
                } else {
                    let t = self.board().map(|b| if which == 0 { b.comp.text.clone() } else { b.net.text.clone() }).unwrap_or_default();
                    if which == 0 { self.commit_comp(&t) } else { self.commit_net(&t) }
                }
                return;
            }
            Some(NamedK::Down) | Some(NamedK::Up) => {
                if !popup_open {
                    self.open_entry_popup(which, false);
                    if self.popup.is_none() {
                        self.open_entry_popup(which, true);
                    }
                }
                let rh = ROW_H * self.s as f32;
                if let Some(p) = self.popup.as_mut() {
                    let n = p.items.len();
                    if n > 0 {
                        let i = match (p.sel, named) {
                            (None, _) => 0,
                            (Some(i), Some(NamedK::Down)) => (i + 1).min(n - 1),
                            (Some(i), _) => i.saturating_sub(1),
                        };
                        p.sel = Some(i);
                        let top = p.scroll;
                        let vis = POPUP_H * self.s as f32 - 2.0;
                        let y0 = i as f32 * rh;
                        if y0 < top {
                            p.scroll = y0;
                        } else if y0 + rh > top + vis {
                            p.scroll = y0 + rh - vis;
                        }
                    }
                }
                return;
            }
            Some(NamedK::Tab) => {
                self.focus = Some(1 - which);
                self.popup = None;
                return;
            }
            _ => {}
        }
        let Some(b) = self.board() else { return };
        let e = if which == 0 { &mut b.comp } else { &mut b.net };
        match named {
            Some(NamedK::Backspace) => {
                e.backspace();
                changed = true;
            }
            Some(NamedK::Delete) => {
                e.delete();
                changed = true;
            }
            Some(NamedK::Left) => {
                e.cur = match e.sel_range() { Some((a, _)) => a, None => e.cur.saturating_sub(1) };
                e.anchor = None;
            }
            Some(NamedK::Right) => {
                e.cur = match e.sel_range() { Some((_, b)) => b, None => (e.cur + 1).min(e.text.chars().count()) };
                e.anchor = None;
            }
            Some(NamedK::Home) => {
                e.cur = 0;
                e.anchor = None;
            }
            Some(NamedK::End) => {
                e.cur = e.text.chars().count();
                e.anchor = None;
            }
            Some(NamedK::Space) => {
                e.insert(" ");
                changed = true;
            }
            _ => {
                let t: String = text.chars().filter(|c| !c.is_control()).collect();
                if !t.is_empty() {
                    e.insert(&t);
                    changed = true;
                }
            }
        }
        if changed {
            self.open_entry_popup(which, false);
        }
    }

    pub fn dropped(&mut self, p: PathBuf) {
        self.open_path(p);
    }
}

fn inside_rect(p: (f32, f32), r: [f32; 4]) -> bool {
    p.0 >= r[0] && p.0 < r[0] + r[2] && p.1 >= r[1] && p.1 < r[1] + r[3]
}

fn toggle_tests(b: &mut BoardTab) {
    b.tests = !b.tests;
    b.view.show_tests = b.tests;
}

fn toggle_pads(b: &mut BoardTab) {
    b.pads = !b.pads;
    b.view.show_all_pins = b.pads;
}

fn draw_tooltip(pm: &mut PixmapMut, fonts: &mut Fonts, header: &str, lines: &[String], mx: f32, my: f32, s: f32, max_w: f32) {
    let px = 12.0 * s;
    let pad = 6.0 * s;
    let lh = fonts.line_height(px, Style::Regular) + 1.0;
    let mut w = fonts.width(header, px, Style::Bold);
    for l in lines {
        if l != TIP_RULE {
            w = w.max(fonts.width(l, px, Style::Regular));
        }
    }
    let h = lh * (lines.len() as f32 + 1.0) + 2.0 * pad;
    let w = w + 2.0 * pad;
    let mut x = mx + 16.0 * s;
    let mut y = my + 16.0 * s;
    if x + w > max_w {
        x = (mx - w - 8.0 * s).max(0.0);
    }
    if y + h > pm.height() as f32 {
        y = (my - h - 8.0 * s).max(0.0);
    }
    gfx::fill_rect(pm, x, y, w, h, 0xFFFFE1);
    gfx::stroke_rect(pm, x + 0.5, y + 0.5, w - 1.0, h - 1.0, 0x000000);
    text_mid(fonts, pm, header, x + pad, y + pad + lh / 2.0, px, 0x000000, Style::Bold);
    for (i, l) in lines.iter().enumerate() {
        let cy = y + pad + lh * (i as f32 + 1.5);
        if l == TIP_RULE {
            gfx::hline(pm, x + pad, cy.round(), w - 2.0 * pad, 0x808080);
        } else {
            text_mid(fonts, pm, l, x + pad, cy, px, 0x000000, Style::Regular);
        }
    }
}

const INTERNAL_ERROR: &str = "Internal error";

/// Message and source position of the latest panic (there is no console).
static LAST_PANIC: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let text = info.to_string().replace(['\r', '\n'], " ");
        if let Ok(mut m) = LAST_PANIC.lock() {
            *m = text;
        }
    }));
}

/// The main window, so that the "Open" dialog stays in front of it.
static OWNER_WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

#[cfg(windows)]
pub fn set_owner_window(hwnd: isize) {
    OWNER_WINDOW.store(hwnd, std::sync::atomic::Ordering::Relaxed);
}

// ---- native "Open" dialog (no extra crate) --------------------------------

#[cfg(windows)]
fn pick_file() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    #[repr(C)]
    #[allow(non_snake_case)]
    struct OpenFileNameW {
        lStructSize: u32,
        hwndOwner: isize,
        hInstance: isize,
        lpstrFilter: *const u16,
        lpstrCustomFilter: *mut u16,
        nMaxCustFilter: u32,
        nFilterIndex: u32,
        lpstrFile: *mut u16,
        nMaxFile: u32,
        lpstrFileTitle: *mut u16,
        nMaxFileTitle: u32,
        lpstrInitialDir: *const u16,
        lpstrTitle: *const u16,
        Flags: u32,
        nFileOffset: u16,
        nFileExtension: u16,
        lpstrDefExt: *const u16,
        lCustData: isize,
        lpfnHook: isize,
        lpTemplateName: *const u16,
        pvReserved: *mut core::ffi::c_void,
        dwReserved: u32,
        FlagsEx: u32,
    }
    #[link(name = "comdlg32")]
    extern "system" {
        fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
    }
    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }
    // "desc\0pattern\0desc\0pattern\0\0"
    let mut filter: Vec<u16> = Vec::new();
    for part in [
        "Board files",
        "*.bdv;*.brd;*.brd2;*.gr;*.cad;*.bv;*.pcb;*.fz;*.tvw;*.asc",
        "All files",
        "*.*",
    ] {
        filter.extend(std::ffi::OsStr::new(part).encode_wide());
        filter.push(0);
    }
    filter.push(0);
    let title = wide("Open board file");
    let mut file = vec![0u16; 4096];
    let mut ofn: OpenFileNameW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OpenFileNameW>() as u32;
    ofn.hwndOwner = OWNER_WINDOW.load(std::sync::atomic::Ordering::Relaxed);
    ofn.lpstrFilter = filter.as_ptr();
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = file.as_mut_ptr();
    ofn.nMaxFile = file.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    // OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER | OFN_NOCHANGEDIR
    ofn.Flags = 0x0000_1000 | 0x0000_0800 | 0x0008_0000 | 0x0000_0008;
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let len = file.iter().position(|&c| c == 0).unwrap_or(0);
    if len == 0 {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&file[..len])))
}

#[cfg(not(windows))]
fn pick_file() -> Option<PathBuf> {
    None
}
