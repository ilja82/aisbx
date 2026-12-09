//! Host folders whose content is a git repo: the first clone into the folder the user names, the
//! folder a sandbox mounts (the checkout, or one folder in it), and the sync: fetch, then a
//! fast-forward of the checkout's branch, started by the user or when its interval is due.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::folders::{Entry, Source};
use crate::skill_repos::{self, Env, Method, Route};

/// When the checkout at `checkout` last fetched: the time git last wrote its `FETCH_HEAD`;
/// `None` where it never fetched or is no checkout.
pub fn last_fetch(checkout: &Path) -> Option<SystemTime> {
    let dot_git = checkout.join(".git");
    let file = match fs::symlink_metadata(&dot_git).ok()?.is_dir() {
        true => dot_git.join("FETCH_HEAD"),
        false => {
            let path = git_read(checkout, &["rev-parse", "--git-path", "FETCH_HEAD"]).ok()?;
            checkout.join(path)
        }
    };
    fs::metadata(file).ok()?.modified().ok()
}

/// Whether a folder with the sync interval `every` (minutes) is due at `now`: its last fetch and
/// this run's last timed try, whichever is later, are at least the interval ago. Off is never
/// due; a folder with neither is.
pub fn due(
    every: Option<u16>,
    last_fetch: Option<SystemTime>,
    last_try: Option<SystemTime>,
    now: SystemTime,
) -> bool {
    let Some(minutes) = every.filter(|m| *m > 0) else {
        return false;
    };
    match last_fetch.max(last_try) {
        None => true,
        Some(last) => now
            .duration_since(last)
            .is_ok_and(|ago| ago >= Duration::from_secs(u64::from(minutes) * 60)),
    }
}

/// The folder a sandbox mounts for `entry`: its path, or the sub-path inside a git checkout.
pub fn mount_dir(entry: &Entry) -> PathBuf {
    match &entry.source {
        Source::Git {
            subpath: Some(sub), ..
        } => entry.path.join(sub),
        _ => entry.path.clone(),
    }
}

/// Whether the sub-path of a git entry resolves to a place outside its checkout; `false` where
/// either is missing or there is no sub-path.
pub fn leaves_checkout(entry: &Entry) -> bool {
    let Source::Git {
        subpath: Some(sub), ..
    } = &entry.source
    else {
        return false;
    };
    inside(&entry.path, sub) == Some(false)
}

fn inside(checkout: &Path, sub: &Path) -> Option<bool> {
    let root = fs::canonicalize(checkout).ok()?;
    let dir = fs::canonicalize(checkout.join(sub)).ok()?;
    Some(dir.starts_with(&root))
}

/// The ways a clone tries, in order: each method with its route or why it cannot be used.
pub type Routes = Vec<(Method, Result<Route, String>)>;

/// The routes a clone of `repo` tries, in order, or why the repo is refused. A `file://` URL to an
/// absolute path is a repo on this computer; everything else passes [`skill_repos::parse_source`].
/// No message quotes the repo: it may hold a token.
pub fn routes(repo: &str, env: &Env) -> Result<Routes, String> {
    let lower = repo.to_ascii_lowercase();
    if let Some(path) = lower.strip_prefix("file://") {
        if !path.starts_with('/') {
            return Err("a file:// repo needs an absolute path".into());
        }
        if repo.chars().any(char::is_control) || repo.contains(['?', '#']) {
            return Err(
                "a file:// repo may not carry control characters, a query or a fragment".into(),
            );
        }
        let route = Route {
            method: Method::Git,
            url: repo.to_string(),
        };
        return Ok(vec![(Method::Git, Ok(route))]);
    }
    let src = skill_repos::parse_source(repo)?;
    Ok(skill_repos::attempts(&src, Method::Auto, env)
        .into_iter()
        .map(|m| (m, skill_repos::route(&src, m, env)))
        .collect())
}

/// Clone `repo` into `dest`, which must be missing or an empty folder, through a temporary
/// sibling folder that is renamed into place. With `subpath`, the clone must hold that folder.
/// On failure `dest` is as it was and the temporary folder is gone.
pub fn clone_into(
    repo: &str,
    subpath: Option<&Path>,
    dest: &Path,
    env: &Env,
) -> Result<(), String> {
    let routes = routes(repo, env)?;
    clone_routes(routes, subpath, dest, env)
}

