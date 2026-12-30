// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

//! Thermetery Boardview (Rust). winit window + softbuffer present +
//! tiny-skia drawing; all UI is drawn by `app::App`.

mod app;
mod canvas;
mod gfx;
mod instance;
mod clip;
mod text;

use app::{App, NamedK};
use instance::{Claim, OpenRequest};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use tiny_skia::PixmapMut;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Window, WindowId};

struct Gfx {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
}

struct Shell {
    gfx: Option<Gfx>,
    app: Option<App>,
    /// Files to open once the window exists.
    pending: Vec<PathBuf>,
    mods: ModifiersState,
    cursor: (f64, f64),
    last_title: String,
}

impl Shell {
    fn redraw(&mut self) {
        let (Some(g), Some(app)) = (self.gfx.as_mut(), self.app.as_mut()) else { return };
        let size = g.window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return;
        };
        app.resize(size.width, size.height, g.window.scale_factor());
        if g.surface.resize(w, h).is_err() {
            return;
        }
        // Draw straight into the window's own buffer (no second image), then
        // turn tiny-skia's RGBA bytes into softbuffer's 0x00RRGGBB words.
        let Ok(mut buf) = g.surface.buffer_mut() else { return };
        let words: &mut [u32] = &mut buf;
        // SAFETY: a u32 slice is valid as four times as many bytes.
        let bytes = unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), words.len() * 4) };
        let Some(mut pm) = PixmapMut::from_bytes(bytes, size.width, size.height) else { return };
        app.draw_guarded(&mut pm);
        for px in words.iter_mut() {
            let [r, g, b, _] = px.to_ne_bytes();
            *px = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
        }
        let _ = buf.present();
        let t = app.title();
        if t != self.last_title {
            g.window.set_title(&t);
            self.last_title = t;
        }
    }

    /// Pointer moved: repaint only if that changes what is on screen.
    fn pointer(&mut self, x: f64, y: f64) {
        let Some(a) = self.app.as_mut() else { return };
        let mut changed = true;
        a.guard(|a| changed = a.mouse_move(x, y));
        if changed {
            self.request_redraw();
        }
    }

    /// Open each file in a tab (one already open is just selected).
    fn open_pending(&mut self) {
        let Some(app) = self.app.as_mut() else { return };
        for p in std::mem::take(&mut self.pending) {
            app.guard(|a| a.open_path(p));
        }
    }

    fn request_redraw(&self) {
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }
}

