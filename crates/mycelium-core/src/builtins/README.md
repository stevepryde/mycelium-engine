# Built-in components and events

The engine declares these in every game, beside `transform`, `transform3d` and the engine
events `tick`, `spawned`, `removed`, `scene_loaded`, `action_pressed`,
`action_released`, `player_joined` and `player_left`. A game cannot
redeclare any of them, and scripts cannot send `collision` or `timer`. Use
them in prefabs and in a behaviour's `components(..)` like any other
component.

The drawing and animation components, `transform` and `transform3d` are replicated: a server sends them
to its clients. The `graphics3d` settings apply locally. `motion`, `collider` and `timer` are not, and their systems
run only where the world has authority: standalone and on a server.

2D coordinates are canvas units, y down. Every field is optional in a prefab;
leave one out and it takes the default shown.

## 2D drawing

Data only: the client draws them, a headless world ignores them. Each is
placed by its entity's world transform. `color` is `#rrggbb` or `#rrggbbaa`.
Higher `z` draws on top. `screen: true` places the entity in canvas
coordinates, unaffected by the camera.

| Component | Field | Type | Default | Meaning |
| --- | --- | --- | --- | --- |
| `rect` | `size` | `Vec2` | `(16.0, 16.0)` | Width and height, centred on the entity. |
| `circle` | `radius` | `Float` | `8.0` | Centred on the entity. |
| `sprite` | `texture` | `Str` | `""` | Image path in the content directory. |
| | `size` | `Vec2` | `(0.0, 0.0)` | Drawn size; `(0, 0)` uses the image's own. `color` tints it. |
| `tile_strip` | `left` | `Str` | `""` | Optional left end-cap image path in the content directory. |
| | `center` | `Str` | `""` | Optional repeating middle tile image path in the content directory. |
| | `right` | `Str` | `""` | Optional right end-cap image path in the content directory. |
| | `size` | `Vec2` | `(0.0, 0.0)` | Total strip `(width, height)` in world/canvas units (`0` uses native tile size). Partial final tiles clip cleanly instead of stretching. |
| | `tile_size` | `Vec2` | `(0.0, 0.0)` | Optional drawn `(width, height)` of one tile; `(0, 0)` scales tiles uniformly to match strip height. |
| `text` | `text` | `Str` | `""` | One line of text. |
| | `size` | `Float` | `16.0` | Height in canvas units. |
| | `align` | `Str` | `"center"` | `left`, `center` or `right` of the entity's position. |
| `camera` | `zoom` | `Float` | `1.0` | Above 0. The view is centred on and rotated by this entity's transform, showing `canvas / zoom` units. With several cameras the lowest entity id is used; with none, world (0, 0) is the canvas's top-left corner. |

`rect`, `circle`, `sprite`, `tile_strip` and `text` also have `color: Str` (default
`"#ffffff"`), `z: Float` (default `0.0`), `screen: Bool` (default `false`) and
`visible: Bool` (default `true`).

## 3D drawing

Use `transform3d` to place meshes, cameras, lights and particles in a right-handed
space with metres as units and +Y up. Cameras and lights face local −Z.

