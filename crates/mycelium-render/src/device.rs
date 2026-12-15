//! Shared `wgpu::Device`, `wgpu::Queue`, non-sRGB surface selection, and headless targets (`REN-1`).

use std::sync::Arc;

use winit::window::Window;

/// Shared GPU device, adapter, instance, and queue used by both `sgl-3d` and `sgl-2d` (`REN-1`).
pub struct RenderDevice {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

/// Create the platform-appropriate `wgpu::Instance` (`sgl_webgpu` on `wasm32`, default on native).
#[must_use]
pub fn new_instance() -> wgpu::Instance {
    #[cfg(target_arch = "wasm32")]
    {
        sgl_webgpu::instance(&wgpu::InstanceDescriptor::new_without_display_handle())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        wgpu::Instance::default()
    }
}

/// Build the `wgpu::DeviceDescriptor` for `adapter` using `sgl_3d::graphics_device`
/// limits and features when `render-3d` is enabled (`REN-1`).
#[must_use]
pub fn device_descriptor(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
    #[cfg(feature = "render-3d")]
    {
        let optional = sgl_3d::graphics_device::texture_compression_features(adapter)
            | (adapter.features() & wgpu::Features::TIMESTAMP_QUERY);
        let required_features = sgl_3d::graphics_device::features(adapter)
            | sgl_3d::graphics_device::fsr_features(adapter)
            | optional;
        wgpu::DeviceDescriptor {
            label: Some("mycelium-render device"),
            required_features,
            required_limits: sgl_3d::graphics_device::limits(adapter),
            experimental_features: wgpu::ExperimentalFeatures::default(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
        }
    }
    #[cfg(not(feature = "render-3d"))]
    {
        let _ = adapter;
        wgpu::DeviceDescriptor {
            label: Some("mycelium-render 2d device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::default(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
        }
    }
}

// Keep the copyable experimental token private to the device request.
async fn request_device(adapter: &wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue), String> {
    let descriptor = device_descriptor(adapter);
    #[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
    let descriptor = {
        let rays = sgl_3d::graphics_device::ray_tracing_features(adapter);
        if rays.contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY) {
            // SAFETY (ARCH-1): the host accepts wgpu's experimental ray-query
            // risks and will report any safety bugs upstream. Only opt into
            // this feature on native adapters where SGL finds it.
            #[allow(unsafe_code)]
            let opt_in = unsafe { wgpu::ExperimentalFeatures::enabled() };
            wgpu::DeviceDescriptor {
                required_features: descriptor.required_features
                    | wgpu::Features::EXPERIMENTAL_RAY_QUERY,
                experimental_features: opt_in,
                ..descriptor
            }
        } else {
            descriptor
        }
    };
    adapter
        .request_device(&descriptor)
        .await
        .map_err(|err| format!("failed to request wgpu device: {err}"))
}

/// Select a non-sRGB surface format (`Bgra8Unorm` / `Rgba8Unorm`) so SGL3D's exact sRGB
/// transfer and dithering apply without hardware double-encoding or Apple GPU banding (`REN-1`).
#[must_use]
pub fn select_non_srgb_surface_format(
    capabilities: &wgpu::SurfaceCapabilities,
) -> wgpu::TextureFormat {
    if let Some(fmt) = capabilities.formats.iter().copied().find(|fmt| {
        matches!(
            fmt,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
        )
    }) {
        return fmt;
    }
    if let Some(fmt) = capabilities
        .formats
        .iter()
        .copied()
        .find(|fmt| !fmt.is_srgb())
    {
        return fmt;
    }
    for fmt in &capabilities.formats {
        match fmt {
            wgpu::TextureFormat::Bgra8UnormSrgb => return wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8UnormSrgb => return wgpu::TextureFormat::Rgba8Unorm,
            _ => {}
        }
    }
    wgpu::TextureFormat::Bgra8Unorm
}

/// Resolve `(physical_width, physical_height, scale_factor)` for `window`, falling back on `wasm32`
/// to the `<canvas>` `getBoundingClientRect() * devicePixelRatio` when `winit`'s `ResizeObserver`
/// has not yet populated `window.inner_size()` (`(0, 0)` on initial resumed tick).
#[must_use]
pub fn resolve_window_physical_size(
    window: &Window,
    fallback_logical: (u32, u32),
) -> (u32, u32, f32) {
    let scale = (window.scale_factor() as f32).clamp(0.25, 8.0);
    let inner = window.inner_size();
    if inner.width > 0 && inner.height > 0 {
        return (inner.width, inner.height, scale);
    }
    #[cfg(target_arch = "wasm32")]
    {
        use winit::platform::web::WindowExtWebSys;
        if let Some(canvas) = window.canvas() {
            let rect = canvas.get_bounding_client_rect();
            let pw = (rect.width() * f64::from(scale)).round() as u32;
            let ph = (rect.height() * f64::from(scale)).round() as u32;
            if pw > 0 && ph > 0 {
                return (pw, ph, scale);
            }
        }
        if let Some(win) = web_sys::window() {
            let vw = win
                .inner_width()
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let vh = win
                .inner_height()
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let pw = (vw * f64::from(scale)).round() as u32;
            let ph = (vh * f64::from(scale)).round() as u32;
            if pw > 0 && ph > 0 {
                return (pw, ph, scale);
            }
        }
    }
    let pw = ((fallback_logical.0.max(1) as f32) * scale).round() as u32;
    let ph = ((fallback_logical.1.max(1) as f32) * scale).round() as u32;
    (pw.max(1), ph.max(1), scale)
}

/// Build a [`wgpu::SurfaceConfiguration`] enforcing the non-sRGB contract (`REN-1`).
pub fn surface_configuration(
    capabilities: &wgpu::SurfaceCapabilities,
    width: u32,
    height: u32,
    vsync: bool,
    max_texture_dim: u32,
) -> Result<wgpu::SurfaceConfiguration, String> {
    let preferred_non_srgb = select_non_srgb_surface_format(capabilities);
    let (format, view_formats) = if capabilities.formats.contains(&preferred_non_srgb) {
        (preferred_non_srgb, Vec::new())
    } else if let Some(&srgb_base) = capabilities.formats.iter().find(|fmt| {
        matches!(
            (fmt, preferred_non_srgb),
            (
                wgpu::TextureFormat::Bgra8UnormSrgb,
                wgpu::TextureFormat::Bgra8Unorm
            ) | (
                wgpu::TextureFormat::Rgba8UnormSrgb,
                wgpu::TextureFormat::Rgba8Unorm
            )
        )
    }) {
        (srgb_base, vec![preferred_non_srgb])
    } else if let Some(&first) = capabilities.formats.first() {
        (first, Vec::new())
    } else {
        return Err("surface reported no supported texture formats".into());
    };

    let alpha_mode = capabilities
        .alpha_modes
        .first()
        .copied()
        .ok_or_else(|| "surface reported no supported alpha modes".to_string())?;

    let max_dim = max_texture_dim.max(1);
    Ok(wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        view_formats,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width: width.clamp(1, max_dim),
        height: height.clamp(1, max_dim),
        present_mode: if vsync {
            wgpu::PresentMode::AutoVsync
        } else {
            wgpu::PresentMode::AutoNoVsync
        },
        alpha_mode,
        desired_maximum_frame_latency: 2,
    })
}

impl RenderDevice {
    /// Initialize a headless device/queue with no window surface (for offscreen tests,
    /// `AgentView`, and `myce audit`) (`REN-1`).
    pub async fn new_headless_async() -> Result<Self, String> {
        let instance = new_instance();
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|err| format!("no wgpu adapter available: {err}"))?;
        let (device, queue) = request_device(&adapter).await?;
        Ok(Self {
            instance,
            adapter,
            device,
            queue,
        })
    }

