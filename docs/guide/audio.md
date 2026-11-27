# Audio

Mycelium plays 3D spatialized audio and 2D ambient or one-shot sound through
two built-in components (`audio_listener` and `audio_source3d`) and two Nybl
script functions (`play_sound` and `play_sound_at`). No feature flag is needed
in the client shell: native desktop builds play live stereo-panned audio, while
headless servers, game tests and machines without an audio device run silently.

## Listener

Place an `audio_listener` component on the entity that represents the player's
ears (usually the camera or character head), alongside `transform3d`:

```ron
(
    name: "player_camera",
    components: (
        transform3d: (position: (0.0, 1.7, 5.0)),
        camera3d: (),
        audio_listener: (volume: 1.0),
    ),
)
```

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `active` | `Bool` | `true` | Whether this listener can be selected. |
| `volume` | `Float` | `1.0` | Master volume multiplier, clamped to `0.0..=2.0`. |
| `muted` | `Bool` | `false` | Silence all output without resetting emitter state. |
| `paused` | `Bool` | `false` | Pause active playback without resetting emitter state. |

- **Selection.** The lowest live enabled entity id with `audio_listener` and
  `active: true` is the active listener. Disabling the entity or an ancestor
  skips it.
- **Fallback.** If no active `audio_listener` exists, the client automatically
  uses the active `camera3d` entity (with master volume `1.0`, unmuted and
  unpaused). With neither, the listener sits at `(0, 0, 0)` facing `-Z` with
  `+Y` up.
- **Orientation.** The listener's position, forward (`-Z`) and up (`+Y`) come
  from the entity's `world_transform3d`, matching 3D cameras (topic `3d`).

## Continuous and ambient emitters (`audio_source3d`)

Add `audio_source3d` to an entity for looping beds, music or world-placed sound
sources:

```ron
(
    children: [
        // 3D positional torch: fades to silence at 12 m and pans with the listener.
        (
            name: "torch",
            components: (
                transform3d: (position: (4.0, 1.5, -2.0)),
                audio_source3d: (
                    clip: "audio/torch.wav",
                    volume: 0.8,
                    range: 12.0,
                    looping: true,
                    playing: true,
                ),
            ),
        ),
        // 2D ambient music/room bed: `range: 0.0` ignores distance and stays centred.
        (
            name: "ambience",
            components: (
                audio_source3d: (
                    clip: "audio/cave-bed.mp3",
                    volume: 0.5,
                    range: 0.0,
                    looping: true,
                    playing: true,
                ),
            ),
        ),
    ],
)
```

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `clip` | `Str` | `""` | Path to an audio file under `game/` (e.g. `"audio/torch.wav"`). Empty plays nothing. |
| `volume` | `Float` | `1.0` | Linear volume multiplier. |
| `range` | `Float` | `16.0` | Attenuation radius in metres. `<= 0.0` plays as non-positional 2D ambient audio. |
| `looping` | `Bool` | `true` | Loop continuously while playing. |
| `playing` | `Bool` | `true` | Whether the emitter is actively playing. |

- **3D vs 2D ambient.** With `range > 0.0`, the emitter uses the entity's world
  position for quadratic distance attenuation (silent at or beyond `range`) and
  constant-power stereo panning relative to the active listener. Set
  `range: 0.0` for non-positional 2D music or room beds.
- **Lifecycle.** Disabling (`enabled: false`) or removing an entity stops and
  removes its emitter. Scripts can toggle `playing`, change `volume` or swap
  `clip` at runtime through `components("audio_source3d")`.

## One-shot sound cues (`play_sound` and `play_sound_at`)

Trigger transient effects (footsteps, impacts, UI clicks) from any behaviour
handler with two host functions:

| Function | Arguments | Effect |
| --- | --- | --- |
| `play_sound(clip, volume)` | `clip: Str`, `volume: Float` (`>= 0.0`) | Play a non-positional 2D one-shot sound. |
| `play_sound_at(clip, position, range, volume)` | `clip: Str`, `position: Vec3`, `range: Float` (`> 0.0`), `volume: Float` (`>= 0.0`) | Play a 3D spatial one-shot sound at `position` with attenuation `range` in metres. |

Note the argument order for `play_sound_at`: `position`, then `range`, then
`volume`. All arguments are required (`position` must be a `Vec3`, `range` must
be finite and `> 0`, and `volume` must be finite and `>= 0`).

```nybl
components("transform3d")

pub fn on_hit(me, event) {
    play_sound("audio/ui-chime.wav", 0.6)
    play_sound_at("audio/impact.wav", me.transform3d.position, 14.0, 0.9)
    return me
}
```

- **Effects, not asks.** Like `spawn` and `send`, sound calls are queued as
  effects when the handler returns. Calling `play_sound` or `play_sound_at`
  inside `answer_<ask>` is refused because asks are read-only.
- **Ephemeral.** One-shot cues are never saved in `snapshot_world` and are
  cleared by `restore_world` and `load_scene`. Up to 64 one-shot cues are kept
  per step.

## Audio files and hot reload

- **Formats.** Native playback decodes **WAV (PCM)** and **MP3** files.
- **Paths.** Store audio files anywhere under `game/` (for example
  `game/audio/step.wav`) and reference them relative to `game/`
  (`"audio/step.wav"`). Exported builds pack them into `game.bundle`
  automatically.
- **Lazy loading.** Clips load on first use. A missing file is remembered so it
  is not re-read every tick until a file change arrives.
- **Hot reload.** Saving, replacing, adding or deleting an audio file under
  `game/` refreshes or drops the cached clip in the running client without a
  restart. Prefab and script edits to `audio_listener` and `audio_source3d`
  also apply live.

## Multiplayer and browser playback

- **Components replicate.** Both `audio_listener` and `audio_source3d` are
  `replicated: true`. The server controls them, and all clients — including
  late joiners — receive the current listener and emitter state.
- **One-shot cues replicate.** When an authority behaviour on the server calls
  `play_sound` or `play_sound_at`, the queued cues are sent in that step's
  update and played on every currently-joined client. Late-joining clients do
  not replay historical one-shot cues from earlier ticks.
- **Client-only cues.** A `side("presentation")` behaviour on a client may also
  call `play_sound` or `play_sound_at` for local feedback (for instance, local
  UI clicks) without touching replicated components.
- **Headless and tests.** Servers and `run_tests` run with a headless audio
  engine and need no audio hardware.
- **Browser playback.** Browser roles (`web`, `web-client` and `export web`)
  play live spatialized audio through the browser's Web Audio API (`AudioContext`,
  `decodeAudioData`, `StereoPannerNode`, `GainNode`). Browsers decode WAV, MP3
  and other browser-supported formats asynchronously (same-tick `play_sound` /
  `audio_source3d` calls queue until decoding finishes) and automatically unlock
  suspended contexts on the first user interaction.
