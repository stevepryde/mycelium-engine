//! Native window lifecycle. Device discovery and reopen can block on the OS.
//! Keep both off the frame path, including while the pause menu is up.
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use rodio::cpal::{
    self,
    traits::{DeviceTrait, HostTrait},
};
use sgl_audio::{AudioEngine, AudioError, Bus};

use super::AudioBridge;

#[derive(PartialEq)]
struct Route {
    id: cpal::DeviceId,
    rate: u32,
    channels: u16,
    format: cpal::SampleFormat,
}

fn default_route() -> Option<Route> {
    let device = cpal::default_host().default_output_device()?;
    let config = device.default_output_config().ok()?;
    Some(Route {
        id: device.id().ok()?,
        rate: config.sample_rate(),
        channels: config.channels(),
        format: config.sample_format(),
    })
}

pub(super) struct WindowOutput {
    ready: Receiver<AudioEngine>,
    // Dropping the window wakes and stops the monitor.
    _stop: Sender<()>,
}

impl WindowOutput {
    fn watch(mut route: Option<Route>, mut retry: bool) -> std::io::Result<Self> {
        let (tx, ready) = mpsc::sync_channel(1);
        let (stop, cancel) = mpsc::channel();
        std::thread::Builder::new()
            .name("audio-output".into())
            .spawn(move || {
                while let Err(RecvTimeoutError::Timeout) =
                    cancel.recv_timeout(Duration::from_secs(1))
                {
                    let current = default_route();
                    if !retry && current == route {
                        continue;
                    }
                    route = current;
                    if route.is_none() && !retry {
                        // Remember removal even if the same device comes back.
                        continue;
                    }
                    match AudioEngine::open() {
                        Ok(engine) => {
                            if tx.send(engine).is_err() {
                                break;
                            }
                            retry = false;
                        }
                        Err(err) => {
                            if !retry {
                                log::warn!(
                                    "Audio output changed but could not be opened: {err}. Retrying."
                                );
                            }
                            retry = true;
                        }
                    }
                }
            })?;
        Ok(Self { ready, _stop: stop })
    }
}

impl AudioBridge {
    pub(crate) fn for_window() -> Self {
        Self::with_initial_output(default_route(), Self::new_live())
    }

    fn with_initial_output(route: Option<Route>, initial: Result<Self, AudioError>) -> Self {
        let mut audio = initial.unwrap_or_else(|err| {
            log::warn!("Audio output unavailable: {err}. Retrying.");
            Self::new_headless()
        });
        match WindowOutput::watch(route, audio.engine.is_headless()) {
            Ok(output) => audio.output = Some(output),
            Err(err) => log::warn!("Could not monitor audio output changes: {err}"),
        }
        audio
    }

    pub(crate) fn poll_output(&mut self, paused: bool) {
        let Some(mut next) = self.output.as_ref().and_then(|o| o.ready.try_recv().ok()) else {
            return;
        };
        next.set_paused(paused);
        next.set_muted(self.muted);
        next.set_listener(self.engine.listener());
        next.set_spatialization(self.engine.spatialization());
        next.set_reverb(self.engine.reverb());
        for bus in Bus::ALL {
            next.set_bus_volume(bus, self.engine.bus_volume(bus));
            next.set_bus_muted(bus, self.engine.is_bus_muted(bus));
            next.set_bus_paused(bus, self.engine.is_bus_paused(bus));
        }
        // IDs belong to one engine. Rebind manual clips and lazily load
        // disk/bundle clips on demand. Keep last_sound_seq intact.
        self.clips.retain(|_, entry| {
            let Some(bytes) = &entry.manual_bytes else {
                return false;
            };
            entry.clip_id = next.load_clip(&entry.name, bytes.clone());
            entry.load_count = entry.load_count.saturating_add(1);
            true
        });
        self.tracked_emitters.clear();
        self.engine = next;
        log::info!("Restored native game audio output");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FloatingOriginTracker;
    use mycelium_api::{
        AudioEmitter3d, AudioSettings, PlaySoundEvent, SimRole, SystemCtx, WorldHost,
        WorldTransform3d,
    };
    use mycelium_ecs::World;
    use mycelium_schema::{AssetId, ChunkCoord, EntityFlags, SymbolId};

    #[test]
    fn replacement_resumes_muted_loop_without_replaying_old_cues() {
        let mut audio = AudioBridge::new_headless();
        let (tx, ready) = mpsc::sync_channel(1);
        let (_stop, _) = mpsc::channel();
        audio.output = Some(WindowOutput { ready, _stop });
        let origin = FloatingOriginTracker::new(ChunkCoord::default(), 32.0);
        let mut world = World::new(1, 60, SimRole::Standalone);
        let entity = world.reserve_entity();
        world.queue_spawn(entity, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
        world.flush_commands();
        let clip = AssetId(42);
        audio.load_clip(clip, "loop", vec![1, 2, 3]);
        world
            .insert_component(entity, WorldTransform3d::default())
            .unwrap();
        world
            .insert_component(
                entity,
                AudioEmitter3d {
                    clip,
                    volume: 1.0,
                    range: 20.0,
                    playing: true,
                    looping: true,
                },
            )
            .unwrap();
        world
            .insert_component(entity, AudioSettings { muted: false })
            .unwrap();
        SystemCtx::new(&mut world).emit(PlaySoundEvent::global_2d(clip, 0.7));
        audio.sync_from_world(&world, &origin);
        assert_eq!(audio.oneshots_played(), 1);
        world
            .insert_component(entity, AudioSettings { muted: true })
            .unwrap();
        audio.sync_from_world(&world, &origin);

        tx.send(AudioEngine::headless()).unwrap();
        audio.poll_output(false);
        audio.sync_from_world(&world, &origin);
        assert_eq!(audio.emitter_mix(entity).unwrap().gain, 0.0);
        world
            .insert_component(entity, AudioSettings { muted: false })
            .unwrap();
        audio.sync_from_world(&world, &origin);
        assert!(audio.emitter_mix(entity).unwrap().gain > 0.0);
        assert_eq!(audio.oneshots_played(), 1);
        SystemCtx::new(&mut world).emit(PlaySoundEvent::global_2d(clip, 0.7));
        audio.sync_from_world(&world, &origin);
        assert_eq!(audio.oneshots_played(), 2);
    }

    #[test]
    #[ignore = "requires a working native output device"]
    fn failed_start_recovers_on_the_same_device_while_paused() {
        let mut audio = AudioBridge::with_initial_output(
            default_route(),
            Err(AudioError::DeviceOpen("simulated startup failure".into())),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while audio.engine.is_headless() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            audio.poll_output(true);
        }
        assert!(
            !audio.engine.is_headless(),
            "SGL did not open the native output"
        );
    }
}