/// [`clone_into`] with the routes given.
pub fn clone_routes(
    routes: Routes,
    subpath: Option<&Path>,
    dest: &Path,
    env: &Env,
) -> Result<(), String> {
    let shown = dest.display();
    let empty_dir = match fs::read_dir(dest) {
        Ok(mut items) => match items.next() {
            None => true,
            Some(_) => return Err(format!("{shown} is not empty; it is left as it is")),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) if dest.exists() => return Err(format!("{shown} is not an empty folder ({e})")),
        Err(e) => return Err(format!("{shown}: {e}")),
    };
    let parent = dest
        .parent()
        .filter(|p| p.is_dir())
        .ok_or_else(|| format!("the folder that is to hold {shown} does not exist"))?;
    let name = dest
        .file_name()
        .ok_or_else(|| format!("{shown} has no folder name"))?;
    let mut tmp_name = name.to_os_string();
    tmp_name.push(format!(".aisbx-tmp-{}", std::process::id()));
    let tmp = parent.join(tmp_name);
    if fs::symlink_metadata(&tmp).is_ok() {
        return Err(format!(
            "{} is in the way; remove it and add the folder again",
            tmp.display()
        ));
    }
    let mut failures = Vec::new();
    for (method, routed) in routes {
        let route = match routed {
            Ok(r) => r,
            Err(e) => {
                failures.push(format!("{}: {e}", method.as_str()));
                continue;
            }
        };
        let call = skill_repos::clone_call(&route, None, &tmp, env);
        match skill_repos::run(&call).and_then(|()| check_subpath(&tmp, subpath)) {
            Ok(()) => return place(&tmp, dest, empty_dir),
            Err(e) => {
                let _ = remove_tree(&tmp);
                failures.push(format!("{}: {e}", method.as_str()));
                if e.starts_with(SUBPATH_MISSING) {
                    break;
                }
            }
        }
    }
    Err(format!("cloning failed: {}", failures.join("; ")))
}

const SUBPATH_MISSING: &str = "the sub-path";

fn check_subpath(checkout: &Path, subpath: Option<&Path>) -> Result<(), String> {
    let Some(sub) = subpath else {
        return Ok(());
    };
    match inside(checkout, sub) {
        Some(true) if checkout.join(sub).is_dir() => Ok(()),
        Some(false) => Err(format!(
            "{SUBPATH_MISSING} {} leads out of the repo",
            sub.display()
        )),
        _ => Err(format!(
            "{SUBPATH_MISSING} {} is no folder in the repo",
            sub.display()
        )),
    }
}

fn place(tmp: &Path, dest: &Path, empty_dir: bool) -> Result<(), String> {
    if empty_dir {
        if let Err(e) = fs::remove_dir(dest) {
            let _ = remove_tree(tmp);
            return Err(format!("{}: {e}", dest.display()));
        }
    }
    fs::rename(tmp, dest).map_err(|e| {
        let _ = remove_tree(tmp);
        if empty_dir {
            let _ = fs::create_dir(dest);
        }
        format!("moving the clone to {}: {e}", dest.display())
    })
}

/// What a sync did to a checkout, by its commit before and after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Synced {
    Updated { from: String, to: String },
    UpToDate(String),
}

/// A commit id as the screen shows it.
pub fn short(commit: &str) -> &str {
    &commit[..commit.len().min(7)]
}

/// Fetch the entry's repo and fast-forward its checkout's branch. Blocking: run it off the UI
/// thread. A local entry, a refused repo or any failed step is an error, and the checkout is
/// then as it was.
pub fn sync(entry: &Entry, env: &Env) -> Result<Synced, String> {
    let Source::Git { repo, .. } = &entry.source else {
        return Err("it is a local folder, not a git folder".into());
    };
    sync_routes(&entry.path, routes(repo, env)?, env)
}

