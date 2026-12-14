// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

//! Thermetery Boardview (Rust). Phase 0/1 prototype: winit window,
//! softbuffer present, tiny-skia drawing. Pan with the left mouse button,
//! wheel zooms at the cursor, Space = TOP/BOTTOM, M = mirror, F = fit.
//! Open a file by passing it on the command line or dropping it on the window.

mod render;
mod text;
mod view;

use render::Scene;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;
use text::Text;
use tiny_skia::Pixmap;
use view::{View, WHEEL_FACTOR};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

const BUILD: &str = match option_env!("BV_BUILD") {
    Some(b) => b,
    None => "dev",
};

struct Gfx {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    pixmap: Option<Pixmap>,
}

struct App {
    gfx: Option<Gfx>,
    scene: Option<Scene>,
    file_name: String,
    view: View,
    layer: bv_core::Layer,
    mirror_user: bool,
    text: Text,
    cursor: (f64, f64),
    drag: Option<(f64, f64, f64, f64)>,
    pending: Option<PathBuf>,
    frame_ms: f64,
    status: String,
}

impl App {
    fn new(initial: Option<PathBuf>) -> Self {
        App {
            gfx: None,
            scene: None,
            file_name: String::new(),
            view: View::default(),
            layer: bv_core::Layer::Top,
            mirror_user: false,
            text: Text::new(),
            cursor: (0.0, 0.0),
            drag: None,
            pending: initial,
            frame_ms: 0.0,
            status: String::from("drop a .bdv file on the window"),
        }
    }

    fn size(&self) -> (f64, f64) {
        match &self.gfx {
            Some(g) => {
                let s = g.window.inner_size();
                (s.width as f64, s.height as f64)
            }
            None => (1.0, 1.0),
        }
    }

    /// Effective mirror = (view is BOTTOM) XOR user mirror, as in the Python viewer.
    fn apply_mirror(&mut self) {
        let (w, _) = self.size();
        let eff = (self.layer == bv_core::Layer::Bottom) ^ self.mirror_user;
        self.view.set_mirror(eff, w);
    }

    fn open(&mut self, path: PathBuf) {
        let t = Instant::now();
        match bv_core::load(&path) {
            Ok(board) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.status = format!(
                    "{} components, {} pins, parsed in {:.0} ms",
                    board.components.len(),
                    board.pins.len(),
                    t.elapsed().as_secs_f64() * 1000.0
                );
                self.file_name = name;
                self.scene = Some(Scene::new(board));
                self.layer = bv_core::Layer::Top;
                self.mirror_user = false;
                self.view = View::default();
                self.fit();
            }
            Err(e) => self.status = e,
        }
        self.update_title();
    }

    fn fit(&mut self) {
        let (w, h) = self.size();
        self.apply_mirror();
        if let Some(sc) = &self.scene {
            if let Some(ext) = sc.board.extent() {
                self.view.fit(ext, w, h);
            }
        }
    }

    fn update_title(&self) {
        if let Some(g) = &self.gfx {
            let layer = match self.layer {
                bv_core::Layer::Top => "TOP",
                bv_core::Layer::Bottom => "BOTTOM",
            };
            g.window.set_title(&format!(
                "Thermetery Boardview RS [{BUILD}] - {} - {layer} - {} - {:.1} ms/frame",
                if self.file_name.is_empty() { "(no file)" } else { &self.file_name },
                self.status,
                self.frame_ms
            ));
        }
    }

    fn redraw(&mut self) {
        let Some(g) = &mut self.gfx else { return };
        let size = g.window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return;
        };
        if g.surface.resize(w, h).is_err() {
            return;
        }
        let need_new = match &g.pixmap {
            Some(p) => p.width() != size.width || p.height() != size.height,
            None => true,
        };
        if need_new {
            g.pixmap = Pixmap::new(size.width, size.height);
        }
        let Some(pm) = g.pixmap.as_mut() else { return };
        let Ok(mut buf) = g.surface.buffer_mut() else { return };
        let t = Instant::now();
        match &self.scene {
            Some(sc) => {
                render::draw(sc, &self.view, self.layer, pm, &mut buf, &mut self.text);
            }
            None => buf.fill(0),
        }
        self.frame_ms = t.elapsed().as_secs_f64() * 1000.0;
        let _ = buf.present();
        self.update_title();
    }

    fn request_redraw(&self) {
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("Thermetery Boardview RS")
            .with_inner_size(LogicalSize::new(1280.0, 800.0));
        let window = match el.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(_) => {
                el.exit();
                return;
            }
        };
        let context = match softbuffer::Context::new(window.clone()) {
            Ok(c) => c,
            Err(_) => {
                el.exit();
                return;
            }
        };
        let surface = match softbuffer::Surface::new(&context, window.clone()) {
            Ok(s) => s,
            Err(_) => {
                el.exit();
                return;
            }
        };
        self.gfx = Some(Gfx { window, surface, pixmap: None });
        if let Some(p) = self.pending.take() {
            self.open(p);
        }
        self.request_redraw();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(_) => {
                self.fit();
                self.request_redraw();
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::DroppedFile(p) => {
                self.open(p);
                self.request_redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x, position.y);
                if let Some((x0, y0, ox0, oy0)) = self.drag {
                    self.view.ox = ox0 + (position.x - x0);
                    self.view.oy = oy0 + (position.y - y0);
                    self.request_redraw();
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.drag = match state {
                    ElementState::Pressed => {
                        Some((self.cursor.0, self.cursor.1, self.view.ox, self.view.oy))
                    }
                    ElementState::Released => None,
                };
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let notches = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64,
                    MouseScrollDelta::PixelDelta(p) => p.y / 40.0,
                };
                if notches != 0.0 {
                    self.view
                        .zoom_at(self.cursor.0, self.cursor.1, WHEEL_FACTOR.powf(notches));
                    self.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                match &event.logical_key {
                    Key::Named(NamedKey::Space) => {
                        self.layer = match self.layer {
                            bv_core::Layer::Top => bv_core::Layer::Bottom,
                            bv_core::Layer::Bottom => bv_core::Layer::Top,
                        };
                        self.apply_mirror();
                        self.request_redraw();
                    }
                    Key::Character(c) if c.eq_ignore_ascii_case("m") => {
                        self.mirror_user = !self.mirror_user;
                        self.apply_mirror();
                        self.request_redraw();
                    }
                    Key::Character(c) if c.eq_ignore_ascii_case("f") => {
                        self.fit();
                        self.request_redraw();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn main() {
    let initial = std::env::args_os().nth(1).map(PathBuf::from);
    let event_loop = match EventLoop::new() {
        Ok(e) => e,
        Err(_) => return,
    };
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = App::new(initial);
    let _ = event_loop.run_app(&mut app);
}
