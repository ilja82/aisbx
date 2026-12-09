//! Host folders whose content is a git repo: the experimental switch, the first clone into the
//! folder the user names, and the folder a sandbox mounts (the checkout, or one folder in it).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::folders::{Entry, Source};
use crate::skill_repos::{self, Env, Method, Route};

/// The variable that turns experimental features on, as a comma- or space-separated list.
pub const EXPERIMENTAL_ENV: &str = "AISBX_EXPERIMENTAL";
/// The name in [`EXPERIMENTAL_ENV`] that turns git folders on.
pub const FEATURE: &str = "git-folders";

/// Whether git folders are on for this run; always off under the test guard.
pub fn enabled() -> bool {
    if cfg!(any(test, feature = "test-support")) {
        false
    } else {
        listed(std::env::var(EXPERIMENTAL_ENV).ok().as_deref())
    }
}

/// Whether an [`EXPERIMENTAL_ENV`] value names [`FEATURE`].
pub fn listed(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        v.split(|c: char| c == ',' || c.is_whitespace())
            .any(|name| name == FEATURE)
    })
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
    fn the_switch_is_on_only_where_the_variable_names_it() {
        assert!(!listed(None));
        assert!(!listed(Some("")));
        assert!(!listed(Some("git-folder")));
        assert!(!listed(Some("git-folders-x")));
        assert!(listed(Some("git-folders")));
        assert!(listed(Some("other,git-folders")));
        assert!(listed(Some("other git-folders")));
        assert!(!enabled(), "off under the test guard");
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
}
