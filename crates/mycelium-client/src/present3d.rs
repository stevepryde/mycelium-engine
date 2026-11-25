//! Window presentation for clients that negotiate an SGL3D device. The game
//! renders and captures at logical resolution; the surface is only a display.
//! SGL 0.10's canvas constructor fixes the device limits and couples its
//! letterbox pass to a 2D world clear. The upstream changes are tracked in
//! [SGL #925](https://github.com/stevepryde/sgl/issues/925) and
//! [#926](https://github.com/stevepryde/sgl/issues/926).
use std::{ops::Deref, sync::Arc};

use sgl_2d::canvas::{Gpu, fit_fractional};
use winit::window::Window;

use crate::Error;

fn instance() -> wgpu::Instance {
    #[cfg(not(target_arch = "wasm32"))]
    return wgpu::Instance::default();
    #[cfg(target_arch = "wasm32")]
    return sgl_webgpu::instance(&wgpu::InstanceDescriptor::new_without_display_handle());
}

async fn device(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
) -> Result<(wgpu::Adapter, Gpu), Error> {
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: surface,
            ..Default::default()
        })
        .await
        .map_err(|e| Error::Gpu(e.to_string()))?;
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("Mycelium 3D"),
            required_limits: sgl_3d::graphics_device::limits(&adapter),
            required_features: sgl_3d::graphics_device::features(&adapter),
            ..Default::default()
        })
        .await
        .map_err(|e| Error::Gpu(e.to_string()))?;
    Ok((adapter, Gpu { device, queue }))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn headless() -> Result<Gpu, Error> {
    Ok(pollster::block_on(device(&instance(), None))?.1)
}

pub(crate) struct Context {
    gpu: Gpu,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    canvas_binding: Option<wgpu::BindGroup>,
}

impl Deref for Context {
    type Target = Gpu;
    fn deref(&self) -> &Gpu {
        &self.gpu
    }
}

impl Context {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn try_new(window: Arc<Window>, vsync: bool) -> Result<Self, Error> {
        pollster::block_on(Self::try_new_async(window, vsync))
    }

    pub(crate) async fn try_new_async(window: Arc<Window>, vsync: bool) -> Result<Self, Error> {
        let size = window.inner_size();
        let instance = instance();
        let surface = instance
            .create_surface(window)
            .map_err(|e| Error::Gpu(e.to_string()))?;
        let (adapter, gpu) = device(&instance, Some(&surface)).await?;
        let max = gpu.device.limits().max_texture_dimension_2d;
        let mut config = surface
            .get_default_config(
                &adapter,
                size.width.clamp(1, max),
                size.height.clamp(1, max),
            )
            .ok_or_else(|| Error::Gpu("adapter cannot present to this surface".into()))?;
        // The logical canvas already holds display-encoded bytes. An unorm
        // attachment preserves them without applying another transfer function.
        let format = config.format.remove_srgb_suffix();
        if format != config.format {
            config.view_formats.push(format);
        }
        config.present_mode = if vsync {
            wgpu::PresentMode::AutoVsync
        } else {
            wgpu::PresentMode::AutoNoVsync
        };
        surface.configure(&gpu.device, &config);
        let shader = gpu
            .device
            .create_shader_module(wgpu::include_wgsl!("present3d.wgsl"));
        let pipeline = gpu
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("present composed canvas"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vertex"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("color"),
                    targets: &[Some(format.into())],
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            });
        Ok(Self {
            gpu,
            surface,
            config,
            pipeline,
            canvas_binding: None,
        })
    }

    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let max = self.device.limits().max_texture_dimension_2d;
        self.config.width = width.min(max);
        self.config.height = height.min(max);
        self.surface.configure(&self.device, &self.config);
    }

    /// Present the final logical canvas. Capture always reads this same canvas,
    /// including when the window is occluded and no surface frame is available.
    pub(crate) fn present(&mut self, canvas: &wgpu::TextureView, window: &Window) {
        use wgpu::CurrentSurfaceTexture as Current;
        let frame = match self.surface.get_current_texture() {
            Current::Success(frame) | Current::Suboptimal(frame) => frame,
            Current::Outdated | Current::Lost => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            _ => return,
        };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(self.config.format.remove_srgb_suffix()),
            ..Default::default()
        });
        let binding = self.canvas_binding.get_or_insert_with(|| {
            self.gpu
                .device
                .create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("logical canvas"),
                    layout: &self.pipeline.get_bind_group_layout(0),
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(canvas),
                    }],
                })
        });
        let mut commands = self.gpu.device.create_command_encoder(&Default::default());
        let target = canvas.texture();
        let rect = fit_fractional(
            self.config.width,
            self.config.height,
            target.width(),
            target.height(),
        );
        {
            let mut pass = commands.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("letterbox composed image"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_viewport(rect.x, rect.y, rect.width, rect.height, 0., 1.);
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &*binding, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit(Some(commands.finish()));
        window.pre_present_notify();
        self.queue.present(frame);
    }
}