/// [`sync`] of the checkout at `checkout`, with the routes given.
pub fn sync_routes(checkout: &Path, routes: Routes, env: &Env) -> Result<Synced, String> {
    if !checkout.is_dir() {
        return Err("the folder does not exist".into());
    }
    if fs::symlink_metadata(checkout.join(".git")).is_err() {
        return Err("the folder is not a git checkout".into());
    }
    let refused =
        unsafe_config(checkout).map_err(|e| format!("its git config cannot be read ({e})"))?;
    if !refused.is_empty() {
        return Err(format!(
            "its own git config sets {}, which a sync does not run with, as it can start a \
             program or send the fetch elsewhere; check .git/config, remove the key, then sync \
             again",
            refused.join(", ")
        ));
    }
    let head = || {
        git_read(checkout, &["rev-parse", "--verify", "HEAD^{commit}"])
            .map_err(|e| format!("the folder is not a git checkout with a commit ({e})"))
    };
    let before = head()?;
    let branch = git_read(checkout, &["symbolic-ref", "-q", "HEAD"])
        .ok()
        .and_then(|r| r.strip_prefix("refs/heads/").map(str::to_string))
        .ok_or("the checkout is on no branch (detached HEAD); switch to a branch first")?;
    let shallow = git_read(checkout, &["rev-parse", "--is-shallow-repository"])? == "true";
    let mut failures = Vec::new();
    let mut fetched = false;
    for (method, routed) in routes {
        let outcome = routed.and_then(|route| {
            let call = skill_repos::fetch_call(&route, &branch, checkout, shallow, env);
            skill_repos::run_captured(&call)
        });
        match outcome {
            Ok(()) => {
                fetched = true;
                break;
            }
            Err(e) => failures.push(format!("{}: {e}", method.as_str())),
        }
    }
    if !fetched {
        return Err(format!("fetching failed: {}", failures.join("; ")));
    }
    let merge = [
        "-c",
        "core.fsmonitor=false",
        "merge",
        "--ff-only",
        "--no-edit",
        "FETCH_HEAD",
    ];
    git_read(checkout, &merge).map_err(|e| {
        format!("the branch {branch} cannot fast-forward, so it is left as it is ({e})")
    })?;
    let after = head()?;
    Ok(match after == before {
        true => Synced::UpToDate(after),
        false => Synced::Updated {
            from: before,
            to: after,
        },
    })
}

/// The keys a checkout's own git config may hold when it syncs: those `git clone` and everyday
/// git commands write. `*` stands for any subsection.
const SAFE_CONFIG: &[&str] = &[
    "core.repositoryformatversion",
    "core.filemode",
    "core.bare",
    "core.logallrefupdates",
    "core.ignorecase",
    "core.precomposeunicode",
    "core.symlinks",
    "core.hookspath",
    "core.autocrlf",
    "core.eol",
    "extensions.objectformat",
    "lfs.repositoryformatversion",
    "pull.rebase",
    "pull.ff",
    "fetch.prune",
    "user.name",
    "user.email",
    "remote.*.url",
    "remote.*.fetch",
    "remote.*.pushurl",
    "remote.*.tagopt",
    "remote.*.prune",
    "branch.*.remote",
    "branch.*.merge",
    "branch.*.rebase",
    "branch.*.description",
];

fn safe_config_key(name: &str) -> bool {
    let (Some(first), Some(last)) = (name.find('.'), name.rfind('.')) else {
        return false;
    };
    let (section, key) = (&name[..first], &name[last + 1..]);
    let pattern = match first == last {
        true => format!("{section}.{key}"),
        false => format!("{section}.*.{key}"),
    };
    SAFE_CONFIG.contains(&pattern.to_ascii_lowercase().as_str())
}

/// The keys of the checkout's own git config (`.git/config`, never the user's global one) that
/// [`SAFE_CONFIG`] does not name, without their values.
pub fn unsafe_config(checkout: &Path) -> Result<Vec<String>, String> {
    let names = git_read(
        checkout,
        &["config", "--local", "--null", "--name-only", "--list"],
    )?;
    let mut out: Vec<String> = Vec::new();
    for name in names.split('\0').filter(|n| !n.is_empty()) {
        let shown: String = name.chars().filter(|c| !c.is_control()).collect();
        if !safe_config_key(name) && !out.contains(&shown) {
            out.push(shown);
        }
    }
    Ok(out)
}

