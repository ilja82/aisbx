use std::path::{Path, PathBuf};

use super::*;
use crate::companion_approvals::{self as approvals, Decision};

pub(super) fn decide_all(state: &Path, ws: &Path, decision: Decision) {
    let listed = folders::companion_folders(ws).unwrap().unwrap_or_default();
    approvals::update(&approvals::path(state), |a| {
        for f in &listed {
            a.set(f, decision);
        }
    })
    .unwrap();
}

fn project(name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = crate::testkit::scratch(name);
    for d in ["proj-dev", "proj", "kb", "state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let root = crate::sbx::plain_path(std::fs::canonicalize(&root).unwrap());
    let ws = root.join("proj-dev");
    std::fs::write(
        ws.join(folders::COMPANION_FILE),
        r#"{"public": "../proj", "related": [{"path": "../kb"}]}"#,
    )
    .unwrap();
    (root.clone(), ws, root.join("state"))
}

fn app_on(ws: &Path, state: &Path, sandboxes: Vec<model::Sandbox>) -> App {
    let mut app = App::for_test(Catalog::load().unwrap(), sandboxes);
    app.cwd = ws.to_path_buf();
    app.mounts_state = state.to_path_buf();
    app
}

fn create_steps(app: &mut App) -> Vec<Vec<String>> {
    app.open_create();
    tests::press_create_only(app);
    let steps = match &app.modal {
        Some(Modal::Running(_, pending)) => pending.steps.iter().map(|s| s.argv.clone()).collect(),
        _ => Vec::new(),
    };
    app.modal = None;
    steps
}

#[test]
fn the_wizard_refuses_create_until_each_companion_folder_is_decided() {
    let (root, ws, state) = project("companion-wizard");
    let mut app = app_on(&ws, &state, Vec::new());
    assert!(create_steps(&mut app).is_empty());
    let (status, _, _) = app.status.clone().expect("a reason");
    assert!(status.contains("not approved or declined"), "{status}");
    assert!(
        status.contains(&root.join("kb").display().to_string()),
        "{status}"
    );

    let listed = folders::companion_folders(&ws).unwrap().unwrap();
    approvals::update(&approvals::path(&state), |a| {
        a.set(&listed[0], Decision::Approved);
        a.set(&listed[1], Decision::Declined);
    })
    .unwrap();
    let steps = create_steps(&mut app);
    let create = steps
        .iter()
        .find(|s| s[..2] == ["sbx", "create"])
        .expect("a create");
    assert!(
        create.contains(&root.join("proj").display().to_string()),
        "{create:?}"
    );
    assert!(!create
        .iter()
        .any(|a| a.contains(&*root.join("kb").to_string_lossy())));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_rebuild_with_an_undecided_companion_folder_is_refused() {
    let (root, ws, state) = project("companion-rebuild");
    let mut sb = model::sample("claude-litellm-proj-dev", Some("claude-litellm"), &[]);
    sb.workspace = ws.clone();
    let name = sb.name.clone();
    let app = app_on(&ws, &state, vec![sb]);
    assert!(app.recreate_job(&name, &[], None).is_none());
    let (_, why) = app.notice_rx.try_recv().expect("a reason");
    assert!(
        why.contains("not rebuilt") && why.contains("not approved"),
        "{why}"
    );

    decide_all(&state, &ws, Decision::Declined);
    assert!(app.recreate_job(&name, &[], None).is_some());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_folder_an_old_sandbox_mounts_already_counts_as_approved_once() {
    let (root, ws, state) = project("companion-migrate");
    assert!(!approvals::path(&state).exists(), "an old state folder");
    let mut sb = model::sample("claude-litellm-proj-dev", Some("claude-litellm"), &[]);
    sb.workspace = ws.clone();
    sb.rw_mounts = vec![root.join("proj"), root.join("kb")];
    let name = sb.name.clone();
    let app = app_on(&ws, &state, vec![sb]);
    let job = app
        .recreate_job(&name, &[], None)
        .expect("migrated, not refused");
    let create = job.steps.last().unwrap().argv.join(" ");
    assert!(
        create.contains(&root.join("kb").display().to_string()),
        "{create}"
    );
    let (is_error, warned) = app.notice_rx.try_recv().expect("one warning");
    assert!(
        !is_error && warned.contains("companion-preapproval"),
        "{warned}"
    );
    let kept = approvals::load(&approvals::path(&state)).unwrap();
    let listed = folders::companion_folders(&ws).unwrap().unwrap();
    assert!(listed
        .iter()
        .all(|f| kept.get(f) == Some(Decision::Approved)));
    assert!(app.recreate_job(&name, &[], None).is_some());
    assert!(app.notice_rx.try_recv().is_err(), "warned once");
    std::fs::remove_dir_all(&root).unwrap();
}
