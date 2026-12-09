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
fn a_running_sandbox_that_can_write_the_checkout_stops_its_sync() {
    let (mut app, lib, _, upstream) = listed("app-folder-sync-writer");
    let first = git(&lib, &["rev-parse", "HEAD"]);
    let mut sb = crate::model::sample("claude-anthropic-ws", Some("claude-anthropic"), &[]);
    sb.workspace = lib.with_file_name("ws");
    sb.rw_mounts = vec![lib.clone()];
    sb.running = true;
    app.sandboxes = vec![sb];
    app.open_folders(Some(&lib));
    app.on_key(KeyEvent::from(KeyCode::Char('s')));
    settle(&mut app, &lib);
    let (text, error) = status(&app);
    assert!(error, "{text}");
    assert!(text.contains("claude-anthropic-ws can write"), "{text}");
    assert_eq!(git(&lib, &["rev-parse", "HEAD"]), first);

    app.sandboxes[0].ro_mounts = vec![lib.join(".git")];
    app.on_key(KeyEvent::from(KeyCode::Char('s')));
    settle(&mut app, &lib);
    assert!(!status(&app).1, "{:?}", status(&app));
    assert_eq!(git(&lib, &["rev-parse", "HEAD"]), upstream, "a .git guard");

    app.sandboxes[0].ro_mounts.clear();
    app.sandboxes[0].running = false;
    app.on_key(KeyEvent::from(KeyCode::Char('s')));
    settle(&mut app, &lib);
    assert!(!status(&app).1, "a stopped sandbox: {:?}", status(&app));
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

fn set_every(app: &App, path: &Path, minutes: Option<u16>) {
    let file = folders::config_path(&app.mounts_state);
    folders::update(&file, |config| {
        for entry in &mut config.folders {
            if entry.path == path {
                entry.source = entry.source.clone().with_sync_minutes(minutes);
            }
        }
        Ok(())
    })
    .unwrap();
}

fn settle(app: &mut App, path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while app.folder_syncing(path) {
        assert!(Instant::now() < deadline, "the sync ends");
        std::thread::sleep(Duration::from_millis(20));
        app.tick();
    }
}

#[test]
fn a_git_folder_syncs_when_its_interval_is_due() {
    use std::time::SystemTime;
    let (mut app, lib, local, upstream) = listed("app-folder-sync-timer");
    let first = git(&lib, &["rev-parse", "HEAD"]);
    set_every(&app, &lib, Some(10));
    std::fs::write(lib.join(".git/FETCH_HEAD"), "").unwrap();
    let now = SystemTime::now();
    let min = |n: u64| now + Duration::from_secs(n * 60);

    app.timed_folder_syncs(now);
    app.timed_folder_syncs(min(5));
    assert!(app.folder_syncs.is_empty(), "fetched 5 minutes ago");
    app.timed_folder_syncs(min(11));
    assert!(app.folder_syncing(&lib));
    assert!(!app.folder_syncing(&local), "a local folder never syncs");
    assert!(app.status.is_none(), "a timed start says nothing");
    settle(&mut app, &lib);
    let (text, error) = status(&app);
    assert!(!error, "{text}");
    assert_eq!(
        text,
        format!(
            "{} updated to {}",
            model::tilde(&lib),
            crate::git_folders::short(&upstream)
        )
    );
    assert_ne!(first, upstream);
    assert_eq!(git(&lib, &["rev-parse", "HEAD"]), upstream);

    app.status = None;
    app.timed_folder_syncs(min(15));
    assert!(app.folder_syncs.is_empty(), "tried 4 minutes ago");
    app.timed_folder_syncs(min(30));
    assert!(app.folder_syncing(&lib));
    settle(&mut app, &lib);
    assert!(
        app.status.is_none(),
        "an up-to-date timed sync says nothing"
    );

    app.timed_folder_syncs(min(60));
    assert!(app.folder_syncing(&lib));
    app.open_folders(Some(&lib));
    app.on_key(KeyEvent::from(KeyCode::Char('s')));
    assert_eq!(
        app.folder_syncs.len(),
        1,
        "a manual sync waits for the timed one"
    );
    let (text, error) = status(&app);
    assert!(error && text.contains("syncing already"), "{text}");
    settle(&mut app, &lib);
}

#[test]
fn a_failing_timed_sync_names_the_folder_and_waits_for_its_interval() {
    use std::time::SystemTime;
    let (mut app, lib, _, _) = listed("app-folder-sync-timer-fail");
    let gone = format!("file://{}", lib.with_file_name("no-repo").display());
    let file = folders::config_path(&app.mounts_state);
    folders::update(&file, |config| {
        config.folders[0].source = folders::Source::git(gone, None).with_sync_minutes(Some(1));
        Ok(())
    })
    .unwrap();
    let now = SystemTime::now();
    app.timed_folder_syncs(now);
    settle(&mut app, &lib);
    let (text, error) = status(&app);
    assert!(error, "{text}");
    assert!(text.starts_with(&model::tilde(&lib)), "{text}");
    assert!(text.ends_with("the checkout is left as it is"), "{text}");
    app.timed_folder_syncs(now + Duration::from_secs(40));
    assert!(
        app.folder_syncs.is_empty(),
        "retried only after its interval"
    );
    app.timed_folder_syncs(now + Duration::from_secs(75));
    assert!(app.folder_syncing(&lib));
    settle(&mut app, &lib);
}

#[test]
fn the_interval_field_is_offered_for_a_git_folder_and_checked() {
    let (mut app, lib, local, _) = listed("app-folder-sync-field");
    let key = |app: &mut App, code: KeyCode| app.on_key(KeyEvent::from(code));
    let file = folders::config_path(&app.mounts_state);
    app.open_folders(Some(&local));
    key(&mut app, KeyCode::Enter);
    let Screen::Folders(form) = &app.screen else {
        panic!("the folders screen")
    };
    assert!(!form.rows().contains(&FoldersRow::SyncEvery), "a local row");

    for (typed, saved) in [("0", None), ("1441", None), ("15", Some(15)), ("", None)] {
        app.open_folders(Some(&lib));
        key(&mut app, KeyCode::Enter);
        let Screen::Folders(form) = &mut app.screen else {
            panic!("the folders screen")
        };
        let rows = form.rows();
        let at = rows.iter().position(|r| *r == FoldersRow::SyncEvery);
        form.focus = at.expect("a git row offers the interval");
        form.sync_every = TextInput::new(typed);
        let before = std::fs::read(&file).unwrap();
        app.submit_folder();
        let (text, error) = status(&app);
        let got = folders::load(&file).unwrap().folders[0]
            .source
            .sync_minutes();
        match typed {
            "0" | "1441" => {
                assert!(error && text.contains("sync interval"), "{typed}: {text}");
                assert_eq!(std::fs::read(&file).unwrap(), before, "nothing saved");
            }
            _ => {
                assert!(!error, "{typed}: {text}");
                assert_eq!(got, saved, "{typed}");
            }
        }
    }
}
