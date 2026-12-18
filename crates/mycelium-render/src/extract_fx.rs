//! Shared ECS selection and uploads for scene effects.
use crate::{FloatingOriginTracker, RenderDevice, glb_loader::GlbKey};
use glam::Vec3;
use mycelium_api::{Component, WorldHost, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_schema::{AssetId, EntityFlags, EntityId};
use sgl_3d::{Scene, SceneError, ShaderResource, ShaderResourceId};

pub(crate) fn entity_flags(world: &World, entity: EntityId) -> EntityFlags {
    world
        .entities()
        .get(entity)
        .map_or(EntityFlags::DEFAULT_ACTOR, |s| s.flags)
}

pub(crate) fn visit<T: Component>(
    world: &World,
    require_visible: bool,
    mut f: impl FnMut(EntityId, T, WorldTransform3d, EntityFlags),
) {
    let Some(id) = world.component_id_by_slug(T::SCHEMA.slug) else {
        return;
    };
    let Some(wt) = world.component_id_by_slug(WorldTransform3d::SCHEMA.slug) else {
        return;
    };
    world.for_each_read_pages(&[id, wt], &[], &mut |entities, cols| {
        let size = T::SCHEMA.size;
        let pose_size = WorldTransform3d::SCHEMA.size;
        for (i, &entity) in entities.iter().enumerate() {
            let flags = entity_flags(world, entity);
            if !flags.contains(EntityFlags::ENABLED)
                || (require_visible && !flags.contains(EntityFlags::VISIBLE))
            {
                continue;
            }
            let c = &cols[0][i * size..(i + 1) * size];
            let t = &cols[1][i * pose_size..(i + 1) * pose_size];
            f(
                entity,
                T::read_component_bytes(c),
                WorldTransform3d::read_component_bytes(t),
                flags,
            );
        }
    });
}

pub(crate) fn single<T: Component>(
    world: &World,
    origin: &FloatingOriginTracker,
    require_visible: bool,
    active: impl Fn(T) -> bool,
) -> Option<(EntityId, T, WorldTransform3d, Vec3)> {
    let mut result = None;
    visit(world, require_visible, |id, c, t, _| {
        if active(c) && result.is_none_or(|(old, _, _, _)| id < old) {
            result = Some((id, c, t, origin.relative_transform(&t)));
        }
    });
    result
}

pub(crate) fn matches(key: GlbKey, asset: AssetId, shader: AssetId) -> bool {
    (!asset.is_none() || !shader.is_none())
        && (asset.is_none() || asset == key.asset)
        && (shader.is_none() || shader == key.shader)
}

pub(crate) fn phase_tick(seconds: f32) -> i32 {
    (seconds * 30.).floor() as i32
}

pub(crate) struct FieldTexture {
    pub id: ShaderResourceId,
    texture: wgpu::Texture,
}

impl FieldTexture {
    pub fn new(
        scene: &mut Scene,
        gpu: &RenderDevice,
        side: u32,
        volume: bool,
    ) -> Result<Self, SceneError> {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(if volume { "fog field" } else { "ray emission" }),
            size: wgpu::Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: if volume { side } else { 1 },
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: if volume {
                wgpu::TextureDimension::D3
            } else {
                wgpu::TextureDimension::D2
            },
            format: if volume {
                wgpu::TextureFormat::Rgba8Unorm
            } else {
                wgpu::TextureFormat::Rgba16Float
            },
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let id = scene.add_shader_resource(if volume {
            ShaderResource::Texture3d(texture.clone())
        } else {
            ShaderResource::Texture2d(texture.clone())
        })?;
        Ok(Self { id, texture })
    }

    pub fn upload(
        &self,
        scene: &mut Scene,
        gpu: &RenderDevice,
        bytes: &[u8],
    ) -> Result<(), SceneError> {
        let size = self.texture.size();
        gpu.queue.write_texture(
            self.texture.as_image_copy(),
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes.len() as u32 / size.height / size.depth_or_array_layers),
                rows_per_image: Some(size.height),
            },
            size,
        );
        scene.shader_resource_written(self.id)
    }
}

impl crate::SceneExtractor {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_scene_fx(
        &mut self,
        world: &World,
        origin: &FloatingOriginTracker,
        scene: &mut Scene,
        gpu: &RenderDevice,
        glbs: &crate::GlbModelRegistry,
        materials: &mut crate::PbrMaterialRegistry,
        assets: &mut crate::AssetSource,
        dt: f32,
    ) -> Result<(), String> {
        self.fog_fields
            .sync(world, origin, scene, gpu)
            .map_err(|e| format!("fog fields: {e}"))?;
        self.emission
            .sync(world, scene, gpu, glbs, materials, assets)
            .map_err(|e| format!("ray emission: {e}"))?;
        let in_history = self.in_history_preview();
        self.particles
            .sync(world, origin, scene, gpu, assets, dt, in_history)
            .map_err(|e| format!("particles: {e}"))
    }
}