impl ApplicationHandler<OpenRequest> for Shell {
    /// A later launch handed us its files.
    fn user_event(&mut self, _el: &ActiveEventLoop, request: OpenRequest) {
        let _ = request.taken.send(());
        self.pending.extend(request.paths);
        self.open_pending();
        if let Some(g) = &self.gfx {
            g.window.set_minimized(false);
            g.window.focus_window();
        }
        self.request_redraw();
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("Thermetery Boardview")
            .with_inner_size(LogicalSize::new(1500.0, 900.0));
        let Ok(window) = el.create_window(attrs) else {
            el.exit();
            return;
        };
        #[cfg(windows)]
        {
            use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(RawWindowHandle::Win32(h)) = window.window_handle().map(|h| h.as_raw()) {
                app::set_owner_window(h.hwnd.get());
            }
        }
        let window = Rc::new(window);
        let Ok(context) = softbuffer::Context::new(window.clone()) else {
            el.exit();
            return;
        };
        let Ok(surface) = softbuffer::Surface::new(&context, window.clone()) else {
            el.exit();
            return;
        };
        let size = window.inner_size();
        let mut app = App::new(None);
        app.resize(size.width, size.height, window.scale_factor());
        self.app = Some(app);
        self.open_pending();
        self.gfx = Some(Gfx { window, surface });
        self.request_redraw();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(_) => self.request_redraw(),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::DroppedFile(p) => {
                if let Some(a) = self.app.as_mut() {
                    a.guard(|a| a.dropped(p));
                }
                self.request_redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x, position.y);
                self.pointer(position.x, position.y);
            }
            WindowEvent::CursorLeft { .. } => {
                self.pointer(-1.0, -1.0);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let b = match button {
                    MouseButton::Left => 0u8,
                    MouseButton::Right => 1,
                    _ => 2,
                };
                let (x, y) = self.cursor;
                if let Some(a) = self.app.as_mut() {
                    a.guard(|a| match state {
                        ElementState::Pressed => a.mouse_down(x, y, b),
                        ElementState::Released => {
                            if b == 0 {
                                a.mouse_up(x, y)
                            }
                        }
                    });
                }
                self.request_redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let notches = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64,
                    MouseScrollDelta::PixelDelta(p) => p.y / 40.0,
                };
                let (x, y) = self.cursor;
                if notches != 0.0 {
                    if let Some(a) = self.app.as_mut() {
                        a.guard(|a| a.wheel(x, y, notches));
                    }
                    self.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let ctrl = self.mods.control_key();
                let shift = self.mods.shift_key();
                let named = match &event.logical_key {
                    Key::Named(NamedKey::Enter) => Some(NamedK::Enter),
                    Key::Named(NamedKey::Escape) => Some(NamedK::Escape),
                    Key::Named(NamedKey::Backspace) => Some(NamedK::Backspace),
                    Key::Named(NamedKey::Delete) => Some(NamedK::Delete),
                    Key::Named(NamedKey::ArrowLeft) => Some(NamedK::Left),
                    Key::Named(NamedKey::ArrowRight) => Some(NamedK::Right),
                    Key::Named(NamedKey::ArrowUp) => Some(NamedK::Up),
                    Key::Named(NamedKey::ArrowDown) => Some(NamedK::Down),
                    Key::Named(NamedKey::Home) => Some(NamedK::Home),
                    Key::Named(NamedKey::End) => Some(NamedK::End),
                    Key::Named(NamedKey::Tab) => Some(NamedK::Tab),
                    Key::Named(NamedKey::PageUp) => Some(NamedK::PageUp),
                    Key::Named(NamedKey::PageDown) => Some(NamedK::PageDown),
                    Key::Named(NamedKey::Space) => Some(NamedK::Space),
                    Key::Named(NamedKey::F4) if ctrl => Some(NamedK::Escape),
                    _ => None,
                };
                let mut text = String::new();
                match &event.logical_key {
                    Key::Character(c) => text = c.to_string(),
                    _ => {
                        if named.is_none() {
                            if let Some(t) = &event.text {
                                text = t.to_string();
                            }
                        }
                    }
                }
                if let Some(a) = self.app.as_mut() {
                    if matches!(&event.logical_key, Key::Named(NamedKey::F4)) && ctrl {
                        a.guard(|a| a.key(None, "w", true, false));
                    } else {
                        a.guard(|a| a.key(named, &text, ctrl, shift));
                    }
                    if a.quit {
                        el.exit();
                    }
                }
                self.request_redraw();
            }
            _ => {}
        }
    }
}

fn main() {
    app::install_panic_hook();
    // Absolute, because the running instance has its own working folder.
    let paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(|a| std::path::absolute(&a).unwrap_or_else(|_| PathBuf::from(a)))
        .collect();
    let server = match instance::claim(&paths) {
        Claim::HandedOver => return,
        Claim::First(server) => Some(server),
        Claim::Alone => None,
    };
    let Ok(event_loop) = EventLoop::<OpenRequest>::with_user_event().build() else { return };
    if let Some(server) = server {
        let proxy = event_loop.create_proxy();
        instance::serve(server, move |request| proxy.send_event(request).is_ok());
    }
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut shell = Shell {
        gfx: None,
        app: None,
        pending: paths,
        mods: ModifiersState::default(),
        cursor: (0.0, 0.0),
        last_title: String::new(),
    };
    let _ = event_loop.run_app(&mut shell);
}
