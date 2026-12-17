// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! The window contents: tab strip, toolbar, board canvas, Component/Net
//! info panels, status bar, Recent Files page. Everything is drawn by hand
//! on one pixmap (immediate mode) and hit-tested against the list of
//! clickable rectangles produced by the last draw. This mirrors the Tk UI
//! in `src/viewer.py`, `src/ui_panels.py` and `src/tab_bar.py`.

use crate::canvas::{BoardView, ClickResult, MAX_ZOOM, WHEEL_FACTOR};
use crate::gfx;
use crate::text::{Fonts, Style};
use bv_core::{Layer, NO_NET};
use std::path::{Path, PathBuf};
use std::time::Instant;
use tiny_skia::{Pixmap, PixmapPaint, Transform};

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
const ROW_SEL: u32 = 0xFF7B9C;
const ROW_BOTTOM_TEXT: u32 = 0x8A2A22;

const TAB_H: f32 = 30.0;
const TOOLBAR_H: f32 = 36.0;
const STATUS_H: f32 = 22.0;
const SASH_W: f32 = 5.0;
const ROW_H: f32 = 18.0;
const POPUP_H: f32 = 180.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Tab(usize),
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
    Measure,
    Traces,
    LayerBox,
    InfoTab(u8),
    CompRow(usize),
    NetRow(usize),
    Canvas,
    Sash,
    Browse,
    Recent(usize),
    Thumb(u8),
    Track(u8),
    PopupArea,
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
    which: u8, // 0 component, 1 net, 2 layer
    items: Vec<String>,
    sel: Option<usize>,
    x: f32,
    y: f32,
    w: f32,
    scroll: f32,
}

struct NetRow {
    refdes: String,
    pin: String,
    layer: char,
    device: String,
    shape: String,
    pin_idx: usize,
    bottom: bool,
}

struct CompRow {
    pin: String,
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
    comp_head: Vec<(String, bool)>,
    comp_rows: Vec<CompRow>,
    net_title: String,
    net_meta: String,
    net_rows: Vec<NetRow>,
    panels_key: (Option<usize>, Option<usize>, Option<usize>),
    scroll: [f32; 2],
    pads: bool,
    traces: bool,
    canvas_pm: Option<Pixmap>,
    drag: Option<Drag>,
    hover: Option<(usize, usize)>,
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
    sash_drag: Option<(f64, f64)>,
    thumb: Option<(u8, f32)>,
    thumbs: [Option<[f32; 6]>; 3], // x, y, h, track_y, track_h, (content-view)
    pub notice: String,
    pub quit: bool,
    recent: Vec<String>,
    scroll_misc: [f32; 2], // popup, home
    last_entry_click: Option<(u8, Instant)>,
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

fn text_mid(fonts: &mut Fonts, pm: &mut Pixmap, s: &str, x: f32, cy: f32, px: f32, rgb: u32, st: Style) {
    let (a, d) = fonts.ascent_descent(px, st);
    fonts.draw(pm, s, x, (cy + (a - d) / 2.0).round(), px, rgb, st);
}

fn text_right(fonts: &mut Fonts, pm: &mut Pixmap, s: &str, xr: f32, cy: f32, px: f32, rgb: u32, st: Style) {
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
            comp_head: Vec::new(),
            comp_rows: Vec::new(),
            net_title: String::new(),
            net_meta: String::new(),
            net_rows: Vec::new(),
            panels_key: (None, None, None),
            scroll: [0.0, 0.0],
            pads: true,
            traces: false,
            canvas_pm: None,
            drag: None,
            hover: None,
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
        self.comp_head.clear();
        self.comp_rows.clear();
        let Some(ci) = self.view.sel_comp else { return };
        let b = &self.view.board;
        let c = &b.components[ci];
        self.comp_head.push((c.refdes.clone(), true));
        self.comp_head.push((format!("  shape: {}", c.shape), false));
        self.comp_head.push((format!("  device: {}", c.device), false));
        let pins = b.comp_pins(c);
        let mut rows: Vec<CompRow> = Vec::new();
        for (k, p) in pins.iter().enumerate() {
            if p.net != NO_NET {
                rows.push(CompRow { pin: p.name.clone(), net: b.nets[p.net as usize].clone(), pin_idx: c.pin_start as usize + k });
            }
        }
        if rows.is_empty() {
            for (k, p) in pins.iter().enumerate() {
                rows.push(CompRow { pin: p.name.clone(), net: "\u{2014}".to_string(), pin_idx: c.pin_start as usize + k });
            }
        }
        rows.sort_by(|a, b| pin_sort_key(&a.pin).cmp(&pin_sort_key(&b.pin)));
        self.comp_rows = rows;
    }

