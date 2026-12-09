//! Built-in engine components and events shared across simulation, world, rendering,
//! director tools, and `game-logic` (`WORLD-1`, `PHYS-4`, `NAV-3`, `REN-1`..`REN-9`).

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use mycelium_macros::{Component, Event, Tune};
use mycelium_schema::{AssetId, ChunkCoord, PodEntityId, SymbolId};

/// Local 2D transform (`position`, `rotation` radians, `scale`).
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable, Component)]
#[component(slug = "transform2d", replicated, predicted, spatial, pod)]
#[repr(C)]
pub struct Transform2d {
    pub position: Vec2,
    pub scale: Vec2,
    pub rotation: f32,
    pub z_order: f32,
}

impl Default for Transform2d {
    fn default() -> Self {
        Self {
            position: Vec2::ZERO,
            scale: Vec2::ONE,
            rotation: 0.0,
            z_order: 0.0,
        }
    }
}

/// Local 3D transform relative to parent entity (`WORLD-1`).
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable, Component)]
#[component(slug = "transform3d", replicated, predicted, spatial, pod)]
#[repr(C)]
pub struct Transform3d {
    pub rotation: Quat,
    pub position: Vec3,
    pub _pad0: f32,
    pub scale: Vec3,
    pub _pad1: f32,
}

impl Default for Transform3d {
    fn default() -> Self {
        Self {
            rotation: Quat::IDENTITY,
            position: Vec3::ZERO,
            _pad0: 0.0,
            scale: Vec3::ONE,
            _pad1: 0.0,
        }
    }
}

impl Transform3d {
    #[must_use]
    pub fn from_xyz(x: f32, y: f32, z: f32) -> Self {
        Self {
            position: Vec3::new(x, y, z),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn to_mat4(self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.position)
    }
}

/// Large-world chunked root 3D transform (`(ChunkCoord, LocalPos)`, `WORLD-1`, `D-15`).
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable, Component)]
#[component(slug = "world_transform3d", replicated, predicted, spatial, pod)]
#[repr(C)]
pub struct WorldTransform3d {
    pub rotation: Quat,
    pub chunk: ChunkCoord,
    pub _pad0: i32,
    pub local_position: Vec3,
    pub _pad1: f32,
    pub scale: Vec3,
    pub _pad2: f32,
}

impl Default for WorldTransform3d {
    fn default() -> Self {
        Self {
            rotation: Quat::IDENTITY,
            chunk: ChunkCoord::ZERO,
            _pad0: 0,
            local_position: Vec3::ZERO,
            _pad1: 0.0,
            scale: Vec3::ONE,
            _pad2: 0.0,
        }
    }
}

impl WorldTransform3d {
    /// Normalize `local_position` into `[0.0, chunk_size)` while updating `chunk`.
    pub fn normalize(&mut self, chunk_size: f32) {
        if chunk_size <= 0.0 || !self.local_position.is_finite() {
            return;
        }
        let inv = 1.0 / chunk_size;
        let dx = (self.local_position.x * inv).floor() as i32;
        let dy = (self.local_position.y * inv).floor() as i32;
        let dz = (self.local_position.z * inv).floor() as i32;
        if dx != 0 || dy != 0 || dz != 0 {
            self.chunk.x = self.chunk.x.saturating_add(dx);
            self.chunk.y = self.chunk.y.saturating_add(dy);
            self.chunk.z = self.chunk.z.saturating_add(dz);
            self.local_position -= Vec3::new(dx as f32, dy as f32, dz as f32) * chunk_size;
        }
    }

    /// Compute position offset from `reference_chunk` in metres without catastrophic cancellation (`WORLD-1`).
    #[must_use]
    pub fn relative_to_chunk(&self, reference_chunk: ChunkCoord, chunk_size: f32) -> Vec3 {
        let dc = self.chunk.to_ivec3() - reference_chunk.to_ivec3();
        dc.as_vec3() * chunk_size + self.local_position
    }
}

/// Kinematic 3D character/actor mover backed by `sgl-physics` (`PHYS-4`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "mover3d", replicated, predicted)]
#[repr(C)]
pub struct Mover3d {
    pub velocity: Vec3,
    pub radius: f32,
    pub half_height: f32,
    #[tune(min = 0.0, max = 1.5, step = 0.05, unit = "m")]
    pub step_height: f32,
    #[tune(min = 0.0, max = 2.0, step = 0.05, unit = "m")]
    pub snap_distance: f32,
    pub skin: f32,
    pub normal_threshold: f32,
    pub ledge_drop: f32,
    pub soft_push_limit: f32,
    pub collision_mask: u32,
    pub floor_normal: Vec3,
    pub floor_entity: PodEntityId,
    pub grounded: bool,
    pub drop_through: bool,
}

impl Default for Mover3d {
    fn default() -> Self {
        Self {
            velocity: Vec3::ZERO,
            radius: 0.4,
            half_height: 0.5,
            step_height: 0.35,
            snap_distance: 0.2,
            skin: 0.01,
            normal_threshold: 0.7,
            ledge_drop: 0.0,
            soft_push_limit: 0.0,
            collision_mask: u32::MAX,
            floor_normal: Vec3::Y,
            floor_entity: PodEntityId::NONE,
            grounded: false,
            drop_through: false,
        }
    }
}

