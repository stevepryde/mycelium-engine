//! Offscreen `Rgba8` texture target and async/blocking GPU `MAP_READ` helper (`CAP-1`).

#[cfg(feature = "render-3d")]
use std::sync::{Arc, Mutex};
#[cfg(feature = "render-3d")]
use std::task::{Poll, Waker};

use glam::Vec2;
use mycelium_api::{Component, Sprite2d, Transform2d, WorldHost};
use mycelium_ecs::World;
use sgl_2d::{
    assets::{Handle, Texture},
    canvas::{DrawList, SpriteInstance},
};

#[cfg(feature = "render-3d")]
use crate::device::RenderDevice;

pub(crate) fn populate_2d_draw_list(world: &World, white: Handle<Texture>, list: &mut DrawList) {
    list.clear();
    let (Some(sprite_cid), Some(t2d_cid)) = (
        world.component_id_by_slug(Sprite2d::SCHEMA.slug),
        world.component_id_by_slug(Transform2d::SCHEMA.slug),
    ) else {
        return;
    };
    let required = [sprite_cid, t2d_cid];
    world.for_each_read_pages(&required, &[], &mut |entities, cols| {
        let sp_sz = Sprite2d::SCHEMA.size;
        let tr_sz = Transform2d::SCHEMA.size;
        for row in 0..entities.len() {
            let sp = Sprite2d::read_component_bytes(&cols[0][row * sp_sz..(row + 1) * sp_sz]);
            if !sp.visible {
                continue;
            }
            let tr = Transform2d::read_component_bytes(&cols[1][row * tr_sz..(row + 1) * tr_sz]);
            let mut inst = SpriteInstance::new(white, tr.position);
            inst.scale = Vec2::new(sp.size.x * tr.scale.x, sp.size.y * tr.scale.y);
            inst.rot = tr.rotation;
            inst.z = tr.z_order;
            inst.color = sp.color.to_array();
            if sp.screen_space {
                list.push_screen(inst);
            } else {
                list.push(inst);
            }
        }
    });
}

#[cfg(feature = "render-3d")]
pub(crate) struct OffscreenTarget {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub readback_buf: wgpu::Buffer,
    pub width: u32,
    pub height: u32,
    pub padded_bytes_per_row: u32,
}

#[cfg(feature = "render-3d")]
impl OffscreenTarget {
    pub fn new(device: &RenderDevice, width: u32, height: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let (texture, view) =
            device.create_offscreen_rgba8_target(w, h, "mycelium-render offscreen rgba8");
        let unpadded = w * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bytes_per_row = unpadded.div_ceil(align) * align;
        let readback_buf = device.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mycelium-render offscreen readback"),
            size: u64::from(padded_bytes_per_row) * u64::from(h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Self {
            texture,
            view,
            readback_buf,
            width: w,
            height: h,
            padded_bytes_per_row,
        }
    }
}

#[cfg(feature = "render-3d")]
pub(crate) async fn map_read_buffer(
    device: &wgpu::Device,
    buffer: &wgpu::Buffer,
) -> Result<(), String> {
    #[derive(Default)]
    struct MapState {
        result: Option<Result<(), wgpu::BufferAsyncError>>,
        waker: Option<Waker>,
    }
    let state = Arc::new(Mutex::new(MapState::default()));
    let cloned = Arc::clone(&state);
    buffer.map_async(wgpu::MapMode::Read, .., move |result| {
        if let Ok(mut guard) = cloned.lock() {
            guard.result = Some(result);
            if let Some(waker) = guard.waker.take() {
                waker.wake();
            }
        }
    });
    #[cfg(not(target_arch = "wasm32"))]
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|err| format!("wgpu device poll failed: {err}"))?;
    #[cfg(target_arch = "wasm32")]
    let _ = device;

    std::future::poll_fn(|cx| {
        let mut guard = state.lock().expect("map mutex poisoned");
        if let Some(res) = guard.result.take() {
            Poll::Ready(res.map_err(|err| format!("buffer map failed: {err}")))
        } else {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    })
    .await
}
