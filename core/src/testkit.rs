//! Fixtures shared by the tests of this crate and of the frontends, which build it with the
//! `test-support` feature. Never compiled into a normal build.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// The name of a test process's scratch root, before `<pid>-<nanos>`.
const SCRATCH_PREFIX: &str = "aisbx-tests-run-";

/// The file in a scratch root that its process holds locked until it ends.
const SCRATCH_LOCK: &str = "owner.lock";

/// How old a scratch root must be before another process may remove it.
const SCRATCH_GRACE: Duration = Duration::from_secs(10);

/// A fresh, empty folder for one test: `$TMPDIR/aisbx-tests-run-<pid>-<nanos>/<name>`. The first
/// call in a test process removes the scratch roots of the test processes that have ended.
pub fn scratch(name: &str) -> PathBuf {
    let dir = scratch_root().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch folder");
    dir
}

/// A git repo in a scratch folder, with one commit of `docs/readme.md`: its folder.
pub fn git_repo(name: &str) -> PathBuf {
    let dir = scratch(name);
    for args in [
        &["init", "-q"][..],
        &["add", "-A"][..],
        &["commit", "-q", "-m", "one"][..],
    ] {
        if args[0] == "add" {
            std::fs::create_dir_all(dir.join("docs")).expect("a docs folder");
            std::fs::write(dir.join("docs/readme.md"), "docs\n").expect("a file");
        }
        let out = crate::proc::command("git")
            .arg("-C")
            .arg(&dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(std::process::Stdio::null())
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    dir
}

/// This test process's scratch root, made on first use. The process holds its lock file locked
/// until it ends, also when it crashes.
pub fn scratch_root() -> &'static Path {
    static ROOT: std::sync::OnceLock<(PathBuf, std::fs::File)> = std::sync::OnceLock::new();
    &ROOT
        .get_or_init(|| {
            let tmp = std::env::temp_dir();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let name = format!("{SCRATCH_PREFIX}{}-{nanos}", std::process::id());
            sweep_scratch_roots(&tmp, &name, SCRATCH_GRACE);
            let root = tmp.join(name);
            std::fs::create_dir_all(&root).expect("a scratch root");
            let lock = std::fs::File::create(root.join(SCRATCH_LOCK)).expect("a scratch lock file");
            lock.lock()
                .expect("the lock of this test process's scratch root");
            (root, lock)
        })
        .0
}

/// Removes the scratch roots in `tmp` of the test processes that have ended: those older than
/// `grace` whose lock file nobody holds. `own` is the caller's root, which stays.
pub fn sweep_scratch_roots(tmp: &Path, own: &str, grace: Duration) {
    let Ok(entries) = std::fs::read_dir(tmp) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = (name.to_str()).and_then(|n| n.strip_prefix(SCRATCH_PREFIX)) else {
            continue;
        };
        let parts: Vec<&str> = id.split('-').collect();
        let numbered = parts.len() == 2
            && (parts.iter()).all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if !numbered || name.to_str() == Some(own) {
            continue;
        }
        let settled = (entry.metadata().and_then(|m| m.modified()).ok())
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age >= grace);
        if settled && !scratch_held(&entry.path().join(SCRATCH_LOCK)) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Whether a running process may hold `lock`: it is locked, or cannot be opened for another
/// reason than not being there.
fn scratch_held(lock: &Path) -> bool {
    match std::fs::File::open(lock) {
        Ok(file) => file.try_lock().is_err(),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// The auth editor as it looks for a sandbox currently on the shared `/login`.
pub fn auth_form(account: crate::app::AccountChoice) -> crate::app::AuthForm {
    crate::app::AuthForm {
        sandbox: "claude-anthropic-proj".into(),
        current: crate::model::Auth::Login,
        account,
        tokens: vec!["private".into(), "work".into()],
        token_name: crate::app::TextInput::new("personal"),
        token: crate::app::TextInput::new("sk-ant-oat01-0123456789"),
        focus: 0,
        ram_volumes: false,
    }
}

/// A host with one of everything stored: the `/login` credential, two named setup tokens,
/// a service secret no kit declares, the
/// key of the LiteLLM connection `acme` and one no connection names, and a custom secret that is
/// none of aisbx's business.
pub fn sample_secrets() -> crate::sbx::Secrets {
    use crate::sbx::{self, CustomSecret, Service};
    let token = |scope: &str, env: &str, placeholder: String| CustomSecret {
        scope: scope.into(),
        targets: vec![sbx::TOKEN_HOST.into()],
        env: env.into(),
        placeholder,
        masked: "sk-ant********".into(),
        headers: Vec::new(),
        header_binding: String::new(),
    };
    crate::sbx::Secrets {
        services: vec![
            Service::sample("litellm"),
            Service {
                masked: "(oauth configured)".into(),
                ..Service::sample(sbx::OAUTH_SERVICE)
            },
            // MCP gateway credentials: a header placeholder's and a client secret.
            Service::sample("mcp:acme:api-key"),
            Service::sample("mcp:slack:client_secret"),
        ],
        custom: vec![
            token(
                sbx::GLOBAL_SCOPE,
                "",
                sbx::named_token_placeholder("private"),
            ),
            token(sbx::GLOBAL_SCOPE, "", sbx::named_token_placeholder("work")),
            litellm_key("acme", "litellm.example.com"),
            litellm_key("gone", "litellm.example.com"),
            CustomSecret {
                scope: sbx::GLOBAL_SCOPE.into(),
                targets: vec!["api.example.com".into()],
                env: "SOME_API_KEY".into(),
                placeholder: "someone-elses-secret".into(),
                masked: "sk***".into(),
                headers: Vec::new(),
                header_binding: String::new(),
            },
        ],
    }
}

/// A request held for approval, as `sbx policy approval ls --json` reports one.
pub fn held(sandbox: &str, title: &str) -> crate::sbx::Approval {
    crate::sbx::Approval {
        id: format!("network:{sandbox}-{title}"),
        sandbox: sandbox.into(),
        title: title.into(),
        detail: "Protocol: TCP\nResource type: domain\nno matching allow rule (default deny)"
            .into(),
        options: vec![
            crate::sbx::ApprovalOption {
                id: "allow".into(),
                label: "Allow".into(),
            },
            crate::sbx::ApprovalOption {
                id: "dismiss".into(),
                label: "Dismiss".into(),
            },
        ],
    }
}

/// The URL of the LiteLLM connection every test app has ([`acme`]).
pub const ACME_URL: &str = "https://litellm.example.com";

/// A LiteLLM connection for tests: `name` on `url`.
pub fn connection(name: &str, url: &str) -> crate::litellm::Connection {
    crate::litellm::Connection {
        name: name.into(),
        url: url.into(),
        engine: None,
    }
}

/// A boolean sbx setting as `sbx settings get --json` reports it, with sbx's default: `true` for
/// `sandbox.fuse`, else `false`.
/// A string setting as `sbx settings get --json` reports it, `none` its default.
pub fn text_setting(key: &str, value: &str) -> crate::sbx::Setting {
    crate::sbx::Setting {
        key: key.into(),
        value: serde_json::Value::String(value.into()),
        default: serde_json::Value::String("none".into()),
        source: match value == "none" {
            true => "default".into(),
            false => "override".into(),
        },
        requires_restart: false,
        env_var: String::new(),
        description: String::new(),
    }
}

pub fn bool_setting(key: &str, value: bool) -> crate::sbx::Setting {
    let default = key == crate::sbx::SANDBOX_FUSE;
    crate::sbx::Setting {
        key: key.into(),
        value: serde_json::Value::Bool(value),
        default: serde_json::Value::Bool(default),
        source: match value == default {
            true => "default".into(),
            false => "override".into(),
        },
        requires_restart: key == crate::sbx::TELEMETRY_DISABLED,
        env_var: String::new(),
        description: String::new(),
    }
}

/// `skills.defaultMode` as `sbx settings get --json` reports it: a string, sbx's default
/// `readonly`.
pub fn skills_default(mode: &str) -> crate::sbx::Setting {
    crate::sbx::Setting {
        key: crate::sbx::SKILLS_DEFAULT_MODE.into(),
        value: serde_json::Value::String(mode.into()),
        default: serde_json::Value::String("readonly".into()),
        source: match mode == "readonly" {
            true => "default".into(),
            false => "override".into(),
        },
        ..Default::default()
    }
}

/// The connection every test app is given ([`litellm_root`]): `acme` on [`ACME_URL`].
pub fn acme() -> crate::litellm::Connection {
    connection("acme", ACME_URL)
}

/// The global custom secret holding a connection's key for `host`, as `sbx secret ls` lists it.
pub fn litellm_key(name: &str, host: &str) -> crate::sbx::CustomSecret {
    crate::sbx::CustomSecret {
        scope: crate::sbx::GLOBAL_SCOPE.into(),
        targets: vec![host.into()],
        env: String::new(),
        placeholder: crate::litellm::placeholder(name),
        masked: "sk-l********".into(),
        headers: Vec::new(),
        header_binding: String::new(),
    }
}

/// A fresh folder of LiteLLM connections for one test, holding exactly `conns` — the stand-in
/// for `state_dir()/litellm`, which no test may read.
pub fn litellm_root_with(conns: &[crate::litellm::Connection]) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = scratch(&format!("litellm-{}", NEXT.fetch_add(1, Ordering::SeqCst)));
    for c in conns {
        crate::litellm::save_in(&root, c).expect("a valid test connection");
        harvest_in(&root, &c.name, &harvested(&c.name));
    }
    root
}

/// The model ids a sandbox on a test connection last read from its gateway: `claude-sonnet-5`
/// and `gpt-6` for [`acme`], `<name>-large` and `<name>-small` for any other.
pub fn harvested(name: &str) -> Vec<String> {
    match name {
        "acme" => vec!["claude-sonnet-5".into(), "gpt-6".into()],
        _ => vec![format!("{name}-large"), format!("{name}-small")],
    }
}

/// Keep `ids` as connection `name`'s harvested list under `root`, as the dashboard does after a
/// sandbox on it read the gateway.
pub fn harvest_in(root: &std::path::Path, name: &str, ids: &[String]) {
    let now = crate::state::now_epoch() as i64;
    let harvest = crate::models::Harvest {
        fetched_at: now,
        base_url: ACME_URL.into(),
        models: ids
            .iter()
            .map(|id| crate::models::Model {
                id: id.clone(),
                name: id.clone(),
                ..Default::default()
            })
            .collect(),
    };
    crate::models::store_harvest(
        &root.join(name).join("models.json"),
        "fixture",
        &harvest,
        now,
    )
    .expect("a harvested list for a test connection");
}

/// The folder of connections [`crate::app::App::for_test`] starts on: [`acme`] alone, written
/// once per test process.
pub fn litellm_root() -> std::path::PathBuf {
    static ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| litellm_root_with(&[acme()])).clone()
}

/// The home folder [`crate::app::App::for_test`] looks for host caches in: one folder, with a file
/// in it, for every folder a host-folder kit looks for, written once per test process.
pub fn host_home() -> std::path::PathBuf {
    static HOME: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let home = scratch("host-home");
        let catalog = crate::kits::Catalog::load().expect("kits/ must be discoverable");
        for addon in &catalog.addons {
            let Some(found) = crate::model::host_cache_detection_in(&addon.kit.name, None) else {
                continue;
            };
            for dir in &found.looked_for {
                let dir = home.join(dir.trim_start_matches("~/"));
                if crate::model::HOST_FILE_KITS.contains(&addon.kit.name.as_str()) {
                    std::fs::create_dir_all(dir.parent().expect("a folder"))
                        .expect("a host folder");
                    std::fs::write(&dir, "").expect("a host file");
                    continue;
                }
                std::fs::create_dir_all(&dir).expect("a host cache folder");
                std::fs::write(dir.join("entry"), "").expect("a host cache entry");
            }
        }
        home
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scratch_folder_is_empty_and_inside_this_processs_root() {
        let dir = scratch("testkit-fresh");
        assert!(dir.starts_with(scratch_root()), "{}", dir.display());
        std::fs::write(dir.join("left"), "x").unwrap();
        assert_eq!(scratch("testkit-fresh"), dir);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let name = scratch_root().file_name().unwrap().to_str().unwrap();
        let own = format!("{SCRATCH_PREFIX}{}-", std::process::id());
        assert!(name.starts_with(&own), "{name}");
        assert!(scratch_held(&scratch_root().join(SCRATCH_LOCK)));
    }

    #[test]
    fn the_sweep_removes_only_the_settled_roots_that_no_process_holds() {
        let tmp = scratch("testkit-sweep");
        let root = |id: &str| {
            let dir = tmp.join(format!("{SCRATCH_PREFIX}{id}"));
            std::fs::create_dir_all(dir.join("leftover")).unwrap();
            dir
        };
        let ended = root("11-1");
        std::fs::write(ended.join(SCRATCH_LOCK), "").unwrap();
        let unlocked = root("12-2");
        let live = root("13-3");
        let lock = std::fs::File::create(live.join(SCRATCH_LOCK)).unwrap();
        lock.lock().unwrap();
        let own = root("14-4");
        let own_name = format!("{SCRATCH_PREFIX}14-4");
        let others = [
            "aisbx-tests-tokens",
            "aisbx-tests-run-x",
            "aisbx-tests-run-15",
            "aisbx-tests-run-16-6-6",
            "aisbx-tests-litellm-17-7",
        ];
        for name in others {
            std::fs::create_dir_all(tmp.join(name)).unwrap();
        }

        sweep_scratch_roots(&tmp, &own_name, Duration::from_secs(3600));
        assert!(ended.exists() && unlocked.exists(), "too young to judge");

        sweep_scratch_roots(&tmp, &own_name, Duration::ZERO);
        assert!(!ended.exists(), "its process ended");
        assert!(!unlocked.exists(), "it has no lock file");
        assert!(live.join("leftover").exists(), "its process still runs");
        assert!(own.join("leftover").exists(), "the caller's own");
        for name in others {
            assert!(tmp.join(name).exists(), "{name} is no scratch root");
        }
        drop(lock);
    }
}
