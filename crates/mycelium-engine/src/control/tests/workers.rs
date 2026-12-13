use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

use mycelium_api::prelude::*;
use mycelium_protocol::{GameMessage, HostMessage, ToolContent, ToolOutcome};
use serde_json::{Value, json};

use crate::{EngineRuntime, control::ControlClient};

fn channel() -> (
    ControlClient,
    mpsc::Sender<HostMessage>,
    mpsc::Receiver<GameMessage>,
) {
    let (host, rx) = mpsc::channel();
    let (tx, replies) = mpsc::channel();
    (
        ControlClient {
            rx,
            tx,
            deferred: Default::default(),
        },
        host,
        replies,
    )
}

fn request(id: u64, tool: &str, args: Value) -> HostMessage {
    HostMessage::Request {
        id,
        tool: tool.into(),
        args,
    }
}

fn reply(
    rx: &mpsc::Receiver<GameMessage>,
    client: &ControlClient,
    rt: &mut EngineRuntime,
) -> (u64, ToolOutcome) {
    let start = Instant::now();
    loop {
        rt.poll_control(client);
        if let Ok(GameMessage::Response { id, outcome }) = rx.try_recv() {
            return (id, outcome);
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "missing worker reply"
        );
        std::thread::yield_now();
    }
}

fn body(result: ToolOutcome) -> Value {
    if let ToolOutcome::Ok { content } = &result
        && let Some(ToolContent::Text { text }) = content.first()
    {
        return serde_json::from_str(text).unwrap();
    }
    panic!("expected tool output, got {result:?}")
}

// A probe that cannot finish until the test has observed progress elsewhere.
fn gated_runtime(dir: &std::path::Path) -> (EngineRuntime, mpsc::Receiver<mpsc::Sender<()>>) {
    static ENTERED: OnceLock<mpsc::Sender<mpsc::Sender<()>>> = OnceLock::new();
    static TABLE: OnceLock<mycelium_api::LogicVTable> = OnceLock::new();
    let (tx, rx) = mpsc::channel();
    ENTERED.set(tx).unwrap();
    let table = TABLE.get_or_init(|| mycelium_api::LogicVTable {
        probes: &[ProbeDescriptor {
            slug: "gate",
            description: "Wait for the control loop",
            step_bot: |_, tick| {
                let (release, wait) = mpsc::channel();
                ENTERED.get().unwrap().send(release).unwrap();
                wait.recv_timeout(Duration::from_secs(4)).unwrap();
                Some(ProbeOutcome {
                    passed: true,
                    ticks_run: tick,
                    metrics: Value::Null,
                    message: String::new(),
                })
            },
        }],
        ..*super::logic_vtable()
    });
    (
        EngineRuntime::new(table, SimRole::Standalone, dir.into()).unwrap(),
        rx,
    )
}

#[test]
fn blocked_fork_allows_live_ticks_heartbeats_and_another_fork() {
    let dir = tempfile::tempdir().unwrap();
    let (mut rt, entered) = gated_runtime(dir.path());
    let (client, host, rx) = channel();
    for _ in 0..5 {
        rt.step_once();
    }
    host.send(request(
        1,
        "fork_world",
        json!({"name":"first","from":"tick:3"}),
    ))
    .unwrap();
    host.send(request(
        2,
        "run_probe",
        json!({"target":"first","probe":"gate"}),
    ))
    .unwrap();
    host.send(request(3, "step_sim", json!({"target":"first","ticks":4})))
        .unwrap();
    rt.poll_control(&client);
    let release = entered.recv_timeout(Duration::from_secs(2)).unwrap();
    let (id, created) = reply(&rx, &client, &mut rt);
    assert_eq!(id, 1);
    assert_eq!(body(created)["tick"], 3);
    rt.step_once();
    host.send(HostMessage::HeartbeatPing { seq: 21 }).unwrap();
    rt.poll_control(&client);
    assert!(matches!(
        rx.try_recv(),
        Ok(GameMessage::HeartbeatPong { seq: 21, tick: 6 })
    ));

    if std::thread::available_parallelism().is_ok_and(|n| n.get() >= 4) {
        host.send(request(4, "fork_world", json!({"name":"second"})))
            .unwrap();
        host.send(request(
            5,
            "step_sim",
            json!({"target":"second","ticks":10}),
        ))
        .unwrap();
        host.send(request(6, "dispose_fork", json!({"target":"second"})))
            .unwrap();
        assert_eq!(reply(&rx, &client, &mut rt).0, 4);
        let (id, stepped) = reply(&rx, &client, &mut rt);
        assert_eq!(id, 5);
        assert_eq!(body(stepped)["tick"], 16);
        assert_eq!(reply(&rx, &client, &mut rt).0, 6);
    }
    release.send(()).unwrap();
    assert_eq!(reply(&rx, &client, &mut rt).0, 2);
    let (id, stepped) = reply(&rx, &client, &mut rt);
    assert_eq!(id, 3);
    assert_eq!(body(stepped)["tick"], 8);
    assert_eq!(rt.world.tick(), 6);

    host.send(request(
        7,
        "run_probe",
        json!({"target":"first","probe":"gate"}),
    ))
    .unwrap();
    rt.poll_control(&client);
    let release = entered.recv_timeout(Duration::from_secs(2)).unwrap();
    rt.invalidate_forks();
    host.send(request(8, "step_sim", json!({"target":"first"})))
        .unwrap();
    assert!(matches!(
        reply(&rx, &client, &mut rt),
        (8, ToolOutcome::Error { .. })
    ));
    release.send(()).unwrap();
    assert!(matches!(
        reply(&rx, &client, &mut rt),
        (7, ToolOutcome::Error { .. })
    ));
}

#[cfg(feature = "client")]
#[test]
fn offscreen_clip_encodes_while_live_simulation_advances() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = EngineRuntime::new(
        super::logic_vtable(),
        SimRole::Standalone,
        dir.path().into(),
    )
    .unwrap();
    let (client, host, rx) = channel();
    host.send(request(
        1,
        "capture_clip",
        json!({"duration_ticks":12, "width":96,"height":64}),
    ))
    .unwrap();
    let start = Instant::now();
    rt.poll_control(&client);
    let dispatch = start.elapsed();
    let mut steps = 0u64;
    let report = loop {
        if let Ok(GameMessage::Response { id: 1, outcome }) = rx.try_recv() {
            break body(outcome);
        }
        assert!(start.elapsed() < Duration::from_secs(9));
        rt.step_once();
        steps += 1;
        std::thread::sleep(Duration::from_millis(16));
        rt.poll_control(&client);
    };
    eprintln!(
        "dispatch {dispatch:?}, clip finished in {:?}, {steps} live ticks, MP4 {}",
        start.elapsed(),
        report["mp4_path"].is_string()
    );
    assert!(steps > 0);
    assert_eq!(rt.world.tick(), steps);
    assert!(std::path::Path::new(report["contact_sheet_png_path"].as_str().unwrap()).is_file());
    assert!(std::path::Path::new(report["wav_path"].as_str().unwrap()).is_file());
}