    /// Blocking native wrapper around [`Self::new_headless_async`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_headless() -> Result<Self, String> {
        pollster::block_on(Self::new_headless_async())
    }

    /// Initialize device, surface, and non-sRGB surface configuration for `window` (`REN-1`).
    pub async fn new_for_surface_async(
        window: Arc<Window>,
        vsync: bool,
    ) -> Result<
        (
            Self,
            wgpu::Surface<'static>,
            wgpu::SurfaceConfiguration,
            wgpu::SurfaceCapabilities,
        ),
        String,
    > {
        let instance = new_instance();
        let surface = instance
            .create_surface(window.clone())
            .map_err(|err| format!("failed to create wgpu surface: {err}"))?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: Some(&surface),
                apply_limit_buckets: false,
            })
            .await
            .map_err(|err| format!("no compatible wgpu adapter: {err}"))?;
        let (device, queue) = request_device(&adapter).await?;
        let capabilities = surface.get_capabilities(&adapter);
        let (phys_w, phys_h, _scale) = resolve_window_physical_size(&window, (1280, 720));
        let config = surface_configuration(
            &capabilities,
            phys_w,
            phys_h,
            vsync,
            device.limits().max_texture_dimension_2d,
        )?;
        surface.configure(&device, &config);
        Ok((
            Self {
                instance,
                adapter,
                device,
                queue,
            },
            surface,
            config,
            capabilities,
        ))
    }

    /// Blocking native wrapper around [`Self::new_for_surface_async`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_for_surface(
        window: Arc<Window>,
        vsync: bool,
    ) -> Result<
        (
            Self,
            wgpu::Surface<'static>,
            wgpu::SurfaceConfiguration,
            wgpu::SurfaceCapabilities,
        ),
        String,
    > {
        pollster::block_on(Self::new_for_surface_async(window, vsync))
    }

    /// Construct a lightweight `sgl_2d::canvas::Gpu` handle sharing this device and queue.
    #[must_use]
    pub fn to_sgl_2d_gpu(&self) -> sgl_2d::canvas::Gpu {
        sgl_2d::canvas::Gpu {
            device: self.device.clone(),
            queue: self.queue.clone(),
        }
    }

    /// Allocate an offscreen non-sRGB `Rgba8Unorm` render target for SGL3D/SGL2D capture (`REN-1`).
    #[must_use]
    pub fn create_offscreen_rgba8_target(
        &self,
        width: u32,
        height: u32,
        label: &str,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }
}