    fn rebuild_net(&mut self) {
        self.net_rows.clear();
        self.net_title.clear();
        self.net_meta.clear();
        let Some(n) = self.view.sel_net else { return };
        let b = &self.view.board;
        self.net_title = format!("Net: {}", b.nets[n]);
        let mut comps = std::collections::HashSet::new();
        let (mut top, mut bot) = (0, 0);
        let mut rows = Vec::new();
        for &pi in &b.net_pins[n] {
            let p = &b.pins[pi as usize];
            let c = &b.components[p.comp as usize];
            if comps.insert(p.comp) {
                if c.layer == Layer::Top {
                    top += 1;
                } else {
                    bot += 1;
                }
            }
            rows.push(NetRow {
                refdes: c.refdes.clone(),
                pin: p.name.clone(),
                layer: if c.layer == Layer::Top { 'T' } else { 'B' },
                device: c.device.clone(),
                shape: c.shape.clone(),
                pin_idx: pi as usize,
                bottom: c.layer == Layer::Bottom,
            });
        }
        self.net_meta = format!("{} pin(s) on {} component(s) \u{2014} {} top / {} bottom", rows.len(), comps.len(), top, bot);
        rows.sort_by(|a, b2| {
            (a.refdes.as_str(), pin_sort_key(&a.pin)).cmp(&(b2.refdes.as_str(), pin_sort_key(&b2.pin)))
        });
        self.net_rows = rows;
    }