| Component | Field | Type | Default | Meaning |
| --- | --- | --- | --- | --- |
| `mesh3d` | `shape` | `Str` | `"box"` | Built-in box or sphere. |
| | `model` | `Str` | `""` | GLB path in the content directory. A nonempty path takes priority over the shape. |
| | `color` | `Str` | `"#ffffff"` | Base colour for the primitive. |
| | `visible` | `Bool` | `true` | Hides this mesh when `false`. |
| | `casts_shadow` | `Bool` | `true` | Whether shadows, rays and probe captures include this instance. |
| | `mobility` | `Str` | `"moving"` | `"moving"` or `"static"` instance hint. |
| | `outlined` | `Bool` | `false` | Includes this instance in the scene outline selection. |
| `camera3d` | `fov_y` | `Float` | `60.0` | Perspective vertical field of view in degrees. The lowest camera entity id is active. |
| | `near` | `Float` | `0.1` | Positive near clipping distance in metres. |
| | `far` | `Float` | `1000.0` | Far clipping distance in metres (orthographic). |
| | `projection` | `Str` | `"perspective"` | `"perspective"` or `"orthographic"`. |
| | `ortho_height` | `Float` | `10.0` | Orthographic vertical span in world metres. |
| | `cut` | `Bool` | `false` | Signals a camera cut/teleport to reset temporal history. |
| | `visibility_mask` | `Int` | `0` | Bitmask of enabled material visibility groups. |
| | `dof_focus_distance` | `Float` | `10.0` | Depth-of-field focus plane distance in metres. |
| | `dof_f_number` | `Float` | `1.0` | Depth-of-field aperture f-number. |
| | `dof_sensor_height` | `Float` | `0.01866` | Depth-of-field sensor height in metres. |
| | `motion_blur_shutter` | `Float` | `0.5` | Motion blur shutter angle fraction (`0.5` = 180°). |
| `directional_light3d` | `color` | `Str` | `"#ffffff"` | Light colour. |
| | `illuminance` | `Float` | π | Strength of the directional light (lux). |
| | `shadow_distance` | `Float` | `0.0` | Directional shadow depth in metres. Zero disables shadows. |
| | `shadow_cascades` | `Int` | `2` | Number of directional shadow cascades (`1..=4`). |
| | `shadow_opacity` | `Float` | `1.0` | Shadow darkness (`0.0..=1.0`). |
| | `fog_energy` | `Float` | `1.0` | Volumetric fog scattering multiplier. |
| | `angular_diameter` | `Float` | `0.53` | Light disc angular diameter in degrees. |
| | `visible` | `Bool` | `true` | Turns off this directional light when `false`. |
| `light3d` | `shape` | `Str` | `"point"` | `"point"`, `"spot"`, or `"rect"` (shines along local −Z; rect width along +X). |
| | `color` | `Str` | `"#ffffff"` | Light colour. |
| | `intensity` | `Float` | `25.0` | Luminous intensity (candela). |
| | `range` | `Float` | `7.0` | Attenuation cutoff radius in metres. |
| | `radius` | `Float` | `0.025` | Source sphere radius in metres (point/spot). |
| | `inner_angle` / `outer_angle` | `Float` | `20.0` / `35.0` | Spotlight cone half-angles in degrees. |
| | `width` / `height` | `Float` | `1.0` / `1.0` | Rectangle light emitter dimensions in metres. |
| | `casts_shadow` / `shadow_opacity` | `Bool` / `Float` | `false` / `1.0` | Local shadow casting and darkness (`0.0..=1.0`). |
| | `specular` / `fog_energy` / `baked` | `Float` / `Float` / `Bool` | `1.0` / `0.0` / `false` | Specular scale, volumetric fog energy, and baked-light flag. |
| | `visible` | `Bool` | `true` | Turns off this light when `false`. |
| `dynamic_gi_volume3d` | `spacing`, `probes_x/y/z`, `centered`, `visible` | `Vec3`, `Int`, `Bool` | `(2,2,2)`, `8/4/8`, `true`, `true` | DDGI dynamic diffuse GI probe lattice (lowest visible entity wins). |
| `fog_volume3d` | `size`, `density`, `color`, `edge_fade`, `visible` | `Vec3`, `Float`, `Str`, `Bool` | `(2,2,2)`, `1.0`, `"#ffffff"`, `0.1`, `true` | Localized volumetric fog box placed by `transform3d`. |
| `mist3d` | `visible` | `Bool` | `true` | Ground mist billboard position styled by `environment3d.mist_*`. |
| `planar_reflector3d` | `normal`, `visible` | `Vec3`, `Bool` | `(0,1,0)`, `true` | Planar mirror/water reflector bound to this entity's opaque/masked `mesh3d` materials. |
| `reflection_probe3d` | `size`, `blend`, `box_projection`, `proxy_size`, `face_size`, `hidden_groups`, `refresh`, `visible` | `Vec3`, `Bool`, `Int`, `Str` | `(10,10,10)`, `(0.5,0.5,0.5)`, `true`, `(0,0,0)`, `128`, `0`, `"once"`, `true` | Live GPU-captured specular reflection probe (`refresh`: `"once"`, `"always"`, `"face_per_frame"`). |
| `material_override` | `tint` | `Str` | `"#ffffff"` | Multiplicative albedo tint for `mesh3d`. |
| | `alpha` | `Float` | `1.0` | Opacity multiplier (`0.0..=1.0`); values below `1.0` blend translucently. |
| | `emissive` | `Str` | `"#000000"` | Additive emissive colour. |
| | `emissive_strength` | `Float` | `0.0` | Linear HDR multiplier applied to `emissive`. |
| | `enabled` | `Bool` | `true` | Toggles the override without removing the component. |
| `particles3d` | `rate` | `Float` | `12.0` | Continuous emission rate (particles per second) while `active`. |
| | `burst` | `Int` | `0` | One-shot burst emitted on spawn, burst change, or `active` `false -> true`. |
| | `lifetime` | `Float` | `1.0` | Particle lifetime in seconds. |
| | `speed` | `Float` | `2.0` | Launch speed in m/s along local `+Y`. |
| | `spread` | `Float` | `30.0` | Cone half-angle in degrees around local `+Y` (`180.0` = full sphere). |
| | `gravity` | `Vec3` | `(0.0, -4.0, 0.0)` | Acceleration in m/s². |
| | `size_start` | `Float` | `0.15` | Billboard size at birth in metres. |
| | `size_end` | `Float` | `0.02` | Billboard size at death in metres. |
| | `color_start` | `Str` | `"#ffaa44"` | Starting hex colour (`#rrggbb` or `#rrggbbaa`). |
| | `color_end` | `Str` | `"#ff3300"` | Ending hex colour (`#rrggbb` or `#rrggbbaa`). |
| | `emissive` | `Float` | `1.5` | HDR glow multiplier (`> 1.0` uses additive blending; `<= 1.0` uses alpha blending). |
| | `active` | `Bool` | `true` | Whether continuous emission is running; live particles finish their lifetime. |
| | `visible` | `Bool` | `true` | Hides rendered particles when `false`. |
| `graphics3d` | `preset` | `Str` | `"low"` | Quality preset (`"low"`, `"high"`). The lowest settings entity ID wins. |
| | `resolution` | `Str` | `"canvas"` | `"canvas"`, `"preset"`, `"720p"`, `"1080p"`, `"native"`, `"three_quarter"`, or `"half"`. |
| | `upscaling` | `Str` | `"off"` | Spatial reconstruction (`"off"`, `"on"`). |
| | `antialiasing` | `Str` | `""` | `""` (falls back to `smaa`), `"preset"`, `"off"`, `"smaa"`, `"taa"`, `"fsr3"` (also accepts legacy `"fsr2"`). |
| | `smaa` / `smaa_quality` | `Str` | `"off"` / `""` | SMAA quality (`"off"`, `"low"`, `"medium"`, `"high"`, `"ultra"`). |
| | `fsr_quality` | `Str` | `"quality"` | `"native_aa"`, `"quality"`, `"balanced"`, `"performance"`, `"ultra_performance"`. |
| | `sharpening` / `sharpness` | `Str` / `Float` | `"preset"` / `0.8` | RCAS sharpening (`"preset"`, `"off"`, `"on"`) and strength (`0.0..=1.0`). |
| | `anisotropic_filtering` | `Str` | `"8x"` | `"off"`, `"2x"`, `"4x"`, `"8x"`, `"16x"`. |
| | `bloom` | `Str` | `"preset"` | `"preset"` (follows `environment3d.bloom`), `"off"`, `"on"`. |
| | `tone_mapping` | `Str` | `"khronos_pbr_neutral"` | `"khronos_pbr_neutral"`, `"aces_filmic"`, `"agx"`. |
| | `shadow_quality` / `soft_shadows` | `Str` | `"high"` / `"preset"` | Shadow map quality (`"low"`, `"high"`) and contact-hardening (`"preset"`, `"off"`, `"on"`). |
| | `ambient_occlusion` | `Str` | `"off"` | XeGTAO quality (`"off"`, `"low"`, `"medium"`, `"high"`, `"ultra"`). |
| | `screen_space_indirect` | `Str` | `"off"` | SSGI quality (`"off"`, `"low"`, `"high"`). |
| | `screen_space_reflections` / `reflection_method` | `Str` | `"off"` / `"crystal"` | SSR (`"off"`, `"half"`, `"full"`) and method (`"crystal"`, `"velvet"`). |
| | `world_space_reflections` / `planar_reflections` | `Str` | `"off"` / `"half"` | WSR (`"off"`, `"moving"`, `"all"`) and planar reflections (`"off"`, `"quarter"`, `"half"`, `"full"`). |
| | `hardware_ray_tracing` / `ray_traced_shadows` / `ray_traced_shadow_quality` | `Bool` / `Bool` / `Str` | `false` / `false` / `"preset"` | Hardware ray tracing and ray-traced shadows (`"preset"`, `"low"`, `"high"`). |
| | `contact_shadows` / `occlusion_culling` | `Str` / `Bool` | `"off"` / `false` | Contact shadows (`"off"`, `"short"`, `"medium"`, `"long"`) and two-phase GPU occlusion culling. |
| | `atmosphere` / `fog_quality` / `fog_filter` | `Bool` / `Str` / `Bool` | `true` / `"high"` / `true` | Volumetric fog/mist toggle, froxel quality (`"low"`, `"high"`), and Gaussian filter. |
| | `dynamic_gi` | `Str` | `"high"` | DDGI probe ray budget (`"off"`, `"low"`, `"high"`). |
| | `volume_paths` / `heat_distortion` | `Bool` | `true` / `false` | Measured volume paths and camera-path heat distortion. |
| | `depth_of_field` / `motion_blur` | `Str` | `"off"` / `"off"` | Depth of field (`"off"`, `"low"`, `"medium"`, `"high"`) and motion blur (`"off"`, `"reduced"`, `"full"`). |
| | `frame_rate` | `Str` | `"display"` | Presentation cap (`"display"`, `"60"`, `"90"`, `"120"`, `"144"`, `"240"`). |

