//! The headless host: a fixed-step loop with no window and no GPU.
//!
//! A [`Host`] is woken at least every [`WAKE`], to poll whatever feeds it (a
//! control channel, a network session), and stepped at a fixed rate from a
//! monotonic clock. [`run`] drives it in real time; [`Driver`] drives it
//! with time the caller supplies, so runs are deterministic. This crate
//! knows nothing about the game world.

use std::time::{Duration, Instant};

use sgl_core::time::{CatchUp, FixedClock};

/// Most fixed steps one wake runs. Time owed beyond them after a stall is
/// dropped, so the simulation slows instead of spiralling.
const MAX_STEPS_PER_WAKE: u32 = 5;

/// The longest [`run`] sleeps between two wakes, and how long the steps of
/// [`Stepping::Steps`] may run before the next wake.
pub const WAKE: Duration = Duration::from_millis(4);

/// What the simulation does until the next wake, chosen by [`Host::wake`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stepping {
    /// Run as many fixed steps as elapsed time calls for.
    Run,
    /// Run no steps. Elapsed time is not accumulated.
    Pause,
    /// Run up to this many steps now, whatever the elapsed time, but stop
    /// once [`WAKE`] has passed since the first began, so the host is woken
    /// on time. At least one step runs. The host counts the steps that ran
    /// in [`Host::step`].
    Steps(u32),
}

/// What the loop drives. Per wake it calls [`wake`](Self::wake), then
/// [`step`](Self::step) zero or more times.
pub trait Host {
    /// Called on every wake, before any step, whether or not the host
    /// steps. Poll control channels and the network here. `None` ends the
    /// run.
    fn wake(&mut self) -> Option<Stepping>;

    /// One fixed simulation step.
    fn step(&mut self);
}

/// The per-wake sequence: the hook, then the fixed steps that are due.
pub struct Driver {
    clock: FixedClock,
}

impl Driver {
    /// A driver that steps `tick_hz` times a second.
    pub fn new(tick_hz: f32) -> Self {
        Self {
            clock: FixedClock::with_catch_up(
                tick_hz,
                CatchUp {
                    max_steps_per_frame: MAX_STEPS_PER_WAKE,
                    max_debt_steps: 0,
                },
            ),
        }
    }

    /// The length of one fixed step: `advance(host, driver.tick())` runs
    /// exactly one step of a running host.
    pub fn tick(&self) -> Duration {
        self.clock.fixed_step()
    }

    /// Wake `host` as if `elapsed` had passed since the last wake, and run
    /// the steps it asks for. Returns how long the caller may sleep before
    /// the next wake (never longer than [`WAKE`], nor past the moment the
    /// next step is due), or `None` when the host ended the run.
    pub fn advance<H: Host + ?Sized>(
        &mut self,
        host: &mut H,
        elapsed: Duration,
    ) -> Option<Duration> {
        match host.wake()? {
            Stepping::Run => {
                self.clock.begin_frame(elapsed);
                while self.clock.step() {
                    host.step();
                }
                self.clock.finish();
                // `alpha` is the part of the next step already owed.
                let due = self.clock.fixed_step().mul_f32(1.0 - self.clock.alpha);
                Some(due.min(WAKE))
            }
            Stepping::Pause => Some(WAKE),
            Stepping::Steps(steps) => {
                let started = Instant::now();
                for _ in 0..steps {
                    host.step();
                    if started.elapsed() >= WAKE {
                        break;
                    }
                }
                // The host has an answer to give, or more steps to ask for.
                Some(Duration::ZERO)
            }
        }
    }
}

