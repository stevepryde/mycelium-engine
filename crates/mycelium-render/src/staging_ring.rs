//! Persistent triple-buffered `MAP_READ` staging ring for stall-free GPU readback (`CAP-1`, `D-14`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

const MAP_PENDING: u8 = 0;
const MAP_READY: u8 = 1;
const MAP_FAILED: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    Free,
    Copied { frame_id: u64 },
    Mapping { frame_id: u64 },
}

struct StagingSlot {
    buffer: wgpu::Buffer,
    state: SlotState,
    map_flag: Arc<AtomicU8>,
}

/// Persistent pool of 3 pre-allocated `MAP_READ | COPY_DST` buffers aligned to
/// `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT` (`256` bytes) for stall-free async frame capture (`CAP-1`).
pub struct TripleStagingRing {
    slots: [StagingSlot; Self::SLOT_COUNT],
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
    allocations: u64,
}

impl TripleStagingRing {
    /// Fixed number of pre-allocated ring slots (`CAP-1`).
    pub const SLOT_COUNT: usize = 3;

    /// Allocate a 3-slot staging ring sized for `width x height` `Rgba8` textures.
    #[must_use]
    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let padded_bytes_per_row = padded_rgba8_row_bytes(w);
        let byte_size = u64::from(padded_bytes_per_row) * u64::from(h);
        let slots = std::array::from_fn(|i| StagingSlot {
            buffer: create_staging_buffer(device, byte_size, i),
            state: SlotState::Free,
            map_flag: Arc::new(AtomicU8::new(MAP_PENDING)),
        });
        Self {
            slots,
            width: w,
            height: h,
            padded_bytes_per_row,
            allocations: Self::SLOT_COUNT as u64,
        }
    }

    /// Resize the ring if `(width, height)` changed; no-op when dimensions already match.
    pub fn resize(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        if w == self.width && h == self.height {
            return;
        }
        let padded_bytes_per_row = padded_rgba8_row_bytes(w);
        let byte_size = u64::from(padded_bytes_per_row) * u64::from(h);
        for (i, slot) in self.slots.iter_mut().enumerate() {
            slot.buffer = create_staging_buffer(device, byte_size, i);
            slot.state = SlotState::Free;
            slot.map_flag.store(MAP_PENDING, Ordering::Release);
        }
        self.width = w;
        self.height = h;
        self.padded_bytes_per_row = padded_bytes_per_row;
        self.allocations = self.allocations.saturating_add(Self::SLOT_COUNT as u64);
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub const fn padded_bytes_per_row(&self) -> u32 {
        self.padded_bytes_per_row
    }

    /// Total number of `wgpu::Buffer` allocations performed since creation (stays constant in steady state).
    #[must_use]
    pub const fn allocations(&self) -> u64 {
        self.allocations
    }

    #[must_use]
    pub fn free_slots(&self) -> usize {
        self.slots
            .iter()
            .filter(|s| matches!(s.state, SlotState::Free))
            .count()
    }

    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.slots
            .iter()
            .any(|s| !matches!(s.state, SlotState::Free))
    }

    /// Select a `Free` slot, encode `copy_texture_to_buffer`, and mark it `Copied`.
    /// Returns `None` if all 3 slots are occupied or `texture` is smaller than `(width, height)`.
    pub fn encode_frame_copy(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        frame_id: u64,
    ) -> Option<usize> {
        let tex_size = texture.size();
        if tex_size.width < self.width || tex_size.height < self.height {
            return None;
        }
        let (idx, slot) = self
            .slots
            .iter_mut()
            .enumerate()
            .find(|(_, s)| matches!(s.state, SlotState::Free))?;

        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &slot.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_bytes_per_row),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        slot.map_flag.store(MAP_PENDING, Ordering::Release);
        slot.state = SlotState::Copied { frame_id };
        Some(idx)
    }

    /// Initiate non-blocking `map_async(MapMode::Read)` on all `Copied` slots (`CAP-1`).
    pub fn kick_async_maps(&mut self) {
        for slot in &mut self.slots {
            let SlotState::Copied { frame_id } = slot.state else {
                continue;
            };
            let flag = Arc::clone(&slot.map_flag);
            flag.store(MAP_PENDING, Ordering::Release);
            slot.buffer
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |res| {
                    let state = if res.is_ok() { MAP_READY } else { MAP_FAILED };
                    flag.store(state, Ordering::Release);
                });
            slot.state = SlotState::Mapping { frame_id };
        }
    }

    /// Non-blockingly poll `device` and drain tight `RGBA8` pixels from any `Ready` slots,
    /// unmapping and recycling them to `Free` (`CAP-1`).
    pub fn poll_completed(&mut self, device: &wgpu::Device) -> Vec<(u64, Vec<u8>)> {
        let _ = device.poll(wgpu::PollType::Poll);
        let row_bytes = (self.width * 4) as usize;
        let stride = self.padded_bytes_per_row as usize;
        let height = self.height as usize;
        let mut completed = Vec::new();

        for slot in &mut self.slots {
            let SlotState::Mapping { frame_id } = slot.state else {
                continue;
            };
            match slot.map_flag.load(Ordering::Acquire) {
                MAP_READY => {
                    if let Ok(mapped) = slot.buffer.slice(..).get_mapped_range() {
                        let mut pixels = Vec::with_capacity(row_bytes * height);
                        for row in 0..height {
                            let start = row * stride;
                            pixels.extend_from_slice(&mapped[start..start + row_bytes]);
                        }
                        drop(mapped);
                        completed.push((frame_id, pixels));
                    }
                    slot.buffer.unmap();
                    slot.map_flag.store(MAP_PENDING, Ordering::Release);
                    slot.state = SlotState::Free;
                }
                MAP_FAILED => {
                    slot.map_flag.store(MAP_PENDING, Ordering::Release);
                    slot.state = SlotState::Free;
                }
                _ => {}
            }
        }

        completed.sort_unstable_by_key(|(frame_id, _)| *frame_id);
        completed
    }
}

#[inline]
const fn padded_rgba8_row_bytes(width: u32) -> u32 {
    let unpadded = width.saturating_mul(4);
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    unpadded.div_ceil(align) * align
}

fn create_staging_buffer(device: &wgpu::Device, byte_size: u64, slot_idx: usize) -> wgpu::Buffer {
    let label = match slot_idx {
        0 => "mycelium-staging-ring-slot-0",
        1 => "mycelium-staging-ring-slot-1",
        _ => "mycelium-staging-ring-slot-2",
    };
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: byte_size.max(4),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}