/// Kinematic 2D mover backed by `sgl-physics` (`PHYS-4`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "mover2d", replicated, predicted)]
#[repr(C)]
pub struct Mover2d {
    pub velocity: Vec2,
    pub half_extents: Vec2,
    pub radius: f32,
    pub step_height: f32,
    pub snap_distance: f32,
    pub skin: f32,
    pub collision_mask: u32,
    pub grounded: bool,
    pub bounce: bool,
}

impl Default for Mover2d {
    fn default() -> Self {
        Self {
            velocity: Vec2::ZERO,
            half_extents: Vec2::splat(8.0),
            radius: 0.0,
            step_height: 0.0,
            snap_distance: 0.0,
            skin: 0.05,
            collision_mask: u32::MAX,
            grounded: false,
            bounce: false,
        }
    }
}

/// 3D collider volume (`shape_kind`: 0 = Box, 1 = Sphere, 2 = Capsule, 3 = MeshAsset) (`PHYS-2`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "collider3d", replicated, spatial)]
#[repr(C)]
pub struct Collider3d {
    pub half_extents: Vec3,
    pub radius: f32,
    pub half_height: f32,
    pub offset: Vec3,
    pub cut_normal: Vec3,
    pub cut_offset: f32,
    pub mesh_asset: AssetId,
    pub layers: u32,
    pub shape_kind: u32,
    pub is_sensor: bool,
    pub has_cut: bool,
    pub active: bool,
}

impl Default for Collider3d {
    fn default() -> Self {
        Self {
            half_extents: Vec3::splat(0.5),
            radius: 0.5,
            half_height: 0.5,
            offset: Vec3::ZERO,
            cut_normal: Vec3::ZERO,
            cut_offset: 0.0,
            mesh_asset: AssetId::NONE,
            layers: 1,
            shape_kind: 0,
            is_sensor: false,
            has_cut: false,
            active: true,
        }
    }
}

/// Built-in 3D NavMesh agent steering component (`NAV-3`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "nav_agent3d", replicated)]
#[repr(C)]
pub struct NavAgent3d {
    pub goal_chunk: ChunkCoord,
    pub goal_local: Vec3,
    #[tune(min = 0.5, max = 30.0, step = 0.25, unit = "m/s")]
    pub max_speed: f32,
    pub arrival_radius: f32,
    pub profile_id: u32,
    pub has_goal: bool,
    pub reached_goal: bool,
    pub path_blocked: bool,
}

impl Default for NavAgent3d {
    fn default() -> Self {
        Self {
            goal_chunk: ChunkCoord::ZERO,
            goal_local: Vec3::ZERO,
            max_speed: 5.0,
            arrival_radius: 0.5,
            profile_id: 0,
            has_goal: false,
            reached_goal: false,
            path_blocked: false,
        }
    }
}

/// 3D renderable mesh or GLB asset (`primitive_kind`: 0 = Box, 1 = Sphere, 2 = Capsule, 3 = Asset) (`REN-5`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "mesh3d", replicated)]
#[repr(C)]
pub struct Mesh3d {
    pub asset: AssetId,
    pub shader: AssetId,
    pub base_color: Vec4,
    pub emissive: Vec3,
    pub shader_data: Vec4,
    pub primitive_kind: u32,
    pub casts_shadow: bool,
    pub outlined: bool,
    pub visible: bool,
}

impl Default for Mesh3d {
    fn default() -> Self {
        Self {
            asset: AssetId::NONE,
            shader: AssetId::NONE,
            base_color: Vec4::ONE,
            emissive: Vec3::ZERO,
            shader_data: Vec4::ZERO,
            primitive_kind: 0,
            casts_shadow: true,
            outlined: false,
            visible: true,
        }
    }
}

/// 3D camera component (`REN-11`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "camera3d", replicated)]
#[repr(C)]
pub struct Camera3d {
    #[tune(min = 15.0, max = 120.0, step = 1.0, unit = "deg")]
    pub fov_y_degrees: f32,
    pub near: f32,
    pub far: f32,
    pub ortho_height: f32,
    pub priority: i32,
    pub visibility_mask: u32,
    pub orthographic: bool,
    pub active: bool,
    pub camera_cut: bool,
}

impl Default for Camera3d {
    fn default() -> Self {
        Self {
            fov_y_degrees: 60.0,
            near: 0.1,
            far: 2000.0,
            ortho_height: 10.0,
            priority: 0,
            visibility_mask: 0,
            orthographic: false,
            active: true,
            camera_cut: false,
        }
    }
}

/// Directional sun/moon light (`REN-7`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "directional_light3d", replicated)]
#[repr(C)]
pub struct DirectionalLight3d {
    pub color: Vec3,
    #[tune(min = 0.0, max = 120000.0, step = 100.0, unit = "lx")]
    pub illuminance: f32,
    #[tune(min = 0.0, max = 1000.0, step = 10.0, unit = "m")]
    pub shadow_distance: f32,
    pub shadow_cascades: u32,
    pub fog_energy: f32,
    pub visible: bool,
}

