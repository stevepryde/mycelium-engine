use super::{DevHost, McpHandler};
use crate::{bundle::pack_bundle, compiler::SyncOutcome};
use mycelium_protocol::{
    AnnotationKind, AnnotationStatus, DirectorAnnotation, EngineConfig, annotation_path,
    annotations,
};
use serde_json::{Value, json};
use std::path::Path;

fn offline(root: &Path) -> McpHandler {
    McpHandler {
        host: DevHost::new(
            root.into(),
            EngineConfig::default(),
            String::new(),
            String::new(),
        ),
    }
}

async fn call(handler: &McpHandler, name: &str, args: Value) -> Result<Value, String> {
    let result = handler
        .call(name, args.as_object().unwrap().clone())
        .await
        .unwrap();
    let text = &result.content.first().unwrap().as_text().unwrap().text;
    if result.is_error == Some(true) {
        return Err(text.clone());
    }
    Ok(serde_json::from_str(text).unwrap())
}

#[tokio::test]
async fn offline_rules_are_spatial_and_survive_restart_without_reloading_or_shipping() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let host = offline(root);
    let saved = call(
        &host,
        "add_annotation",
        json!({
            "kind":"rule", "text":"Keep this doorway clear", "pos":[-32.1,0,1]
        }),
    )
    .await
    .unwrap();
    assert!(matches!(
        host.host.compiler().sync_changes(),
        SyncOutcome::NoChanges
    ));
    call(
        &host,
        "add_annotation",
        json!({"kind":"rule","text":"Use warm lights","pos":[32,0,1]}),
    )
    .await
    .unwrap();
    drop(host);

    let restarted = offline(root);
    let nearby = call(
        &restarted,
        "list_annotations",
        json!({
            "kind":"rule","near":{"pos":[-31.99,0,1],"radius":0.2}
        }),
    )
    .await
    .unwrap();
    let matches = nearby["annotations"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["text"], "Keep this doorway clear");
    assert_eq!(matches[0]["pins"][0]["chunk"]["x"], -2);
    let all = annotations::load(root).unwrap();
    assert_ne!(all[0].pins[0].name, all[1].pins[0].name);

    let revision = saved["revision"].as_u64().unwrap();
    let edited = call(
        &restarted,
        "update_annotation",
        json!({"id":saved["id"],"text":"Maintain a clear route","revision":revision}),
    )
    .await
    .unwrap();
    assert!(
        call(
            &restarted,
            "delete_annotation",
            json!({"id":saved["id"],"revision":revision})
        )
        .await
        .is_err()
    );
    call(
        &restarted,
        "delete_annotation",
        json!({"id":saved["id"],"revision":edited["revision"]}),
    )
    .await
    .unwrap();
    let remaining = annotations::load(root).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].text, "Use warm lights");

    std::fs::create_dir_all(root.join("world")).unwrap();
    std::fs::write(root.join("world/map.ron"), b"()").unwrap();
    let bundle = pack_bundle(root, &root.join("game.bundle"), false).unwrap();
    assert_eq!(bundle.entries.len(), 1);
    assert_eq!(bundle.entries[0].path, "world/map.ron");
}

#[tokio::test]
async fn progress_is_visible_to_the_game_and_stale_edits_cannot_erase_replies() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let host = offline(root);
    let old = annotations::insert(
        root,
        DirectorAnnotation {
            text: "Why did the door close?".into(),
            author: "human".into(),
            kind: AnnotationKind::Instruction,
            status: AnnotationStatus::Queued,
            ..Default::default()
        },
    )
    .unwrap();
    call(
        &host,
        "update_annotation",
        json!({"id":old.id,"status":"needs_input","reply":"Which side?"}),
    )
    .await
    .unwrap();
    let mut stale = old.clone();
    stale.status = AnnotationStatus::Resolved;
    assert!(annotations::replace(root, &old, stale).is_err());
    assert!(annotations::remove(root, &old).is_err());
    let actual = annotations::load(root).unwrap().pop().unwrap();
    assert_eq!(actual.status, AnnotationStatus::NeedsInput);
    assert_eq!(actual.replies[0].text, "Which side?");
    assert!(
        call(
            &host,
            "delete_annotation",
            json!({"id":old.id,"revision":actual.revision})
        )
        .await
        .is_err()
    );
    assert!(
        call(
            &host,
            "add_annotation",
            json!({"kind":"instruction","text":"Send this"})
        )
        .await
        .is_err()
    );
}

#[test]
fn racing_editors_preserve_unrelated_notes_and_leave_a_damaged_file_intact() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        for name in ["Door", "Wall", "Roof", "Floor"] {
            let start = &barrier;
            scope.spawn(move || {
                start.wait();
                annotations::insert(
                    root,
                    DirectorAnnotation {
                        text: name.into(),
                        ..Default::default()
                    },
                )
                .unwrap();
            });
        }
    });
    let mut names: Vec<_> = annotations::load(root)
        .unwrap()
        .into_iter()
        .map(|n| n.text)
        .collect();
    names.sort();
    assert_eq!(names, ["Door", "Floor", "Roof", "Wall"]);
    let path = annotation_path(root);
    let broken = b"[<<<<<<< unresolved merge";
    std::fs::write(&path, broken).unwrap();
    assert!(
        annotations::insert(
            root,
            DirectorAnnotation {
                text: "New".into(),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert_eq!(std::fs::read(path).unwrap(), broken);
}
