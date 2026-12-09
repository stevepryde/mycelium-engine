//! Interactive `winit::application::ApplicationHandler` window runner for desktop and browser (`REN-1`).

use std::sync::Arc;

use web_time::Instant;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
#[cfg(not(target_arch = "wasm32"))]
use winit::event_loop::EventLoop;
use winit::window::{Window, WindowId};

use crate::bridge::RenderBridge;

/// Configuration for an interactive game or director window.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub vsync: bool,
    pub chunk_size: f32,
    pub resizable: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: "Mycelium Engine".to_owned(),
            width: 1280,
            height: 720,
            vsync: true,
            chunk_size: 32.0,
            resizable: true,
        }
    }
}

/// Callback implemented by host applications to step simulation and render each frame.
pub trait FrameCallback {
    /// Called once after [`RenderBridge`] and the GPU surface are initialized.
    fn on_init(&mut self, _bridge: &mut RenderBridge) {}

    /// Forward raw winit `WindowEvent`s (keyboard/mouse/gamepad routing).
    fn on_window_event(&mut self, _bridge: Option<&mut RenderBridge>, _event: &WindowEvent) {}

    /// Advance simulation and issue rendering; return `false` to exit cleanly.
    fn on_frame(&mut self, bridge: &mut RenderBridge, dt_seconds: f32) -> bool;
}

/// `winit::application::ApplicationHandler` driving [`RenderBridge`] and a [`FrameCallback`].
pub struct WindowRunner<C: FrameCallback> {
    config: WindowConfig,
    callback: C,
    window: Option<Arc<Window>>,
    bridge: Option<RenderBridge>,
    last_frame: Instant,
    init_error: Option<String>,
}

impl<C: FrameCallback> WindowRunner<C> {
    #[must_use]
    pub fn new(config: WindowConfig, callback: C) -> Self {
        Self {
            config,
            callback,
            window: None,
            bridge: None,
            last_frame: Instant::now(),
            init_error: None,
        }
    }

    #[must_use]
    pub fn take_error(&mut self) -> Option<String> {
        self.init_error.take()
    }
}

impl<C: FrameCallback> ApplicationHandler for WindowRunner<C> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title(self.config.title.clone())
            .with_inner_size(LogicalSize::new(self.config.width, self.config.height))
            .with_resizable(self.config.resizable);
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(err) => {
                self.init_error = Some(format!("failed to create window: {err}"));
                event_loop.exit();
                return;
            }
        };

        #[cfg(not(target_arch = "wasm32"))]
        {
            match RenderBridge::new_windowed(
                Arc::clone(&window),
                self.config.vsync,
                self.config.chunk_size,
            ) {
                Ok(mut bridge) => {
                    self.callback.on_init(&mut bridge);
                    self.bridge = Some(bridge);
                    self.window = Some(window);
                    self.last_frame = Instant::now();
                }
                Err(err) => {
                    self.init_error = Some(err);
                    event_loop.exit();
                }
            }
        }

        #[cfg(target_arch = "wasm32")]
        {
            self.window = Some(window);
            self.last_frame = Instant::now();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        self.callback.on_window_event(self.bridge.as_mut(), &event);

        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if let (Some(bridge), Some(window)) = (&mut self.bridge, &self.window) {
                    bridge.resize(size.width, size.height, window.scale_factor() as f32);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let (Some(bridge), Some(window)) = (&mut self.bridge, &self.window) {
                    let size = window.inner_size();
                    bridge.resize(size.width, size.height, scale_factor as f32);
                }
            }
            WindowEvent::RedrawRequested => {
                let now = Instant::now();
                let dt = (now - self.last_frame).as_secs_f32().clamp(0.0, 0.25);
                self.last_frame = now;
                if let Some(bridge) = &mut self.bridge {
                    bridge.elapsed_seconds += f64::from(dt);
                    bridge.frame_time_ms = (dt * 1000.0).max(0.01);
                    if !self.callback.on_frame(bridge, dt) {
                        event_loop.exit();
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}

/// Create and run a native interactive winit event loop using [`WindowRunner`].
#[cfg(not(target_arch = "wasm32"))]
pub fn run_window<C: FrameCallback>(config: WindowConfig, callback: C) -> Result<(), String> {
    let event_loop =
        EventLoop::new().map_err(|err| format!("failed to create winit EventLoop: {err}"))?;
    let mut runner = WindowRunner::new(config, callback);
    event_loop
        .run_app(&mut runner)
        .map_err(|err| format!("winit event loop failed: {err}"))?;
    if let Some(err) = runner.take_error() {
        return Err(err);
    }
    Ok(())
}
