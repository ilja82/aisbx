use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::*;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = crate::proc::command("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A host list with a git folder (a clone with a newer commit upstream) and a local one, and an
/// app on that list; the upstream's new commit is the last item.
fn listed(name: &str) -> (App, PathBuf, PathBuf, String) {
    let repo = crate::testkit::git_repo(&format!("{name}-repo"));
    let url = format!("file://{}", repo.display());
    let root = crate::testkit::scratch(name);
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let lib = root.join("lib");
    let env = crate::skill_repos::Env::default();
    crate::git_folders::clone_into(&url, None, &lib, &env).unwrap();
    std::fs::write(repo.join("news.md"), "news\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "news"]);
    let upstream = git(&repo, &["rev-parse", "HEAD"]);
    let local = root.join("kb");
    std::fs::create_dir_all(&local).unwrap();
    for (path, source) in [
        (&lib, folders::Source::git(url.clone(), None)),
        (&local, folders::Source::Local),
    ] {
        let entry = folders::Entry {
            path: path.clone(),
            access: folders::Access::Read,
            purpose: String::new(),
            enabled: true,
            source,
        };
        folders::put(&state, entry).unwrap();
    }
    let mut app = App::for_test(Catalog::load().unwrap(), Vec::new());
    app.mounts_state = state;
    (app, lib, local, upstream)
}

fn status(app: &App) -> (String, bool) {
    let (text, error, _) = app.status.clone().expect("a status line");
    (text, error)
}

#[test]
fn the_sync_key_runs_only_on_a_git_row_and_once_at_a_time() {
    let (mut app, lib, local, upstream) = listed("app-folder-sync-key");
    let first = git(&lib, &["rev-parse", "HEAD"]);
    let s = KeyEvent::from(KeyCode::Char('s'));

    app.open_folders(Some(&local));
    app.on_key(s);
    assert!(!app.folder_syncing(&local));
    assert!(app.folder_syncs.is_empty(), "a local folder never syncs");
    let (text, error) = status(&app);
    assert!(!error && text.contains("local folder"), "{text}");

    app.open_folders(Some(&lib));
    app.on_key(s);
    assert!(app.folder_syncing(&lib));
    assert!(status(&app).0.starts_with("syncing"), "{:?}", status(&app));
    app.on_key(s);
    assert_eq!(app.folder_syncs.len(), 1, "a second start is refused");
    let (text, error) = status(&app);
    assert!(error && text.contains("syncing already"), "{text}");

    let deadline = Instant::now() + Duration::from_secs(60);
    while app.folder_syncing(&lib) {
        assert!(Instant::now() < deadline, "the sync ends");
        std::thread::sleep(Duration::from_millis(20));
        app.tick();
    }
    let (text, error) = status(&app);
    assert!(!error, "{text}");
    assert!(
        text.ends_with(&format!(
            "updated to {}",
            crate::git_folders::short(&upstream)
        )),
        "{text}"
    );
    assert_ne!(first, upstream);
    assert_eq!(git(&lib, &["rev-parse", "HEAD"]), upstream);
    assert!(
        matches!(app.screen, Screen::Folders(_)),
        "the screen stays open"
    );

    app.on_key(s);
    while app.folder_syncing(&lib) {
        assert!(Instant::now() < deadline, "the sync ends");
        std::thread::sleep(Duration::from_millis(20));
        app.tick();
    }
    let (text, error) = status(&app);
    assert!(!error && text.contains("already up to date"), "{text}");
}

#[test]
fn opening_the_folders_screen_syncs_nothing() {
    let (mut app, lib, _, upstream) = listed("app-folder-sync-idle");
    let first = git(&lib, &["rev-parse", "HEAD"]);
    app.perform(Action::Folders);
    assert!(matches!(app.screen, Screen::Folders(_)));
    for _ in 0..5 {
        app.tick();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.folder_syncs.is_empty());
    assert_eq!(git(&lib, &["rev-parse", "HEAD"]), first);
    assert_ne!(first, upstream);
    assert!(!lib.join("news.md").exists());
}