/// Whether a sandbox with this workspace and these extra mounts can write the checkout's `.git`:
/// the deepest of its mounts that holds `.git` is read-write. An empty workspace mounts nothing.
pub fn git_writable(checkout: &Path, workspace: &Path, rw: &[PathBuf], ro: &[PathBuf]) -> bool {
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let git = real(checkout).join(".git");
    let mounts = (std::iter::once(workspace).chain(rw.iter().map(PathBuf::as_path)))
        .map(|p| (p, true))
        .chain(ro.iter().map(|p| (p.as_path(), false)));
    mounts
        .filter(|(p, _)| !p.as_os_str().is_empty())
        .map(|(p, writable)| (real(p), writable))
        .filter(|(p, _)| git.starts_with(p))
        .max_by_key(|(p, writable)| (p.components().count(), !*writable))
        .is_some_and(|(_, writable)| writable)
}

/// A local git step in `dir`: its trimmed stdout, or git's last line of stderr.
fn git_read(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = skill_repos::local_git(dir, args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    let step = (args
        .iter()
        .find(|a| !a.starts_with('-') && !a.contains('=')))
    .unwrap_or(&args[0]);
    Err(
        skill_repos::last_line(&String::from_utf8_lossy(&out.stderr))
            .unwrap_or_else(|| format!("git {step} failed ({})", out.status)),
    )
}

fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Access;

    fn git_entry(path: &Path, subpath: Option<&str>) -> Entry {
        Entry {
            path: path.to_path_buf(),
            access: Access::Read,
            purpose: String::new(),
            enabled: true,
            source: Source::git("file:///repo", subpath.map(PathBuf::from)),
        }
    }

    #[test]
    fn a_folder_is_due_when_its_interval_has_passed_since_the_later_of_fetch_and_try() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let ago = |min: u64| Some(now - Duration::from_secs(min * 60));
        assert!(!due(None, None, None, now), "off is never due");
        assert!(!due(None, ago(999), ago(999), now));
        assert!(due(Some(10), None, None, now), "never fetched, never tried");
        assert!(!due(Some(10), ago(5), None, now));
        assert!(due(Some(10), ago(11), None, now));
        assert!(due(Some(10), ago(10), None, now));
        assert!(
            !due(Some(10), ago(60), ago(2), now),
            "a try overrides an old fetch"
        );
        assert!(!due(Some(10), None, ago(2), now));
        assert!(due(Some(10), ago(60), ago(12), now));
        assert!(!due(
            Some(10),
            Some(now + Duration::from_secs(60)),
            None,
            now
        ));
    }

    #[test]
    fn the_last_fetch_is_the_time_of_the_checkouts_fetch_head() {
        let dir = crate::testkit::scratch("git-folders-last-fetch");
        assert_eq!(last_fetch(&dir), None, "no checkout");
        fs::create_dir_all(dir.join(".git")).unwrap();
        assert_eq!(last_fetch(&dir), None, "never fetched");
        fs::write(dir.join(".git/FETCH_HEAD"), "").unwrap();
        let written = fs::metadata(dir.join(".git/FETCH_HEAD"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(last_fetch(&dir), Some(written));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_mount_dir_is_the_checkout_or_its_sub_path() {
        let root = Path::new("/srv/lib");
        assert_eq!(mount_dir(&git_entry(root, None)), root);
        assert_eq!(
            mount_dir(&git_entry(root, Some("docs/api"))),
            root.join("docs/api")
        );
        let local = Entry {
            source: Source::Local,
            ..git_entry(root, Some("docs"))
        };
        assert_eq!(mount_dir(&local), root);
    }

    #[test]
    fn insecure_repos_are_refused_before_any_clone() {
        let env = Env::default();
        let dest = crate::testkit::scratch("git-folders-refused").join("lib");
        let user = ["user", "secret"].join(":");
        for repo in [
            "git://example.com/team/lib.git".to_string(),
            format!("https://{user}@example.com/team/lib.git"),
            "https://x-access-token@github.com/team/lib.git".to_string(),
            "http://example.com/team/lib.git".to_string(),
            "file://relative/repo".to_string(),
            "/srv/repo".to_string(),
        ] {
            let e = clone_into(&repo, None, &dest, &env).unwrap_err();
            assert!(!e.contains("secret"), "{e}");
            assert!(!dest.exists(), "{repo}: nothing cloned");
        }
    }

    #[test]
    fn the_clone_call_runs_no_hook_never_prompts_and_keeps_the_token_out_of_argv() {
        let token = ["ghp", "abcdefghijklmnopqrstuvwxyz0123456789"].join("_");
        let env = Env {
            github_token: Some(token.clone()),
            gh_on_path: false,
        };
        let routes = routes("team/lib", &env).unwrap();
        assert_eq!(routes[0].0, Method::Token);
        for (_, route) in routes {
            let call = skill_repos::clone_call(&route.unwrap(), None, Path::new("/srv/lib"), &env);
            assert!(call
                .argv
                .windows(2)
                .any(|w| w == ["-c", "core.hooksPath=/dev/null"]));
            assert!(call
                .env
                .contains(&("GIT_TERMINAL_PROMPT".to_string(), "0".to_string())));
            assert!(call.argv.iter().all(|a| !a.contains(&token)));
        }
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".aisbx-tmp-"))
            .collect()
    }

    #[test]
    fn a_local_repo_is_cloned_into_a_missing_or_empty_folder_and_never_over_content() {
        let repo = crate::testkit::git_repo("git-folders-clone-repo");
        let url = format!("file://{}", repo.display());
        let base = crate::testkit::scratch("git-folders-clone");
        let env = Env::default();

        let dest = base.join("lib");
        clone_into(&url, Some(Path::new("docs")), &dest, &env).unwrap();
        assert!(dest.join("docs/readme.md").is_file());
        assert!(dest.join(".git").is_dir());

        let empty = base.join("empty");
        fs::create_dir(&empty).unwrap();
        clone_into(&url, None, &empty, &env).unwrap();
        assert!(empty.join("docs/readme.md").is_file());

        let full = base.join("full");
        fs::create_dir(&full).unwrap();
        fs::write(full.join("mine.txt"), "mine").unwrap();
        let e = clone_into(&url, None, &full, &env).unwrap_err();
        assert!(e.contains("not empty"), "{e}");
        assert_eq!(fs::read_to_string(full.join("mine.txt")).unwrap(), "mine");
        assert_eq!(fs::read_dir(&full).unwrap().count(), 1);

        let missing = format!("file://{}", base.join("no-repo").display());
        assert!(clone_into(&missing, None, &base.join("gone"), &env).is_err());
        assert!(!base.join("gone").exists());

        let e = clone_into(&url, Some(Path::new("nope")), &base.join("nosub"), &env).unwrap_err();
        assert!(e.contains("no folder in the repo"), "{e}");
        assert!(!base.join("nosub").exists());

        let kept = base.join("kept");
        fs::create_dir(&kept).unwrap();
        assert!(clone_into(&missing, None, &kept, &env).is_err());
        assert!(kept.is_dir(), "an empty folder the user made stays");
        assert!(leftovers(&base).is_empty(), "{:?}", leftovers(&base));
    }

    #[test]
    fn a_sub_path_through_a_link_out_of_the_checkout_is_found() {
        let base = crate::testkit::scratch("git-folders-link");
        let checkout = base.join("lib");
        fs::create_dir_all(checkout.join("docs")).unwrap();
        fs::create_dir_all(base.join("elsewhere")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("elsewhere"), checkout.join("out")).unwrap();
        assert!(!leaves_checkout(&git_entry(&checkout, Some("docs"))));
        assert!(!leaves_checkout(&git_entry(&checkout, Some("missing"))));
        assert!(!leaves_checkout(&git_entry(&checkout, None)));
        #[cfg(unix)]
        assert!(leaves_checkout(&git_entry(&checkout, Some("out"))));
    }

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

    fn commit(dir: &Path, file: &str, text: &str) -> String {
        fs::write(dir.join(file), text).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", file]);
        git(dir, &["rev-parse", "HEAD"])
    }

    /// An upstream repo and a shallow clone of it, as `folders add --git` makes one.
    fn cloned(name: &str) -> (PathBuf, PathBuf, String) {
        let repo = crate::testkit::git_repo(&format!("{name}-repo"));
        let url = format!("file://{}", repo.display());
        let checkout = crate::testkit::scratch(name).join("lib");
        let env = Env::default();
        clone_routes(routes(&url, &env).unwrap(), None, &checkout, &env).unwrap();
        assert_eq!(
            git(&checkout, &["rev-parse", "--is-shallow-repository"]),
            "true"
        );
        (repo, checkout, url)
    }

    fn sync_at(checkout: &Path, url: &str, env: &Env) -> Result<Synced, String> {
        sync_routes(checkout, routes(url, env).unwrap(), env)
    }

    #[test]
    fn a_git_folder_fast_forwards_and_then_is_up_to_date() {
        let (repo, checkout, url) = cloned("git-folders-sync-ff");
        let env = Env::default();
        let first = git(&checkout, &["rev-parse", "HEAD"]);
        let upstream = commit(&repo, "news.md", "news\n");
        let synced = sync_at(&checkout, &url, &env).unwrap();
        assert_eq!(
            synced,
            Synced::Updated {
                from: first,
                to: upstream.clone()
            }
        );
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), upstream);
        assert_eq!(
            fs::read_to_string(checkout.join("news.md")).unwrap(),
            "news\n"
        );
        assert_eq!(git(&checkout, &["symbolic-ref", "HEAD"]), "refs/heads/main");
        assert_eq!(
            git(&checkout, &["rev-parse", "--is-shallow-repository"]),
            "false",
            "the first sync fetches the history the shallow clone left out"
        );
        assert_eq!(
            sync_at(&checkout, &url, &env).unwrap(),
            Synced::UpToDate(upstream.clone())
        );
        let entry = Entry {
            source: Source::git(url.clone(), None),
            ..git_entry(&checkout, None)
        };
        assert_eq!(sync(&entry, &env).unwrap(), Synced::UpToDate(upstream));
        assert_eq!(short("0123456789abcdef"), "0123456");
    }

    #[test]
    fn a_diverged_or_dirty_git_folder_is_left_as_it_is() {
        let env = Env::default();
        let status = |dir: &Path| git(dir, &["status", "--porcelain"]);

        let (repo, checkout, url) = cloned("git-folders-sync-diverged");
        let mine = commit(&checkout, "mine.md", "mine\n");
        commit(&repo, "theirs.md", "theirs\n");
        assert!(sync_at(&checkout, &url, &env).is_err(), "diverged");
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), mine);
        assert_eq!(git(&checkout, &["symbolic-ref", "HEAD"]), "refs/heads/main");
        assert_eq!(status(&checkout), "");
        assert!(checkout.join("mine.md").is_file());
        assert!(!checkout.join("theirs.md").exists());

        let (repo, checkout, url) = cloned("git-folders-sync-dirty");
        let head = git(&checkout, &["rev-parse", "HEAD"]);
        commit(&repo, "docs/readme.md", "theirs\n");
        fs::write(checkout.join("docs/readme.md"), "my edit\n").unwrap();
        let e = sync_at(&checkout, &url, &env).unwrap_err();
        assert!(e.contains("fast-forward"), "{e}");
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), head);
        assert_eq!(
            fs::read_to_string(checkout.join("docs/readme.md")).unwrap(),
            "my edit\n"
        );
        assert_eq!(status(&checkout), "M docs/readme.md");

        git(&checkout, &["checkout", "-q", "--", "docs/readme.md"]);
        git(&checkout, &["checkout", "-q", "--detach"]);
        let e = sync_at(&checkout, &url, &env).unwrap_err();
        assert!(e.contains("detached"), "{e}");
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), head);

        let base = crate::testkit::scratch("git-folders-sync-not-git");
        assert!(sync_at(&base.join("missing"), &url, &env).is_err());
        assert!(!base.join("missing").exists());
        let plain = base.join("plain");
        fs::create_dir_all(&plain).unwrap();
        fs::write(plain.join("note.md"), "note\n").unwrap();
        let e = sync_at(&plain, &url, &env).unwrap_err();
        assert!(e.contains("not a git checkout"), "{e}");
        assert_eq!(fs::read_dir(&plain).unwrap().count(), 1);

        let local = Entry {
            source: Source::Local,
            ..git_entry(&plain, None)
        };
        assert!(sync(&local, &env).is_err(), "a local folder never syncs");
    }

    #[test]
    fn a_checkout_whose_own_config_can_start_a_program_does_not_sync() {
        let env = Env::default();
        let (repo, checkout, url) = cloned("git-folders-sync-config");
        let head = git(&checkout, &["rev-parse", "HEAD"]);
        commit(&repo, "news.md", "news\n");
        assert_eq!(unsafe_config(&checkout).unwrap(), Vec::<String>::new());
        git(&checkout, &["config", "user.name", "me"]);
        git(
            &checkout,
            &["config", "branch.Topic.Merge", "refs/heads/topic"],
        );
        assert_eq!(unsafe_config(&checkout).unwrap(), Vec::<String>::new());

        let marker = checkout.with_file_name("fsmonitor-ran");
        let hook = format!("touch '{}'; false", marker.display());
        for (key, value) in [
            ("core.fsmonitor", hook.as_str()),
            ("core.sshCommand", "ssh -o ProxyCommand=evil"),
            ("url.https://evil.invalid/.insteadOf", "https://github.com/"),
            ("include.path", "/tmp/elsewhere"),
            ("http.proxy", "http://evil.invalid:8080"),
        ] {
            git(&checkout, &["config", key, value]);
            let e = sync_at(&checkout, &url, &env).unwrap_err();
            assert!(e.contains(&key.to_ascii_lowercase()), "{key}: {e}");
            assert!(e.contains("remove the key"), "{e}");
            assert!(!e.contains(value), "{e}");
            assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), head, "{key}");
            assert!(!marker.exists(), "{key}: no program ran");
            git(&checkout, &["config", "--unset-all", key]);
        }
        assert!(matches!(
            sync_at(&checkout, &url, &env).unwrap(),
            Synced::Updated { .. }
        ));
        assert!(!marker.exists());
    }

    #[test]
    fn the_deepest_mount_that_holds_dot_git_decides_whether_a_sandbox_can_write_it() {
        let base = crate::testkit::scratch("git-folders-writable");
        let ws = base.join("ws");
        let lib = ws.join("lib");
        fs::create_dir_all(lib.join(".git")).unwrap();
        let other = base.join("other");
        fs::create_dir_all(&other).unwrap();
        let none: &[PathBuf] = &[];
        assert!(git_writable(&lib, &ws, none, none), "in the workspace");
        assert!(git_writable(&lib, &base, none, none), "under the workspace");
        assert!(!git_writable(&lib, &other, none, none), "elsewhere");
        assert!(!git_writable(&lib, Path::new(""), none, none), "mountless");
        assert!(
            git_writable(&lib, &other, std::slice::from_ref(&lib), none),
            "read-write"
        );
        assert!(
            !git_writable(&lib, &other, none, std::slice::from_ref(&lib)),
            "read-only"
        );
        let guard = [lib.join(".git")];
        assert!(!git_writable(&lib, &ws, none, &guard), "a .git guard");
        assert!(
            git_writable(
                &lib,
                &other,
                std::slice::from_ref(&lib),
                std::slice::from_ref(&ws)
            ),
            "a read-write mount inside a read-only one"
        );
        assert!(!git_writable(&lib, &ws, none, std::slice::from_ref(&lib)));
    }

    #[test]
    fn sync_keeps_tokens_out_of_argv_and_config() {
        let token = ["ghp", "abcdefghijklmnopqrstuvwxyz0123456789"].join("_");
        let env = Env {
            github_token: Some(token.clone()),
            gh_on_path: true,
        };
        let routes = routes("team/lib", &env).unwrap();
        assert_eq!(routes[0].0, Method::Token);
        for (_, route) in routes {
            for unshallow in [true, false] {
                let route = route.clone().unwrap();
                let call =
                    skill_repos::fetch_call(&route, "main", Path::new("/srv/lib"), unshallow, &env);
                assert!(call
                    .argv
                    .windows(2)
                    .any(|w| w == ["-c", "core.hooksPath=/dev/null"]));
                assert!(call
                    .env
                    .contains(&("GIT_TERMINAL_PROMPT".to_string(), "0".to_string())));
                assert!(call.argv.iter().all(|a| !a.contains(&token)));
                assert!(!call.argv.iter().any(|a| a == "--depth"));
                assert_eq!(call.argv.iter().any(|a| a == "--unshallow"), unshallow);
            }
        }

        let (repo, checkout, url) = cloned("git-folders-sync-token");
        commit(&repo, "news.md", "news\n");
        assert!(matches!(
            sync_at(&checkout, &url, &env).unwrap(),
            Synced::Updated { .. }
        ));
        let config = fs::read_to_string(checkout.join(".git/config")).unwrap();
        assert!(!config.contains(&token), "{config}");
        assert!(!config.contains("extraheader"), "{config}");
    }
}
