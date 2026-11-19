# mycelium-client

Window or browser canvas, 2D rendering on `sgl-2d`, input, and the fixed-step
frame loop. It knows nothing about the game world: an app implements `App`
and describes each frame as a draw list.

## Running an app

```rust
mycelium_client::run(ClientConfig { tick_hz: 60.0, canvas: (960, 540), ..Default::default() }, app)?;
```

`run` opens a winit window and blocks (natively; in a browser it starts the
app and returns). `ClientConfig` sets the title, logical canvas size, initial
window size, tick rate, clear colour, visibility and vsync.

`Headless` drives the same app with no window, the caller supplying frame
time: `Headless::new(&config)?` renders offscreen on any GPU adapter
(native only); `Headless::without_gpu(&config)` only steps. Call
`advance(&mut app, elapsed)`; `advance(&mut app, client.tick())` runs exactly
one step.

## The app trait

Per frame the client calls, in order:

| Method | When |
| --- | --- |
| `init(&mut self, ctx)` | Once, before the first frame. |
| `frame(&mut self, ctx) -> Stepping` | Every frame, stepping or not. Poll control channels here. |
| `step(&mut self, actions, dt)` | Zero or more fixed steps, each with its own `ActionState`. |
| `draw(&mut self, frame, alpha)` | Once, if there is a renderer. Draw `lerp(previous, latest, alpha)`. |

`Stepping::Run` runs the steps elapsed time calls for (at most 5 per frame;
time owed beyond that is dropped). `Stepping::Pause` runs none and banks no
time. `Stepping::Steps(n)` runs exactly `n`. `Stepping::StepsWithin { steps,
budget }` runs up to `steps`, stopping once `budget` has passed (at least
one runs), so long runs spread over frames; the app counts the steps it
got. Paused and manually stepped frames draw with `alpha = 1`.

`Ctx` offers `input()` (bindings and injection), `load_texture(png_bytes)`,
`texture_size`, `canvas`, `capture()`, `set_title(..)` (ignored headless) and
`quit()`.

## Frame and draw list

Coordinates are y-down; rotations are radians, clockwise on screen.
`frame.camera` (`Camera2d { center, zoom }`) is recentred on the canvas
before each draw; the canvas shows `canvas_size / zoom` world units. The
canvas is rendered at its logical size and letterboxed into the window.

`frame.push(z, drawable)` queues a world item; `frame.push_screen(z,
drawable)` queues a screen item in canvas pixels, unaffected by the camera.
Every world item draws below every screen item; within a space lower `z`
draws first and equal `z` keeps push order.

`Drawable` is one of:

- `Sprite { texture, position, rotation, scale, tint }`: centred; `scale`
  multiplies the texture's pixel size. `Drawable::sprite(texture, pos)`.
- `Rect { center, size, rotation, color }`: `Drawable::rect(center, size, color)`.
- `Circle { center, radius, color }`: anti-aliased.
- `Line { from, to, width, color }`.
- `Text { text, position, size, color, align }`: one line; `position` is its
  top-left, top-centre or top-right per `align`. `Drawable::text(..)` is
  left-aligned.

Colours are straight-alpha sRGB `[f32; 4]`. Text uses the bundled IBM Plex
Sans Regular (SIL Open Font License 1.1, `assets/fonts/OFL.txt`).

## Capture

`ctx.capture()` (or `Headless::capture()`) reads the most recently rendered
frame back from the canvas render target, not the screen, so it works with
the window hidden or covered. From `App::frame` that is the previous frame.
`Capture { width, height, rgba }` is the logical canvas as opaque sRGB RGBA8
rows, top first; `pixel(x, y)` reads one pixel and `to_png()` encodes it.
Capture is native-only for now.

## Input

`Bindings { actions: BTreeMap<String, Vec<Binding>> }` maps action names to
`Binding::Key(KeyCode)` (physical key), `Mouse(MouseButton)`,
`PadButton(PadButton)` or `PadAxis(PadAxis, AxisDir)` (one half of a stick;
stick Y is positive up). Controller bindings match every connected
controller. Build it with `Bindings::default().bind("jump", Binding::Key(KeyCode::Space))`
and replace it at any time with `ctx.input().set_bindings(..)`.
`Bindings::from_names(&map)` builds it from action names to binding names
(`KeyW`, `ArrowLeft`, `MouseLeft`, `PadSouth`, `LeftStickLeft`, ...; the full
list is on `Binding::from_name`) and returns a message for each unknown name.
`ActionState::iter()` lists every bound or injected action.

Each step gets an `ActionState`; `get(name)` returns an `Action { pressed,
released, held, value, injected }` (unknown names read idle). `injected`
says injected input alone made this step's hold or edge. `pressed` and `released`
are edges for that step only; a tap between steps reports both. `value` is 1
for a held button and the deflection for a stick half-axis (zero inside a
0.2 deadzone; it holds the action from 0.5).

`ctx.input().inject_press(name)` holds an action until `inject_release(name)`,
merged with real input: the action is held while either holds it. `inject_tap(name)` holds it for exactly the next step. Injected
actions need not be bound. Losing window focus releases real input but keeps
injected presses. `block_real(true)` ignores real input, releasing what it
holds, until `block_real(false)`; injected input still works.

## Example

```text
cargo run -p mycelium-client --example bounce -- [--frames N] [--capture out.png] [--hidden] [--headless]
```