impl Default for DirectionalLight3d {
    fn default() -> Self {
        Self {
            color: Vec3::ONE,
            illuminance: 10_000.0,
            shadow_distance: 150.0,
            shadow_cascades: 4,
            fog_energy: 1.0,
            visible: true,
        }
    }
}

/// Local point, spot, or rect light (`shape`: 0 = Point, 1 = Spot, 2 = Rect) (`REN-7`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "light3d", replicated)]
#[repr(C)]
pub struct PointSpotLight3d {
    pub color: Vec3,
    #[tune(min = 0.0, max = 10000.0, step = 10.0, unit = "cd")]
    pub intensity: f32,
    #[tune(min = 0.1, max = 200.0, step = 0.5, unit = "m")]
    pub range: f32,
    pub radius: f32,
    pub inner_angle_deg: f32,
    pub outer_angle_deg: f32,
    pub shape: u32,
    pub casts_shadow: bool,
    pub visible: bool,
}

impl Default for PointSpotLight3d {
    fn default() -> Self {
        Self {
            color: Vec3::ONE,
            intensity: 200.0,
            range: 12.0,
            radius: 0.05,
            inner_angle_deg: 20.0,
            outer_angle_deg: 35.0,
            shape: 0,
            casts_shadow: false,
            visible: true,
        }
    }
}

/// Global sky, fog, bloom, and GI tuneable environment resource/component (`REN-7`).
#[derive(Clone, Copy, Debug, PartialEq, Component, Tune)]
#[component(slug = "environment3d", replicated, tuneable)]
#[tune_resource(slug = "environment3d")]
#[repr(C)]
pub struct Environment3d {
    pub sky_color: Vec3,
    pub ground_color: Vec3,
    #[tune(min = 0.0, max = 10.0, step = 0.05)]
    pub ambient_intensity: f32,
    pub fog_color: Vec3,
    #[tune(min = 0.0, max = 0.2, step = 0.001)]
    pub fog_density: f32,
    #[tune(min = 0.0, max = 1.0, step = 0.01)]
    pub bloom_strength: f32,
    #[tune(min = -8.0, max = 16.0, step = 0.1, unit = "EV")]
    pub exposure_ev100: f32,
    pub procedural_sky: bool,
    pub dynamic_gi: bool,
}

impl Default for Environment3d {
    fn default() -> Self {
        Self {
            sky_color: Vec3::new(0.45, 0.65, 0.95),
            ground_color: Vec3::new(0.18, 0.16, 0.14),
            ambient_intensity: 1.0,
            fog_color: Vec3::new(0.7, 0.8, 0.9),
            fog_density: 0.0,
            bloom_strength: 0.05,
            exposure_ev100: 10.0,
            procedural_sky: true,
            dynamic_gi: true,
        }
    }
}

/// 3D spatial or 2D ambient (`range <= 0.0`) audio emitter (`CAP-4`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "audio_emitter3d", replicated)]
#[repr(C)]
pub struct AudioEmitter3d {
    pub clip: AssetId,
    #[tune(min = 0.0, max = 2.0, step = 0.05)]
    pub volume: f32,
    #[tune(min = 0.0, max = 200.0, step = 1.0, unit = "m")]
    pub range: f32,
    pub looping: bool,
    pub playing: bool,
}

impl Default for AudioEmitter3d {
    fn default() -> Self {
        Self {
            clip: AssetId::NONE,
            volume: 1.0,
            range: 20.0,
            looping: true,
            playing: true,
        }
    }
}

/// 2D sprite or solid rect (`texture == AssetId::NONE`) (`REN-1`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "sprite2d", replicated)]
#[repr(C)]
pub struct Sprite2d {
    pub texture: AssetId,
    pub size: Vec2,
    pub color: Vec4,
    pub screen_space: bool,
    pub visible: bool,
}

impl Default for Sprite2d {
    fn default() -> Self {
        Self {
            texture: AssetId::NONE,
            size: Vec2::splat(16.0),
            color: Vec4::ONE,
            screen_space: false,
            visible: true,
        }
    }
}

/// 2D HUD / world text label (`text` interned in host `Arena` via `SymbolId`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "text2d", replicated)]
#[repr(C)]
pub struct Text2d {
    pub text: SymbolId,
    pub font_size: f32,
    pub color: Vec4,
    pub align: u32,
    pub screen_space: bool,
    pub visible: bool,
}

impl Default for Text2d {
    fn default() -> Self {
        Self {
            text: SymbolId::EMPTY,
            font_size: 18.0,
            color: Vec4::ONE,
            align: 0,
            screen_space: true,
            visible: true,
        }
    }
}

/// Built-in 3D collision contact event emitted during `Physics` (`PHYS-4`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Event)]
#[event(slug = "collision3d")]
#[repr(C)]
pub struct CollisionEvent3d {
    pub entity_a: PodEntityId,
    pub entity_b: PodEntityId,
    pub normal: Vec3,
    pub is_sensor: bool,
}
