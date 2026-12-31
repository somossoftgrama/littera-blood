//! Live window: winit event loop, wgpu surface, PTY and the blood core.

use std::sync::Arc;

use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Window, WindowId};

use crate::gpu::GpuRenderer;
use crate::pty::Pty;
use crate::render::Theme;
use crate::{Runtime, Terminal};

enum UserEvent {
    Output(Vec<u8>),
}

/// Encode a key press into the bytes a terminal expects.
pub fn encode_key(
    logical_key: &Key,
    text: Option<&str>,
    pressed: bool,
    mods: ModifiersState,
) -> Option<Vec<u8>> {
    if !pressed {
        return None;
    }
    // Ctrl+letter covers the control bytes (Ctrl+C, Ctrl+D, ...).
    if mods.control_key() && !mods.super_key() {
        if let Key::Character(s) = logical_key {
            if s.chars().count() == 1 {
                let ch = s.chars().next()?;
                let lower = ch.to_ascii_lowercase();
                if lower.is_ascii() {
                    let code = (lower as u8) & 0x1f;
                    if code != 0 {
                        return Some(vec![code]);
                    }
                }
            }
        }
    }
    match logical_key {
        Key::Named(NamedKey::Enter) => Some(b"\r".to_vec()),
        Key::Named(NamedKey::Tab) => Some(b"\t".to_vec()),
        Key::Named(NamedKey::Backspace) => Some(vec![0x7f]),
        Key::Named(NamedKey::Escape) => Some(vec![0x1b]),
        Key::Named(NamedKey::ArrowUp) => Some(b"\x1b[A".to_vec()),
        Key::Named(NamedKey::ArrowDown) => Some(b"\x1b[B".to_vec()),
        Key::Named(NamedKey::ArrowRight) => Some(b"\x1b[C".to_vec()),
        Key::Named(NamedKey::ArrowLeft) => Some(b"\x1b[D".to_vec()),
        Key::Named(NamedKey::Home) => Some(b"\x1b[H".to_vec()),
        Key::Named(NamedKey::End) => Some(b"\x1b[F".to_vec()),
        Key::Named(NamedKey::PageUp) => Some(b"\x1b[5~".to_vec()),
        Key::Named(NamedKey::PageDown) => Some(b"\x1b[6~".to_vec()),
        Key::Named(NamedKey::Delete) => Some(b"\x1b[3~".to_vec()),
        _ => text.map(|t| t.as_bytes().to_vec()),
    }
}

struct App {
    shell: String,
    proxy: EventLoopProxy<UserEvent>,
    window: Option<Arc<Window>>,
    surface: Option<wgpu::Surface<'static>>,
    config: Option<wgpu::SurfaceConfiguration>,
    gpu: Option<GpuRenderer>,
    term: Option<Terminal>,
    pty: Option<Pty>,
    _runtime: Option<Runtime>,
    mods: ModifiersState,
    window_title: String,
    clipboard: Option<arboard::Clipboard>,
    selection: Option<((usize, usize), (usize, usize))>,
    dragging: bool,
    cursor_pos: (f64, f64),
}

impl App {
    fn resize_surface(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let Some(config) = self.config.as_mut() else {
            return;
        };
        config.width = width;
        config.height = height;
        if let (Some(surface), Some(gpu)) = (self.surface.as_ref(), self.gpu.as_ref()) {
            surface.configure(gpu.device(), config);
        }
    }

    /// Keep the Blood grid and the PTY in step with the window size.
    fn sync_grid_size(&mut self) {
        let (Some(gpu), Some(config)) = (self.gpu.as_ref(), self.config.as_ref()) else {
            return;
        };
        let (cell_w, cell_h) = gpu.cell_size();
        let cols = ((config.width as f32 / cell_w).floor() as usize).max(8);
        let rows = ((config.height as f32 / cell_h).floor() as usize).max(2);
        let Some(term) = self.term.as_mut() else {
            return;
        };
        if cols != term.cols() || rows != term.rows() {
            term.resize(rows, cols);
            if let Some(pty) = self.pty.as_ref() {
                pty.resize(cols as u16, rows as u16);
            }
        }
    }

    /// Grid cell under a physical-pixel position.
    fn cell_at(&self, x: f64, y: f64) -> Option<(usize, usize)> {
        let gpu = self.gpu.as_ref()?;
        let (cw, ch) = gpu.cell_size();
        let col = (x / cw as f64).floor().max(0.0) as usize;
        let row = (y / ch as f64).floor().max(0.0) as usize;
        Some((row, col))
    }

    fn selection_bounds(&self) -> Option<(usize, usize, usize, usize)> {
        let ((r0, c0), (r1, c1)) = self.selection?;
        Some(if (r1, c1) < (r0, c0) {
            (r1, c1, r0, c0)
        } else {
            (r0, c0, r1, c1)
        })
    }