    fn status(&self) -> String {
        let b = &self.view.board;
        let top = b.components.iter().filter(|c| c.layer == Layer::Top).count();
        let bot = b.components.len() - top;
        let mut s = format!(
            "layer: {}   components: {} ({} TOP / {} BOTTOM)   nets: {}",
            self.view.layer.as_str(),
            b.components.len(),
            top,
            bot,
            b.nets.len()
        );
        if let Some(ci) = self.view.sel_comp {
            s.push_str(&format!("   selected: {}", b.components[ci].refdes));
            if let Some(pi) = self.view.sel_pin {
                s.push_str(&format!(" pin {}", b.pins[pi].name));
            }
        }
        if self.pads {
            s.push_str("   pads: always shown");
        }
        if self.view.measure_mode {
            s.push_str(&format!("   [{}]", self.view.measure_status_text()));
        }
        s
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
                self.scroll[1] = (r as f32 * ROW_H - 60.0).max(0.0);
            }
        }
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
            sash_drag: None,
            thumb: None,
            thumbs: [None; 3],
            notice: String::new(),
            quit: false,
            recent: load_recent(),
            scroll_misc: [0.0, 0.0],
            last_entry_click: None,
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

    pub fn draw(&mut self, pm: &mut Pixmap) {
        pm.fill(tiny_skia::Color::from_rgba8(0xF0, 0xF0, 0xF0, 255));
        self.hits.clear();
        self.thumbs = [None; 3];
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
    }

    fn hovered(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.mouse.0 >= x && self.mouse.0 < x + w && self.mouse.1 >= y && self.mouse.1 < y + h
    }

    fn draw_tabbar(&mut self, pm: &mut Pixmap) {
        let s = self.s as f32;
        let (w, h) = (self.w, self.u(TAB_H));
        gfx::fill_rect(pm, 0.0, 0.0, w, h, BAR_BG);
        gfx::hline(pm, 0.0, h - 1.0, w, BORDER);
        let px = 12.0 * s;
        let n = self.tabs.len();
        let mut x = 2.0 * s;
        let (ty, th) = (3.0 * s, h - 3.0 * s);
        for i in 0..n {
            let (label, closable) = match &self.tabs[i] {
                Tab::Home(_) => ("Recent Files".to_string(), false),
                Tab::Board(b) => (b.name.clone(), true),
            };
            let pad = 10.0 * s;
            let close_w = if closable { 22.0 * s } else { 0.0 };
            let max_w = 220.0 * s;
            let min_w = 90.0 * s;
            let tw = self.fonts.width(&label, px, Style::Regular);
            let tab_w = (tw + 2.0 * pad + close_w).clamp(min_w, max_w);
            let sel = i == self.cur;
            let hov = self.hovered(x, ty, tab_w, th);
            let bg = if sel { TAB_SEL_BG } else if hov { TAB_HOVER_BG } else { TAB_BG };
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
            self.hits.push(Hit { x, y: ty, w: tab_w - close_w, h: th, act: Act::Tab(i) });
            if closable {
                let cx = x + tab_w - close_w;
                let chov = self.hovered(cx, ty + 4.0 * s, close_w - 4.0 * s, th - 8.0 * s);
                if chov {
                    gfx::fill_rect(pm, cx, ty + 5.0 * s, close_w - 5.0 * s, th - 10.0 * s, CLOSE_HOVER_BG);
                }
                let mid_x = cx + (close_w - 5.0 * s) / 2.0;
                let mid_y = ty + th / 2.0 + s;
                let d = 3.5 * s;
                let col = if chov { CLOSE_HOVER_FG } else { CLOSE_FG };
                gfx::line(pm, mid_x - d, mid_y - d, mid_x + d, mid_y + d, 1.2 * s, col, false);
                gfx::line(pm, mid_x - d, mid_y + d, mid_x + d, mid_y - d, 1.2 * s, col, false);
                self.hits.push(Hit { x: cx, y: ty, w: close_w, h: th, act: Act::Close(i) });
            }
            x += tab_w + 1.0;
        }
    }

    fn button(&mut self, pm: &mut Pixmap, label: &str, x: f32, y: f32, h: f32, on: bool, act: Act) -> f32 {
        let s = self.s as f32;
        let px = 12.0 * s;
        let w = self.fonts.width(label, px, Style::Regular) + 20.0 * s;
        let hov = self.hovered(x, y, w, h);
        let (bg, bd) = if hov { (BTN_HOVER_BG, BTN_HOVER_BORDER) } else if on { (BTN_ON_BG, BTN_HOVER_BORDER) } else { (BTN_BG, BTN_BORDER) };
        gfx::fill_rect(pm, x, y, w, h, bg);
        gfx::stroke_rect(pm, x + 0.5, y + 0.5, w - 1.0, h - 1.0, bd);
        let tw = self.fonts.width(label, px, Style::Regular);
        text_mid(&mut self.fonts, pm, label, x + (w - tw) / 2.0, y + h / 2.0, px, 0x000000, Style::Regular);
        self.hits.push(Hit { x, y, w, h, act });
        w
    }

    #[allow(clippy::too_many_arguments)]
    fn entry_box(&mut self, pm: &mut Pixmap, e: &Entry, hint: &str, x: f32, y: f32, w: f32, h: f32, focused: bool, act: Act) {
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

    fn drop_btn(&mut self, pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, act: Act) {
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

    fn draw_board(&mut self, pm: &mut Pixmap, top: f32) {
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
                (b.view.is_mirrored(), b.view.hover_enabled, b.pads, b.view.measure_mode, b.traces, b.view.layer),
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
        let labels: [(String, bool, Act); 8] = [
            (format!("Mirror: {}", onoff(flags.0)), flags.0, Act::Mirror),
            ("Rotate \u{21BA}".to_string(), false, Act::RotL),
            ("Rotate \u{21BB}".to_string(), false, Act::RotR),
            ("Reset view".to_string(), false, Act::Reset),
            (format!("Tooltip: {}", onoff(flags.1)), flags.1, Act::Tooltip),
            (format!("Pads: {}", onoff(flags.2)), flags.2, Act::Pads),
            (format!("Measure: {}", onoff(flags.3)), flags.3, Act::Measure),
            (format!("Traces: {}", onoff(flags.4)), flags.4, Act::Traces),
        ];
        let mut total = 0.0;
        for (l, _, _) in &labels {
            total += self.fonts.width(l, px, Style::Regular) + 20.0 * s + 4.0 * s;
        }
        let layer_w = 78.0 * s;
        total += 8.0 * s + self.fonts.width("Layer:", px, Style::Regular) + 6.0 * s + layer_w + 8.0 * s;
        let mut rx = (win_w - total).max(left_end);
        for (l, on, act) in labels.iter() {
            let w = self.button(pm, l, rx, by, bh, *on, *act);
            rx += w + 4.0 * s;
        }
        rx += 8.0 * s;
        text_mid(&mut self.fonts, pm, "Layer:", rx, top + tool_h / 2.0, px, 0x000000, Style::Regular);
        rx += self.fonts.width("Layer:", px, Style::Regular) + 6.0 * s;
        {
            let hov = self.hovered(rx, by, layer_w, bh);
            gfx::fill_rect(pm, rx, by, layer_w, bh, if hov { BTN_HOVER_BG } else { 0xFFFFFF });
            gfx::stroke_rect(pm, rx + 0.5, by + 0.5, layer_w - 1.0, bh - 1.0, if hov { BTN_HOVER_BORDER } else { ENTRY_BORDER });
            text_mid(&mut self.fonts, pm, flags.5.as_str(), rx + 6.0 * s, by + bh / 2.0, px, 0x000000, Style::Regular);
            let (cx, cy) = (rx + layer_w - 10.0 * s, by + bh / 2.0);
            let d = 3.5 * s;
            gfx::line(pm, cx - d, cy - d / 2.0, cx, cy + d / 2.0, 1.2 * s, 0x404040, false);
            gfx::line(pm, cx, cy + d / 2.0, cx + d, cy - d / 2.0, 1.2 * s, 0x404040, false);
            self.hits.push(Hit { x: rx, y: by, w: layer_w, h: bh, act: Act::LayerBox });
        }

        // ---- body -----
        let body_y = top + tool_h;
        let show_status = !self.notice.is_empty()
            || matches!(self.tabs.get(self.cur), Some(Tab::Board(b)) if b.view.measure_mode);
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
            let need = match &b.canvas_pm {
                Some(p) => p.width() != cw || p.height() != ch,
                None => true,
            };
            if need {
                b.canvas_pm = Pixmap::new(cw.max(1), ch.max(1));
            }
            if let Some(cpm) = b.canvas_pm.as_mut() {
                b.view.draw(cpm, &mut self.fonts);
                // tooltip
                if b.view.hover_enabled && !b.view.measure_mode && b.drag.as_ref().map(|d| !d.moved).unwrap_or(true) {
                    if let Some((ci, pi)) = b.hover {
                        let (hdr, lines) = b.view.tooltip_text(ci, pi);
                        draw_tooltip(cpm, &mut self.fonts, &hdr, &lines, b.mouse.0 as f32, b.mouse.1 as f32, s);
                    }
                }
                pm.draw_pixmap(0, body_y as i32, cpm.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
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

        // status bar: only shown for measure mode or a notice (errors)
        let st = match self.tabs.get(self.cur) {
            Some(Tab::Board(b)) if b.view.measure_mode => b.view.measure_status_text(),
            _ => String::new(),
        };
        let st = if self.notice.is_empty() { st } else { self.notice.clone() };
        if !st.is_empty() {
            let sy = win_h - status_h;
            gfx::fill_rect(pm, 0.0, sy, win_w, status_h, FACE);
            gfx::hline(pm, 0.0, sy, win_w, 0xA0A0A0);
            let st = self.fonts.ellipsize(&st, 12.0 * s, Style::Regular, win_w - 12.0 * s);
            text_mid(&mut self.fonts, pm, &st, 6.0 * s, sy + status_h / 2.0 + 1.0, 12.0 * s, 0x000000, Style::Regular);
        }
    }

    fn draw_panel(&mut self, pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32) {
        let s = self.s as f32;
        let px = 12.0 * s;
        let tab_h = 24.0 * s;
        gfx::fill_rect(pm, x, y, w, h, FACE);
        let Some(Tab::Board(b)) = self.tabs.get(self.cur) else { return };
        let info_tab = b.info_tab;
        // notebook tabs
        let mut tx = x + 2.0 * s;
        for (i, label) in ["Component", "Net"].iter().enumerate() {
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
    /// that row, number of visible rows).
    fn list_area(&mut self, pm: &mut Pixmap, id: u8, x: f32, y: f32, w: f32, h: f32, n: usize, scroll: &mut f32) -> (usize, f32, usize, f32) {
        let s = self.s as f32;
        let rh = ROW_H * s;
        let content = n as f32 * rh;
        let max_scroll = (content - h).max(0.0);
        *scroll = scroll.clamp(0.0, max_scroll);
        let first = (*scroll / rh) as usize;
        let off = first as f32 * rh - *scroll;
        let vis = ((h - off) / rh).ceil() as usize + 1;
        let mut sw = 0.0;
        if max_scroll > 0.0 {
            sw = 12.0 * s;
            let tx = x + w - sw;
            gfx::fill_rect(pm, tx, y, sw, h, 0xF0F0F0);
            let th = (h * h / content).clamp(20.0 * s, h);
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

    fn draw_comp_panel(&mut self, pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32) {
        let s = self.s as f32;
        let px = 12.0 * s;
        let lh = 16.0 * s;
        let (head, nrows, mut scroll, sel_pin) = {
            let Some(Tab::Board(b)) = self.tabs.get(self.cur) else { return };
            (b.comp_head.clone(), b.comp_rows.len(), b.scroll[0], b.view.sel_pin)
        };
        let mut cy = y + 4.0 * s;
        if head.is_empty() {
            text_mid(&mut self.fonts, pm, "Select a component", x + 6.0 * s, cy + lh / 2.0, px, 0x707070, Style::Regular);
            return;
        }
        for (t, bold) in &head {
            let st = if *bold { Style::Bold } else { Style::Regular };
            let t = self.fonts.ellipsize(t, px, st, w - 8.0 * s);
            text_mid(&mut self.fonts, pm, &t, x + 4.0 * s, cy + lh / 2.0, px, 0x000000, st);
            cy += lh;
        }
        cy += 4.0 * s;
        let title = if let Some(Tab::Board(b)) = self.tabs.get(self.cur) { format!("Pins ({})  click a row \u{2192} focus pin on canvas", b.comp_rows.len()) } else { String::new() };
        let t = self.fonts.ellipsize(&title, px, Style::Regular, w - 8.0 * s);
        text_mid(&mut self.fonts, pm, &t, x + 4.0 * s, cy + lh / 2.0, px, 0x404040, Style::Regular);
        cy += lh + 2.0 * s;
        // header
        let hh = 20.0 * s;
        gfx::fill_rect(pm, x + 1.0, cy, w - 2.0, hh, 0xF0F0F0);
        gfx::hline(pm, x + 1.0, cy + hh - 1.0, w - 2.0, 0xD9D9D9);
        let col2 = x + (w * 0.38).max(40.0 * s);
        text_mid(&mut self.fonts, pm, "Pin", x + 6.0 * s, cy + hh / 2.0, px, 0x000000, Style::Regular);
        text_mid(&mut self.fonts, pm, "Net", col2 + 6.0 * s, cy + hh / 2.0, px, 0x000000, Style::Regular);
        gfx::vline(pm, col2, cy, hh, 0xD9D9D9);
        cy += hh;
        let area_h = (y + h - cy - 2.0).max(10.0);
        let (first, off, vis, sw) = self.list_area(pm, 0, x + 1.0, cy, w - 2.0, area_h, nrows, &mut scroll);
        let rh = ROW_H * s;
        let mut hits: Vec<Hit> = Vec::new();
        {
            let Some(Tab::Board(b)) = self.tabs.get_mut(self.cur) else { return };
            b.scroll[0] = scroll;
            for k in 0..vis {
                let idx = first + k;
                if idx >= nrows {
                    break;
                }
                let ry = cy + off + k as f32 * rh;
                if ry + rh < cy || ry > cy + area_h {
                    continue;
                }
                let r = &b.comp_rows[idx];
                let selr = Some(r.pin_idx) == sel_pin;
                let (c0, c1) = (x + 1.0, x + w - 1.0 - sw);
                let hov = self.mouse.0 >= c0 && self.mouse.0 < c1 && self.mouse.1 >= ry.max(cy) && self.mouse.1 < (ry + rh).min(cy + area_h) && ry >= cy - 0.5;
                if selr {
                    gfx::fill_rect(pm, c0, ry, c1 - c0, rh, ROW_SEL);
                } else if hov {
                    gfx::fill_rect(pm, c0, ry, c1 - c0, rh, 0xE5F3FB);
                }
                let (col, st) = if selr { (0xFFFFFF, Style::MonoBold) } else { (0x000000, Style::Mono) };
                let p1 = self.fonts.ellipsize(&r.pin, px, st, col2 - x - 8.0 * s);
                let p2 = self.fonts.ellipsize(&r.net, px, st, c1 - col2 - 8.0 * s);
                text_mid(&mut self.fonts, pm, &p1, x + 6.0 * s, ry + rh / 2.0, px, col, st);
                text_mid(&mut self.fonts, pm, &p2, col2 + 6.0 * s, ry + rh / 2.0, px, col, st);
                let (hy, hh2) = (ry.max(cy), (ry + rh).min(cy + area_h) - ry.max(cy));
                if hh2 > 0.0 {
                    hits.push(Hit { x: c0, y: hy, w: c1 - c0, h: hh2, act: Act::CompRow(r.pin_idx) });
                }
            }
        }
        self.hits.extend(hits);
        // mask any row spill below the area
        gfx::fill_rect(pm, x + 1.0, y + h - 2.0, w - 2.0, 1.0, 0xFFFFFF);
    }

    fn draw_net_panel(&mut self, pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32) {
        let s = self.s as f32;
        let px = 12.0 * s;
        let (title, meta, nrows, mut scroll, sel_pin) = {
            let Some(Tab::Board(b)) = self.tabs.get(self.cur) else { return };
            (b.net_title.clone(), b.net_meta.clone(), b.net_rows.len(), b.scroll[1], b.view.sel_pin)
        };
        let mut cy = y + 4.0 * s;
        if title.is_empty() {
            text_mid(&mut self.fonts, pm, "Select a net", x + 6.0 * s, cy + 8.0 * s, px, 0x707070, Style::Regular);
            return;
        }
        let t = self.fonts.ellipsize(&title, 14.0 * s, Style::Bold, w - 8.0 * s);
        text_mid(&mut self.fonts, pm, &t, x + 4.0 * s, cy + 10.0 * s, 14.0 * s, 0x000000, Style::Bold);
        cy += 22.0 * s;
        let t = self.fonts.ellipsize(&meta, px, Style::Regular, w - 8.0 * s);
        text_mid(&mut self.fonts, pm, &t, x + 4.0 * s, cy + 8.0 * s, px, 0x404040, Style::Regular);
        cy += 20.0 * s;
        let hh = 20.0 * s;
        gfx::fill_rect(pm, x + 1.0, cy, w - 2.0, hh, 0xF0F0F0);
        gfx::hline(pm, x + 1.0, cy + hh - 1.0, w - 2.0, 0xD9D9D9);
        let cols = [("Component", 74.0f32), ("Pin", 46.0), ("L", 24.0), ("Device", 130.0), ("Shape", 160.0)];
        let mut cx = x + 1.0;
        let mut xs = [0.0f32; 5];
        for (i, (name, cw)) in cols.iter().enumerate() {
            xs[i] = cx;
            text_mid(&mut self.fonts, pm, name, cx + 5.0 * s, cy + hh / 2.0, px, 0x000000, Style::Regular);
            cx += cw * s;
            gfx::vline(pm, cx - 1.0, cy, hh, 0xD9D9D9);
        }
        cy += hh;
        let area_h = (y + h - cy - 2.0).max(10.0);
        let (first, off, vis, sw) = self.list_area(pm, 1, x + 1.0, cy, w - 2.0, area_h, nrows, &mut scroll);
        let rh = ROW_H * s;
        let mut hits: Vec<Hit> = Vec::new();
        {
            let Some(Tab::Board(b)) = self.tabs.get_mut(self.cur) else { return };
            b.scroll[1] = scroll;
            for k in 0..vis {
                let idx = first + k;
                if idx >= nrows {
                    break;
                }
                let ry = cy + off + k as f32 * rh;
                if ry + rh < cy || ry > cy + area_h {
                    continue;
                }
                let r = &b.net_rows[idx];
                let selr = Some(r.pin_idx) == sel_pin;
                let (c0, c1) = (x + 1.0, x + w - 1.0 - sw);
                let hov = self.mouse.0 >= c0 && self.mouse.0 < c1 && self.mouse.1 >= ry.max(cy) && self.mouse.1 < (ry + rh).min(cy + area_h);
                if selr {
                    gfx::fill_rect(pm, c0, ry, c1 - c0, rh, ROW_SEL);
                } else if hov {
                    gfx::fill_rect(pm, c0, ry, c1 - c0, rh, 0xE5F3FB);
                }
                let col = if selr { 0xFFFFFF } else if r.bottom { ROW_BOTTOM_TEXT } else { 0x000000 };
                let cells = [r.refdes.clone(), r.pin.clone(), r.layer.to_string(), r.device.clone(), r.shape.clone()];
                for (i, cell) in cells.iter().enumerate() {
                    let t = self.fonts.ellipsize(cell, px, Style::Regular, cols[i].1 * s - 8.0 * s);
                    if xs[i] < c1 {
                        text_mid(&mut self.fonts, pm, &t, xs[i] + 5.0 * s, ry + rh / 2.0, px, col, Style::Regular);
                    }
                }
                let (hy, hh2) = (ry.max(cy), (ry + rh).min(cy + area_h) - ry.max(cy));
                if hh2 > 0.0 {
                    hits.push(Hit { x: c0, y: hy, w: c1 - c0, h: hh2, act: Act::NetRow(r.pin_idx) });
                }
            }
        }
        self.hits.extend(hits);
    }

    fn draw_home(&mut self, pm: &mut Pixmap, top: f32) {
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
        self.button(pm, "Browse\u{2026}", lx, ly + lh + 10.0 * s, 26.0 * s, false, Act::Browse);
        if !self.notice.is_empty() {
            let t = self.fonts.ellipsize(&self.notice.clone(), px, Style::Regular, win_w - 140.0 * s);
            text_mid(&mut self.fonts, pm, &t, lx + 100.0 * s, ly + lh + 23.0 * s, px, 0xB42318, Style::Regular);
        }
    }

    fn draw_popup(&mut self, pm: &mut Pixmap) {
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
            let hov = self.mouse.0 >= x && self.mouse.0 < x + w - sw && self.mouse.1 >= ry.max(y + 1.0) && self.mouse.1 < (ry + rh).min(y + h - 1.0);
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
            let th = ((h - 2.0) * (h - 2.0) / content).clamp(20.0 * s, h - 2.0);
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
            _ => {
                if let Some(b) = self.board() {
                    b.view.set_layer(if item == "BOTTOM" { Layer::Bottom } else { Layer::Top });
                }
            }
        }
    }

    // ------------------------------------------------------------ input

    pub fn mouse_move(&mut self, x: f64, y: f64) {
        self.mouse = (x as f32, y as f32);
        // scrollbar thumb drag
        if let Some((id, grab)) = self.thumb {
            if let Some(t) = self.thumbs.get(id as usize).copied().flatten() {
                let (_tx, _ty, th, track_y, track_h, max_scroll) = (t[0], t[1], t[2], t[3], t[4], t[5]);
                let frac = ((self.mouse.1 - grab - track_y) / (track_h - th).max(1.0)).clamp(0.0, 1.0);
                self.set_scroll(id, frac * max_scroll);
            }
            return;
        }
        if let Some((sx, pw0)) = self.sash_drag {
            let dx = (sx - x) / self.s;
            self.panel_w = pw0 + dx;
            return;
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
                }
                b.hover = None;
            } else if in_canvas {
                if b.view.measure_mode {
                    if b.view.measure_pts.len() == 1 {
                        let p = b.view.unproject(lx, ly);
                        b.view.measure_hover = Some(p);
                    }
                    b.hover = None;
                } else {
                    b.hover = b.view.hover_hit(lx, ly);
                }
            } else {
                b.hover = None;
            }
        }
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
        // clicking anywhere outside an open popup closes it (the entry
        // or drop button then handles the click itself)
        if self.popup.is_some() {
            let keep = matches!(act, Some(Act::PopupItem(_)) | Some(Act::PopupArea) | Some(Act::Thumb(2)) | Some(Act::Track(2)));
            if !keep {
                self.popup = None;
                if matches!(act, Some(Act::LayerBox) | Some(Act::CompDrop) | Some(Act::NetDrop)) {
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
            Act::Tab(i) => {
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
            Act::LayerBox => {
                let h = self.hits.iter().find(|h| h.act == Act::LayerBox).copied();
                if let Some(h) = h {
                    let cur = self.board().map(|b| b.view.layer.as_str().to_string()).unwrap_or_default();
                    self.open_popup(2, vec!["TOP".into(), "BOTTOM".into()], h.x, h.y + h.h, h.w, &cur);
                }
            }
            Act::PopupItem(i) => self.popup_commit(i),
            Act::PopupArea => {}
            Act::Mirror => self.on_board(|b| b.view.toggle_mirror()),
            Act::RotL => self.on_board(|b| b.view.rotate(1)),
            Act::RotR => self.on_board(|b| b.view.rotate(-1)),
            Act::Reset => self.on_board(|b| b.view.reset_view()),
            Act::Tooltip => self.on_board(|b| b.view.hover_enabled = !b.view.hover_enabled),
            Act::Pads => self.on_board(toggle_pads),
            Act::Traces => self.on_board(|b| b.traces = !b.traces),
            Act::Measure => self.on_board(toggle_measure),
            Act::InfoTab(i) => self.on_board(|b| b.info_tab = i),
            Act::CompRow(pi) | Act::NetRow(pi) => {
                let from_net = matches!(act, Act::NetRow(_));
                self.on_board(|b| {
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
                });
            }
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
            if let Some(which) = self.focus {
                if text.eq_ignore_ascii_case("a") {
                    if let Some(b) = self.board() {
                        if which == 0 { b.comp.select_all() } else { b.net.select_all() }
                    }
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
                if b.view.measure_mode {
                    b.view.clear_measurement();
                }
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
            (_, "t") => self.on_board(|b| b.traces = !b.traces),
            (_, "d") => self.on_board(toggle_measure),
            (_, "p") => self.on_board(toggle_pads),
            (_, "i") => self.on_board(|b| b.view.hover_enabled = !b.view.hover_enabled),
            (_, "m") => self.on_board(|b| b.view.toggle_mirror()),
            (_, "v") => self.on_board(|b| b.view.proto_style = !b.view.proto_style),
            (_, "r") => self.on_board(|b| b.view.rotate(-1)),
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

fn toggle_pads(b: &mut BoardTab) {
    b.pads = !b.pads;
    b.view.show_all_pins = b.pads;
}

fn toggle_measure(b: &mut BoardTab) {
    let on = !b.view.measure_mode;
    if on {
        b.view.sel_comp = None;
        b.view.sel_pin = None;
    }
    b.view.set_measure_mode(on);
}

fn draw_tooltip(pm: &mut Pixmap, fonts: &mut Fonts, header: &str, lines: &[String], mx: f32, my: f32, s: f32) {
    let px = 12.0 * s;
    let pad = 6.0 * s;
    let lh = fonts.line_height(px, Style::Mono) + 1.0;
    let mut w = fonts.width(header, px, Style::Bold);
    for l in lines {
        w = w.max(fonts.width(l, px, Style::Mono));
    }
    let h = lh * (lines.len() as f32 + 1.0) + 2.0 * pad;
    let w = w + 2.0 * pad;
    let mut x = mx + 16.0 * s;
    let mut y = my + 16.0 * s;
    if x + w > pm.width() as f32 {
        x = (mx - w - 8.0 * s).max(0.0);
    }
    if y + h > pm.height() as f32 {
        y = (my - h - 8.0 * s).max(0.0);
    }
    gfx::fill_rect(pm, x, y, w, h, 0xFFFFE1);
    gfx::stroke_rect(pm, x + 0.5, y + 0.5, w - 1.0, h - 1.0, 0x000000);
    text_mid(fonts, pm, header, x + pad, y + pad + lh / 2.0, px, 0x000000, Style::Bold);
    for (i, l) in lines.iter().enumerate() {
        text_mid(fonts, pm, l, x + pad, y + pad + lh * (i as f32 + 1.5), px, 0x000000, Style::Mono);
    }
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
        "*.bdv;*.brd;*.brd2;*.cad;*.bv;*.pcb;*.fz;*.tvw;*.asc",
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