/// Drive `host` at `tick_hz` steps a second from the monotonic clock,
/// sleeping between wakes, until [`Host::wake`] returns `None`.
pub fn run<H: Host + ?Sized>(tick_hz: f32, host: &mut H) {
    let mut driver = Driver::new(tick_hz);
    let mut last = Instant::now();
    loop {
        let now = Instant::now();
        let Some(sleep) = driver.advance(host, now - last) else {
            return;
        };
        last = now;
        std::thread::sleep(sleep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records what the driver asked of it.
    struct Probe {
        stepping: Stepping,
        wakes: u32,
        steps: u32,
        /// How long each step takes.
        step_time: Duration,
        /// When set, the run ends at the first wake after it.
        until: Option<Instant>,
    }

    impl Probe {
        fn new(stepping: Stepping) -> Self {
            Self {
                stepping,
                wakes: 0,
                steps: 0,
                step_time: Duration::ZERO,
                until: None,
            }
        }
    }

    impl Host for Probe {
        fn wake(&mut self) -> Option<Stepping> {
            if self.until.is_some_and(|until| Instant::now() >= until) {
                return None;
            }
            self.wakes += 1;
            Some(self.stepping)
        }
        fn step(&mut self) {
            self.steps += 1;
            std::thread::sleep(self.step_time);
        }
    }

    #[test]
    fn steps_follow_elapsed_time_and_the_hook_runs_while_paused() {
        let mut driver = Driver::new(10.0);
        let mut host = Probe::new(Stepping::Run);
        // 0.35 s at 10 Hz is three steps.
        driver.advance(&mut host, Duration::from_millis(350));
        assert_eq!(host.steps, 3);

        host.stepping = Stepping::Pause;
        for _ in 0..3 {
            driver.advance(&mut host, Duration::from_secs(1));
        }
        assert_eq!(host.wakes, 4, "the hook runs on every wake");
        assert_eq!(host.steps, 3, "a paused host does not step");

        host.stepping = Stepping::Steps(2);
        driver.advance(&mut host, Duration::ZERO);
        assert_eq!(host.steps, 5, "stepping ignores elapsed time");

        // Paused time was not banked: resuming runs only the new wake's
        // step (with the 0.05 s left over from the first).
        host.stepping = Stepping::Run;
        driver.advance(&mut host, Duration::from_millis(60));
        assert_eq!(host.steps, 6);
    }

    #[test]
    fn a_stall_is_not_replayed() {
        let mut driver = Driver::new(10.0);
        let mut host = Probe::new(Stepping::Run);
        // Ten seconds late: a hundred steps are owed.
        driver.advance(&mut host, Duration::from_secs(10));
        assert!(
            (1..=10).contains(&host.steps),
            "{} steps after a stall",
            host.steps
        );
        let after_stall = host.steps;
        driver.advance(&mut host, driver.tick());
        assert_eq!(host.steps, after_stall + 1, "back to one step a tick");
    }

    #[test]
    fn the_sleep_ends_when_the_next_step_is_due_or_within_a_few_milliseconds() {
        const FEW_MS: Duration = Duration::from_millis(5);
        // At 10 Hz the next step is far off: the host is woken meanwhile.
        let mut slow = Driver::new(10.0);
        for stepping in [Stepping::Run, Stepping::Pause] {
            let sleep = slow.advance(&mut Probe::new(stepping), Duration::from_millis(30));
            assert!(sleep.is_some_and(|sleep| sleep <= FEW_MS), "{sleep:?}");
        }
        // At 1000 Hz, 0.3 ms in, the next step is due in 0.7 ms.
        let mut fast = Driver::new(1000.0);
        let sleep = fast
            .advance(&mut Probe::new(Stepping::Run), Duration::from_micros(300))
            .unwrap();
        let due = Duration::from_micros(700);
        assert!(
            sleep <= due + Duration::from_micros(1) && sleep + Duration::from_micros(1) >= due,
            "{sleep:?}"
        );
    }

    #[test]
    fn a_long_run_of_steps_is_split_between_wakes_and_none_are_lost() {
        let mut driver = Driver::new(60.0);
        let mut host = Probe::new(Stepping::Pause);
        host.step_time = Duration::from_millis(2);
        while host.steps < 40 {
            let before = host.steps;
            host.stepping = Stepping::Steps(40 - before);
            driver.advance(&mut host, Duration::ZERO);
            let ran = host.steps - before;
            // Each step takes at least 2 ms, so a wake is due after two.
            assert!((1..=2).contains(&ran), "{ran} steps in one wake");
        }
        assert_eq!(host.steps, 40);
        assert!(host.wakes >= 20, "woken {} times", host.wakes);
    }

    #[test]
    fn the_real_loop_steps_at_the_tick_rate_and_wakes_between_steps() {
        const RUN: Duration = Duration::from_millis(400);
        let mut host = Probe::new(Stepping::Run);
        let started = Instant::now();
        host.until = Some(started + RUN);
        run(50.0, &mut host);
        let ran = started.elapsed();
        // 50 Hz: a step every 20 ms. A loaded machine may run late and drop
        // owed time, but never runs ahead.
        let owed = (ran.as_secs_f64() * 50.0) as u32;
        assert!(host.steps <= owed, "{} steps in {ran:?}", host.steps);
        assert!(host.steps >= owed / 2, "{} steps in {ran:?}", host.steps);
        // A loop that slept from one step to the next would wake once a step.
        assert!(
            host.wakes > host.steps * 3 / 2,
            "{} wakes for {} steps",
            host.wakes,
            host.steps
        );
    }
}