    fn copy_selection(&mut self) {
        let Some((r0, c0, r1, c1)) = self.selection_bounds() else {
            return;
        };
        let Some(term) = self.term.as_ref() else {
            return;
        };
        let text = term.text_range(r0, c0, r1, c1);
        if text.is_empty() {
            return;
        }
        if let Some(cb) = self.clipboard.as_mut() {
            let _ = cb.set_text(text);
        }
    }

    fn paste_clipboard(&mut self) {
        let Some(cb) = self.clipboard.as_mut() else {
            return;
        };
        if let Ok(text) = cb.get_text() {
            if let Some(pty) = self.pty.as_ref() {
                pty.write(text.as_bytes());
            }
        }
    }

    /// Copy and paste shortcuts; returns true when the key was consumed.
    fn handle_clipboard_key(&mut self, ev: &KeyEvent) -> bool {
        let ctrl_shift = self.mods.control_key() && self.mods.shift_key();
        let cmd = self.mods.super_key();
        match &ev.logical_key {
            Key::Character(s) if s.eq_ignore_ascii_case("c") && (ctrl_shift || cmd) => {
                self.copy_selection();
                true
            }
            Key::Character(s) if s.eq_ignore_ascii_case("v") && (ctrl_shift || cmd) => {
                self.paste_clipboard();
                true
            }
            Key::Named(NamedKey::Insert) if self.mods.shift_key() && !self.mods.control_key() => {
                self.paste_clipboard();
                true
            }
            _ => false,
        }
    }

    /// Apply a title set by the program through OSC 0/2.
    fn sync_window_title(&mut self) {
        let Some(term) = self.term.as_ref() else {
            return;
        };
        let title = term.title();
        if title.is_empty() || title == self.window_title {
            return;
        }
        self.window_title = title.clone();
        if let Some(window) = self.window.as_ref() {
            window.set_title(&title);
        }
    }

    /// Push an OSC 52 clipboard payload to the system clipboard.
    fn sync_clipboard(&mut self) {
        let Some(term) = self.term.as_ref() else {
            return;
        };
        let payload = term.take_clipboard();
        if payload.is_empty() {
            return;
        }
        let Ok(text) = String::from_utf8(payload) else {
            return;
        };
        if let Some(cb) = self.clipboard.as_mut() {
            let _ = cb.set_text(text);
        }
    }

