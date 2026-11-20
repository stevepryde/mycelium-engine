# mycelium-server

The headless host: a fixed-step loop with no window and no GPU. It knows
nothing about the game world: a host implements `Host`, and
`mycelium-engine`'s `serve` is the one that runs a game with it. It depends
on `sgl-core` alone, so a build with it compiles neither wgpu nor winit.

## Running a host

```rust
mycelium_server::run(60.0, &mut host);
```

`run(tick_hz, host)` blocks until the host ends the run. It reads the
monotonic clock, and between wakes it sleeps until the next step is due or
for `WAKE` (4 ms), whichever is sooner.

`Driver` runs the same sequence with time the caller supplies:
`Driver::new(tick_hz)`, then `advance(&mut host, elapsed)`, which returns
how long the caller may sleep, or `None` once the host has ended the run.
`advance(&mut host, driver.tick())` runs exactly one step of a running host.

## The host trait

Per wake the loop calls, in order:

| Method | When |
| --- | --- |
| `wake(&mut self) -> Option<Stepping>` | Every wake, stepping or not. Poll control channels and the network here. `None` ends the run. |
| `step(&mut self)` | Zero or more fixed steps. |

`Stepping::Run` runs the steps elapsed time calls for (at most 5 per wake;
time owed beyond that after a stall is dropped). `Stepping::Pause` runs none
and banks no time. `Stepping::Steps(n)` runs up to `n` whatever the elapsed
time, stopping once `WAKE` has passed (at least one runs), so a long run
spreads over wakes; the host counts the steps it got, and the next wake
follows at once.