The [3D guide](../../../../docs/guide/3d.md#light-a-scene) describes the
replicated `light3d` and `environment3d` components.

## Audio

Data only and replicated: the client audio driver reads them, while a server or headless world ignores them.

| Component | Field | Type | Default | Meaning |
| --- | --- | --- | --- | --- |
| `audio_listener` | `active` | `Bool` | `true` | Lowest live enabled entity with `active: true` wins; otherwise the client falls back to `camera3d`. |
| | `volume` | `Float` | `1.0` | Master volume multiplier, clamped to `0.0..=2.0`. |
| | `muted` | `Bool` | `false` | Mute all output without losing emitter state. |
| | `paused` | `Bool` | `false` | Pause all active playback. |
| `audio_source3d` | `clip` | `Str` | `""` | Audio clip path relative to the content directory (e.g. `"audio/cave-bed.wav"`). |
| | `volume` | `Float` | `1.0` | Emitter linear volume multiplier. |
| | `range` | `Float` | `16.0` | Attenuation radius in metres; `<= 0.0` plays as non-positional 2D ambient audio. |
| | `looping` | `Bool` | `true` | Loop continuously while playing. |
| | `playing` | `Bool` | `true` | Whether the emitter is actively playing. |

### Skeletal animation

`animation3d`, `bone3d` and `bone_rotation3d` are replicated children of a
`mesh3d` entity. The engine advances clip time and fades weights where the
world has authority. The client samples and blends the clips. The
[3D guide](../../../../docs/guide/3d.md#animate-a-model) shows them together.

| Component | Field | Type | Default | Meaning |
| --- | --- | --- | --- | --- |
| `animation3d` | `clip` | `Str` | `""` | Animation name in the parent's model. |
| | `time` | `Float` | `0.0` | Seconds, or clip lengths with `normalized`. Advances by `speed`. |
| | `speed` | `Float` | `1.0` | Time per second. |
| | `normalized` | `Bool` | `false` | Count `time` in clip lengths. |
| | `loop` | `Bool` | `true` | Wrap at the end. Otherwise hold the last pose; a normalized time stops at 1. |
| | `weight` | `Float` | `1.0` | Target weight. |
| | `fade` | `Float` | `0.0` | Seconds `blend` takes per unit of change towards `weight`. Zero is immediate. |
| | `blend` | `Float` | `0.0` | Kept by the engine: the weight shown. |
| | `layer` | `Int` | `0` | Layers apply in ascending order. Clips in one layer mix by weight. The lowest layer shows in full; each one above overrides those below by its total weight. |
| | `mask` | `List(Str)` | `[]` | Bones whose subtrees the clip poses. Empty poses all of them. |
| | `exclude` | `List(Str)` | `[]` | Bones whose subtrees it leaves alone. |
| | `additive` | `Bool` | `false` | Add the clip's change from its first frame. |
| `bone3d` | `bone` | `Str` | `""` | Place this entity in that bone's space of the parent's model. |
| `bone_rotation3d` | `bone` | `Str` | `""` | Bone of the parent's model to turn after its clips. |
| | `rotation` | `Vec3` | `(0.0, 0.0, 0.0)` | Intrinsic XYZ radians in the model's axes, about the bone's joint. |
| | `weight` | `Float` | `1.0` | Fraction of the rotation to apply. |
| | `absolute` | `Bool` | `false` | Turn from the rest orientation, replacing what the clips do to this bone. |

## Movement and collision

| Component | Field | Type | Default | Meaning |
| --- | --- | --- | --- | --- |
| `motion` | `velocity` | `Vec2` | `(0.0, 0.0)` | Canvas units per second, in world space. |
| `collider` | `size` | `Vec2` | `(16.0, 16.0)` | Width and height of a box. |
| | `radius` | `Float` | `0.0` | Above 0, the collider is a circle of this radius and `size` is ignored. |
| | `trigger` | `Bool` | `false` | Reports contact but blocks nothing and is never blocked. |
| | `bounce` | `Bool` | `false` | When this entity's motion hits a solid, reflect its velocity. |
| | `touching` | `List(Entity)` | `[]` | Kept by the engine: the colliders touching this one, ascending id. |

| Event | Payload | Sent |
| --- | --- | --- |
| `collision` | `other: Entity`, `normal: Vec2` | to both entities when two colliders start touching |

- **Movement.** Every step, each entity with `motion` and `transform` moves
  by `velocity × dt()`. Velocity is in world space; the engine converts the
  move into the entity's own `transform.position`.
- **Shapes.** A collider is centred on its entity, rotated by its world
  rotation (box colliders become oriented boxes; circles are
  rotation-invariant) and scaled by its world scale (a circle by the larger
  axis).
- **Solids.** A collider that is not a `trigger` is solid. Before movement
  sweeps, overlapping solid pairs where at least one entity has `motion`
  are separated cleanly (moving against static pushes the mover out; two
  movers split separation evenly). A moving solid is then swept along its
  whole path each step, so it cannot pass through another solid however
  fast it goes or however thin the other is. Where it would hit, it stops
  just short of the surface (0.01 units) and then:
  - with `bounce: true` its velocity is reflected off the surface, at the
    same speed, and it travels the rest of the step in the new direction;
    `motion.velocity` is updated.
  - with `bounce: false` it slides along the surface for the rest of the
    step. `motion.velocity` is left as the script set it, so it keeps
    pressing against the surface until a script changes it.

  Up to 4 contacts are resolved per entity per step; time left after the
  fourth is not travelled.
- **What moves what.** A solid without `motion` never moves: use one for
  walls and bricks. A moving solid with `bounce: false` can push another
  solid that has `motion` along the contact direction (recursively up to a
  bounded chain depth), stopping cleanly if the pushed solid is pinned
  against an obstacle. A bouncing solid reflects instead of pushing.
- **Triggers.** A `trigger` reports contact with any collider its path
  crosses, or that crosses it, never separates overlaps, and changes
  neither entity's movement.
- **Contact.** All enabled colliders are checked each step, including pairs
  where neither entity has `motion`. Two colliders are in contact during a
  step when a moving one hits or crosses the other, when a starting overlap
  is separated, or when they end the step touching (within 0.02 units).
- **Events.** `collision` is sent once per contact, when it starts: not
  again while the two stay in contact, and again after they part and meet
  once more. It goes to both entities, lower id first. `other` is the other
  entity; `normal` is the unit direction from the other entity towards this
  one at the contact, so the two entities receive opposite normals. A ball
  hitting a wall on its right gets `(-1, 0)`; the wall gets `(1, 0)`.
- **Current contacts.** Call `contacts(id)` (or `World::contacts(id)` from
  Rust) to query the colliders still in contact with `id` at the end of the
  latest movement step, sorted by ascending `other` id. Each entry has
  `other` (entity id), `normal` (current unit `Vec2` from `other` towards
  `id`, e.g. `(0, -1)` on a floor), and `trigger` (whether `other` is a
  trigger). Unlike `collider.touching` and `collision`, transient sweep
  hits that cleared before the end of the step (such as walking off a
  ledge) are omitted, and normals reflect the post-movement surface.
- **Order.** Entities move one at a time in ascending id, each against
  where the others are at that moment. Pairs' events are sent in ascending
  order of their lower id, then higher id.

## Timers

| Component | Field | Type | Default | Meaning |
| --- | --- | --- | --- | --- |
| `timer` | `interval` | `Float` | `1.0` | Seconds of game time between firings. |
| | `repeat` | `Bool` | `false` | Fire every `interval` instead of once. |
| | `running` | `Bool` | `true` | Counting. Set it to start or stop the timer. |
| | `elapsed` | `Float` | `0.0` | Seconds counted towards the next firing. |

| Event | Payload | Sent |
| --- | --- | --- |
| `timer` | none | to the timer's own entity when `interval` has passed |

- Each step a running timer adds `dt()` to `elapsed`, counting the step it
  was added in. It fires in the step `elapsed` reaches `interval`. At 60
  steps a second, a timer in the starting scene with `interval: 0.5` fires
  in step 30, when `time()` is 0.5.
- A one-shot timer then sets `running` to `false` and `elapsed` to 0; set
  `running` to `true` to run it again. A repeating timer keeps running and
  fires every `interval`.
- A timer fires at most once per step.
- One timer per entity. For several, put each on a child entity.

## The step

The built-in systems run in step 5 (see the step order): first movement and
collision, then timers. The `collision` and `timer` events they send are
delivered in step 6 of the same step, collisions first. A handler that
changes `motion.velocity` or `transform.position` there takes effect from
the next step's movement.

None of this needs a script. A behaviour only reacts to `collision` and
`timer`; a game rarely needs a `tick` handler.

## Example: Pong

The ball bounces off the walls and paddles in the engine. Its script only
serves it, speeds it up when a paddle hits it and serves it again after a
goal. The goals are triggers that count the balls they see. The scene's
camera centres the default 960 x 540 canvas on (0, 0).

```ron
// ball.prefab.ron
(
    description: "The ball. The engine moves it and bounces it off walls and paddles.",
    components: (
        transform: (),
        motion: (),
        collider: (radius: 6.0, bounce: true),
        circle: (radius: 6.0),
        ball: (),                      // ball.component.ron: speed: Float, default 300.0
    ),
    behaviours: ["ball"],
)
```

```ron
// paddle.prefab.ron
(
    description: "A bat moved by `move` events and stopped by the walls.",
    components: (
        transform: (),
        motion: (),
        collider: (size: (12.0, 80.0)),
        rect: (size: (12.0, 80.0)),
        paddle: (),                    // paddle.component.ron: speed: Float, default 400.0
    ),
    behaviours: ["paddle"],
)
```

```ron
// wall.prefab.ron
(
    description: "A solid bar along the top or bottom of the court.",
    components: (
        transform: (),
        collider: (size: (840.0, 8.0)),
        rect: (size: (840.0, 8.0)),
    ),
)
```

```ron
// goal.prefab.ron
(
    description: "A trigger behind a paddle: it reports the ball without stopping it.",
    components: (
        transform: (),
        collider: (size: (8.0, 540.0), trigger: true),
        goal: (),                      // goal.component.ron: points: Int
    ),
    behaviours: ["goal"],
)
```

```ron
// court.prefab.ron: the scene
(
    children: [
        (components: (transform: (), camera: ())),
        (prefab: "wall", components: (transform: (position: (0.0, 266.0)))),
        (prefab: "wall", components: (transform: (position: (0.0, -266.0)))),
        (prefab: "paddle", components: (transform: (position: (-360.0, 0.0)))),
        (prefab: "paddle", components: (transform: (position: (360.0, 0.0)))),
        (prefab: "goal", components: (transform: (position: (-412.0, 0.0)))),
        (prefab: "goal", components: (transform: (position: (412.0, 0.0)))),
        (prefab: "ball"),
    ],
)
```

```nybl
// ball.behaviour.nybl
components("transform", "motion", "ball")

pub fn on_spawned(me, event) {
    return serve(me)
}

pub fn on_collision(me, event) {
    if get(event.other, "goal") != none {
        me.transform.position = vec2(0.0, 0.0)
        return serve(me)
    }
    if get(event.other, "paddle") != none {
        // The engine has already bounced the ball; speed it up a little.
        me.motion.velocity.x *= 1.05
        me.motion.velocity.y *= 1.05
    }
    return me
}

// Send the ball towards a random side at a random angle.
fn serve(me) {
    let angle = random_range(-0.6, 0.6)
    let direction = 1.0
    if random() < 0.5 {
        direction = -1.0
    }
    me.motion.velocity = vec2(direction * angle.cos() * me.ball.speed, angle.sin() * me.ball.speed)
    return me
}
```

The paddle's script sets its velocity when input changes, and the walls
stop it:

```nybl
// paddle.behaviour.nybl; move.event.ron has direction: Float
components("motion", "paddle")

pub fn on_move(me, event) {
    me.motion.velocity = vec2(0.0, event.direction * me.paddle.speed)
    return me
}
```

```nybl
// goal.behaviour.nybl
components("goal")

pub fn on_collision(me, event) {
    if get(event.other, "ball") != none {
        me.goal.points += 1
    }
    return me
}
```