    fn redraw(&mut self) {
        let bounds = self.selection_bounds();
        let (Some(gpu), Some(term), Some(config), Some(surface)) = (
            self.gpu.as_mut(),
            self.term.as_mut(),
            self.config.as_ref(),
            self.surface.as_ref(),
        ) else {
            return;
        };
        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                if let (Some(gpu), Some(config)) = (self.gpu.as_ref(), self.config.as_ref()) {
                    surface.configure(gpu.device(), config);
                }
                return;
            }
            _ => return,
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let cells = term.snapshot();
        let (crow, ccol, cvis) = term.cursor();
        let scroll_view = term.scroll(0);
        gpu.set_selection(bounds);
        gpu.set_cursor(if cvis && scroll_view == 0 {
            Some((crow, ccol))
        } else {
            None
        });
        gpu.render_to_view(
            &view,
            config.width,
            config.height,
            &cells,
            term.cols(),
            term.rows(),
            Theme::default(),
        );
        if let Some(gpu) = self.gpu.as_ref() {
            gpu.queue().present(frame);
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("littera")
            .with_inner_size(winit::dpi::LogicalSize::new(900.0, 560.0));
        let Ok(window) = event_loop.create_window(attrs) else {
            event_loop.exit();
            return;
        };
        let window = Arc::new(window);

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(surface) = instance.create_surface(window.clone()) else {
            event_loop.exit();
            return;
        };
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            }))
        else {
            eprintln!("no wgpu adapter for this window");
            event_loop.exit();
            return;
        };
        let Ok((device, queue)) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("littera-frontend-window"),
                ..Default::default()
            }))
        else {
            event_loop.exit();
            return;
        };

        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| *f == wgpu::TextureFormat::Rgba8Unorm)
            .unwrap_or(caps.formats[0]);
        let Some(mut surface_config) =
            surface.get_default_config(&adapter, size.width.max(1), size.height.max(1))
        else {
            eprintln!("the surface has no usable configuration");
            event_loop.exit();
            return;
        };
        surface_config.format = format;
        surface_config.present_mode = wgpu::PresentMode::Fifo;
        surface.configure(&device, &surface_config);

        let Some(mut gpu) = GpuRenderer::from_device(
            device,
            queue,
            "DejaVu Sans Mono",
            14.0,
            window.scale_factor() as f32,
            format,
        ) else {
            event_loop.exit();
            return;
        };
        let (cell_w, cell_h) = gpu.cell_size();
        let cols = ((size.width as f32 / cell_w).floor() as usize).max(8);
        let rows = ((size.height as f32 / cell_h).floor() as usize).max(2);

        let term = Terminal::new(rows, cols);
        let pty = match Pty::spawn(&self.shell, cols as u16, rows as u16) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("cannot spawn {}: {e}", self.shell);
                event_loop.exit();
                return;
            }
        };
        if let Some(rx) = {
            let mut pty = pty;
            let rx = pty.take_output();
            self.pty = Some(pty);
            rx
        } {
            let proxy = self.proxy.clone();
            std::thread::Builder::new()
                .name("littera-pty-bridge".into())
                .spawn(move || {
                    while let Ok(chunk) = rx.recv() {
                        if proxy.send_event(UserEvent::Output(chunk)).is_err() {
                            break;
                        }
                    }
                })
                .ok();
        }

        self.window = Some(window.clone());
        self.surface = Some(surface);
        self.config = Some(surface_config);
        self.gpu = Some(gpu);
        self.term = Some(term);
        self._runtime = Some(Runtime::enter());
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Output(bytes) => {
                if let Some(term) = self.term.as_mut() {
                    term.feed(&bytes);
                }
                self.sync_window_title();
                self.sync_clipboard();
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                self.resize_surface(size.width, size.height);
                self.sync_grid_size();
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    winit::event::MouseScrollDelta::LineDelta(_, y) => (y * 3.0).round() as i64,
                    winit::event::MouseScrollDelta::PixelDelta(p) => (p.y / 20.0).round() as i64,
                };
                if lines != 0 {
                    if let Some(term) = self.term.as_mut() {
                        term.scroll(lines);
                    }
                    if let Some(window) = self.window.as_ref() {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if button == winit::event::MouseButton::Left {
                    match state {
                        ElementState::Pressed => {
                            let (x, y) = self.cursor_pos;
                            if let Some(cell) = self.cell_at(x, y) {
                                self.selection = Some((cell, cell));
                                self.dragging = true;
                            }
                        }
                        ElementState::Released => self.dragging = false,
                    }
                    if let Some(window) = self.window.as_ref() {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_pos = (position.x, position.y);
                if self.dragging {
                    if let (Some(cell), Some((anchor, _))) =
                        (self.cell_at(position.x, position.y), self.selection)
                    {
                        self.selection = Some((anchor, cell));
                        if let Some(window) = self.window.as_ref() {
                            window.request_redraw();
                        }
                    }
                }
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::KeyboardInput {
                event: key_event, ..
            } => {
                if key_event.state == ElementState::Pressed && self.handle_clipboard_key(&key_event)
                {
                    return;
                }
                let pressed = key_event.state == ElementState::Pressed;
                if let Some(bytes) = encode_key(
                    &key_event.logical_key,
                    key_event.text.as_deref(),
                    pressed,
                    self.mods,
                ) {
                    if let Some(pty) = self.pty.as_ref() {
                        pty.write(&bytes);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Open a window running the given shell on top of the blood core.
pub fn run(shell: &str) -> std::io::Result<()> {
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let proxy = event_loop.create_proxy();
    let mut app = App {
        shell: shell.to_string(),
        proxy,
        window: None,
        surface: None,
        config: None,
        gpu: None,
        term: None,
        pty: None,
        _runtime: None,
        mods: ModifiersState::empty(),
        window_title: String::new(),
        clipboard: arboard::Clipboard::new().ok(),
        selection: None,
        dragging: false,
        cursor_pos: (0.0, 0.0),
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| std::io::Error::other(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(s: &str) -> Key {
        Key::Character(s.into())
    }

    #[test]
    fn encodes_plain_text_and_named_keys() {
        let none = ModifiersState::empty();
        assert_eq!(
            encode_key(&key("a"), Some("a"), true, none),
            Some(b"a".to_vec())
        );
        assert_eq!(
            encode_key(&Key::Named(NamedKey::Enter), None, true, none),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            encode_key(&Key::Named(NamedKey::ArrowUp), None, true, none),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_key(&Key::Named(NamedKey::Backspace), None, true, none),
            Some(vec![0x7f])
        );
    }

    #[test]
    fn ctrl_letters_become_control_bytes() {
        let ctrl = ModifiersState::CONTROL;
        assert_eq!(encode_key(&key("c"), None, true, ctrl), Some(vec![0x03]));
        assert_eq!(encode_key(&key("d"), None, true, ctrl), Some(vec![0x04]));
    }

    #[test]
    fn releases_are_ignored() {
        assert_eq!(
            encode_key(&key("a"), Some("a"), false, ModifiersState::empty()),
            None
        );
    }
}
