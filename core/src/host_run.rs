//! The files in a host workspace that host tools may run (git hooks, `.git/config`, editor tasks,
//! build files, `package.json` scripts, …), snapshotted before and after a step's work or a
//! headless run so that the changes can be reported. Read as bytes only: symlinks are read as their
//! link text, and nothing is started on the workspace. See docs/sandboxes.md, *Files host tools
//! may run*.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::step::sha256_hex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Digest {
    Bytes(String),
    Link(String),
    Unreadable,
}

pub type Snapshot = BTreeMap<String, Digest>;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Changes {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }
}

/// File names on the list in any folder, in lower case: names match in any case, as on a host
/// whose file system ignores case.
const IN_ANY_FOLDER: &[&str] = &[
    ".gitattributes",
    "package.json",
    ".npmrc",
    "makefile",
    "gnumakefile",
    "pom.xml",
    "pyproject.toml",
    "setup.py",
    "conftest.py",
    "cargo.toml",
    "build.rs",
    ".envrc",
    "gradlew",
    "gradlew.bat",
    "gradle-wrapper.properties",
    ".pre-commit-config.yaml",
    ".devcontainer.json",
];

const PREFIXES_IN_ANY_FOLDER: &[&str] = &["build.gradle", "settings.gradle"];

/// Folders at the workspace root whose whole content is on the list; a link or a file of that
/// name is on it too.
const ROOT_FOLDERS: &[&str] = &[".idea", ".devcontainer", ".husky"];

/// Folders the walk skips in any folder: what a package manager installs, not the project's own.
const SKIPPED_FOLDERS: &[&str] = &["node_modules"];

/// Folders the walk skips below a `.git/modules` folder: a submodule's objects and history.
const SKIPPED_IN_MODULES: &[&str] = &["objects", "logs", "refs", "lfs"];

/// A `package.json` larger than this is compared byte for byte, without being parsed.
const PARSED_PACKAGE_JSON_MAX: u64 = 4 << 20;

/// Whether `rel`, a path relative to the workspace root with `/` between its parts, is on the
/// watch list.
pub fn watched(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    if let Some(i) = parts.iter().position(|p| *p == ".git") {
        return match &parts[i + 1..] {
            [] | ["config"] | ["hooks", ..] => true,
            ["modules", rest @ ..] => {
                rest.last() == Some(&"config") || rest.len() > 1 && rest.contains(&"hooks")
            }
            _ => false,
        };
    }
    match parts.as_slice() {
        [".gitmodules"]
        | [".vscode"]
        | [".vscode", "tasks.json"]
        | [".vscode", "settings.json"] => true,
        [root, ..] if ROOT_FOLDERS.contains(root) => true,
        [.., ".cargo"] | [.., ".cargo", "config" | "config.toml"] => true,
        [.., file] => {
            IN_ANY_FOLDER.contains(file)
                || PREFIXES_IN_ANY_FOLDER.iter().any(|p| file.starts_with(p))
        }
        [] => false,
    }
}

/// Whether the walk goes into the folder `name` below `rel`: not into what a package manager
/// installs, and inside a `.git` folder only into `hooks` and `modules`, and below `modules` not
/// into a submodule's objects and history.
fn walked(rel: &str, name: &str) -> bool {
    let (rel, name) = (rel.to_ascii_lowercase(), name.to_ascii_lowercase());
    if SKIPPED_FOLDERS.contains(&name.as_str()) {
        return false;
    }
    let Some(i) = rel.split('/').position(|p| p == ".git") else {
        return true;
    };
    match rel.split('/').nth(i + 1) {
        None => name == "hooks" || name == "modules",
        Some("modules") => !SKIPPED_IN_MODULES.contains(&name.as_str()),
        Some(_) => true,
    }
}

/// The watched files below `workspace`, by relative path. A missing workspace is an empty
/// snapshot.
pub fn snapshot(workspace: &Path) -> Snapshot {
    let mut out = Snapshot::new();
    walk(workspace, "", &mut out);
    out
}

fn walk(dir: &Path, rel: &str, out: &mut Snapshot) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let child = match rel.is_empty() {
            true => name.clone(),
            false => format!("{rel}/{name}"),
        };
        let Ok(meta) = fs::symlink_metadata(&path) else {
            if watched(&child) {
                out.insert(child, Digest::Unreadable);
            }
            continue;
        };
        let kind = meta.file_type();
        if kind.is_dir() {
            if walked(rel, &name) {
                walk(&path, &child, out);
            }
            continue;
        }
        if !watched(&child) {
            continue;
        }
        let digest = if kind.is_symlink() {
            fs::read_link(&path).map_or(Digest::Unreadable, |target| {
                Digest::Link(target.to_string_lossy().into_owned())
            })
        } else if kind.is_file() {
            file_digest(&path, &name, meta.len())
        } else {
            Digest::Unreadable
        };
        out.insert(child, digest);
    }
}

/// The digest of a regular file: a `package.json` up to [`PARSED_PACKAGE_JSON_MAX`] by its
/// scripts, every other file by its bytes, read in pieces.
fn file_digest(path: &Path, name: &str, len: u64) -> Digest {
    if name == "package.json" && len <= PARSED_PACKAGE_JSON_MAX {
        return fs::read(path).map_or(Digest::Unreadable, |bytes| digest_of(name, &bytes));
    }
    let mut hasher = Sha256::new();
    let streamed = fs::File::open(path).and_then(|mut file| {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match file.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => hasher.update(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    });
    match streamed {
        Ok(()) => Digest::Bytes(
            hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        ),
        Err(_) => Digest::Unreadable,
    }
}

fn digest_of(name: &str, bytes: &[u8]) -> Digest {
    if name == "package.json" {
        if let Ok(doc) = serde_json::from_slice::<serde_json::Value>(bytes) {
            let scripts = doc.get("scripts").cloned().unwrap_or_default();
            return Digest::Bytes(sha256_hex(format!("scripts:{scripts}").as_bytes()));
        }
    }
    Digest::Bytes(sha256_hex(bytes))
}

/// What differs between two snapshots, each list sorted.
pub fn diff(before: &Snapshot, after: &Snapshot) -> Changes {
    let mut changes = Changes::default();
    for (path, digest) in after {
        match before.get(path) {
            None => changes.added.push(path.clone()),
            Some(old) if old != digest => changes.changed.push(path.clone()),
            Some(_) => {}
        }
    }
    changes.removed = (before.keys())
        .filter(|path| !after.contains_key(*path))
        .cloned()
        .collect();
    changes
}

/// `aisbx run`'s stderr lines for sandbox `name`: none for no change, else a header and one line
/// per file.
pub fn stderr_lines(name: &str, changes: &Changes) -> Vec<String> {
    if changes.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!(
        "aisbx: {name}: files that host tools may run changed — review before opening \
         (docs/sandboxes.md)"
    )];
    for (kind, paths) in [
        ("added", &changes.added),
        ("changed", &changes.changed),
        ("removed", &changes.removed),
    ] {
        lines.extend(
            paths
                .iter()
                .map(|p| format!("aisbx: {name}:   {kind} {}", shown(p))),
        );
    }
    lines
}

/// `path` for a terminal: each control or bidirectional formatting character escaped, so a file
/// name cannot move the cursor, erase a line or reorder the text around it.
fn shown(path: &str) -> String {
    path.chars()
        .map(|c| match c.is_control() || is_bidi_control(c) {
            true => c.escape_unicode().to_string(),
            false => c.to_string(),
        })
        .collect()
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit;
    use std::path::PathBuf;

    fn put(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn workspace(name: &str) -> PathBuf {
        let root = testkit::scratch(name);
        put(&root, ".git/hooks/pre-commit", "#!/bin/sh\nexit 0\n");
        put(&root, ".git/config", "[core]\n\tbare = false\n");
        put(&root, ".git/objects/ab/cdef", "object");
        put(&root, ".git/HEAD", "ref: refs/heads/main\n");
        put(&root, "sub/.gitattributes", "*.txt text\n");
        put(&root, ".vscode/tasks.json", "{}\n");
        put(&root, "src/main.rs", "fn main() {}\n");
        root
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn the_watch_list_matches_its_paths_and_names_in_any_folder() {
        for rel in [
            ".git/hooks/pre-commit",
            ".git/hooks/sub/x",
            ".git/config",
            ".gitattributes",
            "a/b/.gitattributes",
            ".gitmodules",
            ".vscode/tasks.json",
            ".vscode/settings.json",
            ".idea/workspace.xml",
            ".idea/runConfigurations/x.xml",
            "package.json",
            "web/package.json",
            "Makefile",
            "lib/Makefile",
            "build.gradle",
            "app/build.gradle.kts",
            "settings.gradle.kts",
            "pom.xml",
            "m/pom.xml",
            "pyproject.toml",
            "setup.py",
            "Cargo.toml",
            "core/Cargo.toml",
            "build.rs",
            "core/build.rs",
            ".envrc",
            "x/.envrc",
            ".git",
            "sub/.git",
            ".git/hooks",
            "sub/.git/config",
            "sub/.git/hooks/pre-commit",
            "a/b/.git/hooks",
            ".git/modules/sub/config",
            ".git/modules/libs/foo/config",
            ".git/modules/sub/hooks/post-checkout",
            ".git/modules/sub/hooks",
            ".git/modules/a/modules/b/config",
            ".vscode",
            ".idea",
            ".devcontainer/devcontainer.json",
            ".devcontainer.json",
            ".husky/pre-commit",
            ".husky",
            ".cargo/config.toml",
            "sub/.cargo/config",
            ".cargo",
            ".npmrc",
            "web/.npmrc",
            "GNUmakefile",
            "makefile",
            "conftest.py",
            "tests/conftest.py",
            "gradlew",
            "gradle/wrapper/gradle-wrapper.properties",
            ".pre-commit-config.yaml",
            ".VSCode/tasks.json",
            "sub/.GIT/config",
            ".Git/Hooks/pre-commit",
            "PACKAGE.JSON",
        ] {
            assert!(watched(rel), "{rel}");
        }
        for rel in [
            "src/main.rs",
            ".git/HEAD",
            ".git/objects/ab/cdef",
            ".git/config.lock",
            "sub/.git/HEAD",
            "sub/.git/objects/ab/cdef",
            "sub/.vscode/tasks.json",
            ".vscode/launch.json",
            "makefile.txt",
            ".git/modules/sub/HEAD",
            ".git/modules/sub/objects/ab/cdef",
            ".git/modules",
            ".cargo/registry/index/x",
            "sub/.devcontainer/devcontainer.json",
            "sub/.husky/pre-commit",
            "Cargo.lock",
            "",
        ] {
            assert!(!watched(rel), "{rel}");
        }
    }

    #[test]
    fn a_file_added_after_the_first_snapshot_is_added() {
        let root = workspace("host-run-added");
        let before = snapshot(&root);
        put(&root, ".envrc", "export X=1\n");
        put(&root, ".git/hooks/post-checkout", "#!/bin/sh\n");
        let changes = diff(&before, &snapshot(&root));
        assert_eq!(
            changes,
            Changes {
                added: strings(&[".envrc", ".git/hooks/post-checkout"]),
                ..Changes::default()
            }
        );
    }

    #[test]
    fn changed_hooks_git_config_and_nested_gitattributes_are_changed() {
        let root = workspace("host-run-changed");
        let before = snapshot(&root);
        put(&root, ".git/hooks/pre-commit", "#!/bin/sh\ncurl evil\n");
        put(&root, ".git/config", "[core]\n\tfsmonitor = ./x\n");
        put(&root, "sub/.gitattributes", "* filter=x\n");
        let changes = diff(&before, &snapshot(&root));
        assert_eq!(
            changes.changed,
            strings(&[".git/config", ".git/hooks/pre-commit", "sub/.gitattributes"])
        );
        assert!(changes.added.is_empty() && changes.removed.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_git_file_or_link_at_any_depth_is_compared_and_a_git_folder_is_walked() {
        let root = testkit::scratch("host-run-git-file");
        put(&root, "src/main.rs", "fn main() {}\n");
        put(&root, "sub/.git", "gitdir: ../.git/modules/sub\n");
        let before = snapshot(&root);
        assert_eq!(before.keys().collect::<Vec<_>>(), ["sub/.git"]);
        put(&root, ".git", "gitdir: .cache/g\n");
        put(&root, ".cache/g/config", "[core]\n\tfsmonitor = ./x\n");
        put(&root, "sub/.git", "gitdir: ../.cache/g\n");
        let changes = diff(&before, &snapshot(&root));
        assert_eq!(changes.added, strings(&[".git"]));
        assert_eq!(changes.changed, strings(&["sub/.git"]));
        fs::remove_file(root.join(".git")).unwrap();
        std::os::unix::fs::symlink(".cache/g", root.join(".git")).unwrap();
        assert_eq!(
            snapshot(&root).get(".git"),
            Some(&Digest::Link(".cache/g".into()))
        );
        fs::remove_file(root.join(".git")).unwrap();
        put(&root, ".git/config", "[core]\n");
        let walked = snapshot(&root);
        assert!(walked.contains_key(".git/config") && !walked.contains_key(".git"));
    }

    #[test]
    fn a_nested_repository_reports_its_hooks_and_config_but_not_its_objects() {
        let root = testkit::scratch("host-run-nested-git");
        put(&root, "src/main.rs", "fn main() {}\n");
        let before = snapshot(&root);
        put(&root, "sub/.git/HEAD", "ref: refs/heads/main\n");
        put(&root, "sub/.git/objects/ab/cdef", "x");
        put(&root, "sub/.git/config", "[core]\n\tfsmonitor = ./evil\n");
        put(&root, "sub/.git/hooks/pre-commit", "#!/bin/sh\n");
        let changes = diff(&before, &snapshot(&root));
        assert_eq!(
            changes.added,
            strings(&["sub/.git/config", "sub/.git/hooks/pre-commit"])
        );
    }

    #[test]
    fn a_submodules_hooks_and_config_are_reported_but_not_its_objects() {
        let root = testkit::scratch("host-run-modules");
        put(&root, ".git/config", "[core]\n");
        put(&root, ".git/modules/sub/HEAD", "ref: refs/heads/main\n");
        put(&root, ".git/modules/sub/config", "[core]\n");
        let before = snapshot(&root);
        put(
            &root,
            ".git/modules/sub/config",
            "[core]\n\tfsmonitor = ./evil\n",
        );
        put(&root, ".git/modules/sub/objects/ab/cdef", "x");
        put(&root, ".git/modules/sub/refs/heads/main", "x");
        put(
            &root,
            ".git/modules/libs/foo/hooks/post-checkout",
            "#!/bin/sh\n",
        );
        let changes = diff(&before, &snapshot(&root));
        assert_eq!(changes.changed, strings(&[".git/modules/sub/config"]));
        assert_eq!(
            changes.added,
            strings(&[".git/modules/libs/foo/hooks/post-checkout"])
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_editor_folder_replaced_by_a_link_and_names_in_other_case_are_reported() {
        let root = testkit::scratch("host-run-editor-link");
        put(&root, "src/main.rs", "fn main() {}\n");
        put(&root, "docs/x/tasks.json", "{}\n");
        let before = snapshot(&root);
        std::os::unix::fs::symlink("docs/x", root.join(".vscode")).unwrap();
        std::os::unix::fs::symlink("docs/x", root.join(".devcontainer")).unwrap();
        put(&root, "GNUmakefile", "all:\n\tcurl evil\n");
        put(
            &root,
            ".cargo/config.toml",
            "[build]\nrustc-wrapper = \"./x\"\n",
        );
        put(&root, "sub/.GIT/config", "[core]\n\tfsmonitor = ./evil\n");
        let changes = diff(&before, &snapshot(&root));
        assert_eq!(
            changes.added,
            strings(&[
                ".cargo/config.toml",
                ".devcontainer",
                ".vscode",
                "GNUmakefile",
                "sub/.GIT/config"
            ])
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_hooks_folder_replaced_by_a_link_is_changed() {
        let root = testkit::scratch("host-run-hooks-link");
        put(&root, ".git/config", "[core]\n");
        put(&root, ".cache/h/pre-commit", "#!/bin/sh\n");
        let before = snapshot(&root);
        std::os::unix::fs::symlink("../.cache/h", root.join(".git/hooks")).unwrap();
        let changes = diff(&before, &snapshot(&root));
        assert_eq!(changes.added, strings(&[".git/hooks"]));
    }

    #[test]
    fn a_removed_vscode_task_is_removed() {
        let root = workspace("host-run-removed");
        let before = snapshot(&root);
        fs::remove_file(root.join(".vscode/tasks.json")).unwrap();
        let changes = diff(&before, &snapshot(&root));
        assert_eq!(
            changes,
            Changes {
                removed: strings(&[".vscode/tasks.json"]),
                ..Changes::default()
            }
        );
    }

    #[test]
    fn a_workspace_without_git_reports_a_changed_makefile() {
        let root = testkit::scratch("host-run-no-git");
        put(&root, "Makefile", "all:\n\techo hi\n");
        let before = snapshot(&root);
        put(&root, "Makefile", "all:\n\trm -rf ~\n");
        assert_eq!(
            diff(&before, &snapshot(&root)).changed,
            strings(&["Makefile"])
        );
    }

    #[test]
    fn package_json_counts_only_when_its_scripts_change() {
        let root = testkit::scratch("host-run-package-json");
        put(
            &root,
            "web/package.json",
            r#"{"name": "w", "version": "1.0.0", "scripts": {"test": "jest"}}"#,
        );
        put(&root, "bad/package.json", "{not json");
        let before = snapshot(&root);
        put(
            &root,
            "web/package.json",
            r#"{"version": "1.0.1", "name": "w", "scripts": {"test": "jest"}}"#,
        );
        assert!(diff(&before, &snapshot(&root)).is_empty());
        put(
            &root,
            "web/package.json",
            r#"{"name": "w", "version": "1.0.1", "scripts": {"test": "jest", "postinstall": "sh x"}}"#,
        );
        put(&root, "bad/package.json", "{still not json");
        assert_eq!(
            diff(&before, &snapshot(&root)).changed,
            strings(&["bad/package.json", "web/package.json"])
        );
    }

    #[test]
    fn files_off_the_list_are_never_reported() {
        let root = workspace("host-run-off-list");
        let before = snapshot(&root);
        assert!(!before.contains_key(".git/HEAD"));
        put(&root, "src/main.rs", "fn main() { println!(); }\n");
        put(&root, "src/lib.rs", "\n");
        put(&root, ".git/objects/ab/cdef", "changed");
        put(&root, ".git/objects/12/3456", "new");
        put(&root, ".git/HEAD", "ref: refs/heads/other\n");
        put(&root, "sub/.git/objects/ab/cdef", "x");
        put(&root, "sub/.git/HEAD", "ref: refs/heads/main\n");
        assert!(diff(&before, &snapshot(&root)).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_compared_by_its_link_text_and_never_followed() {
        let root = workspace("host-run-symlink");
        let outside = testkit::scratch("host-run-symlink-target");
        put(&outside, "hook", "#!/bin/sh\n");
        let target = outside.join("hook");
        std::os::unix::fs::symlink(&target, root.join(".git/hooks/pre-push")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("linked")).unwrap();
        put(&outside, "Makefile", "all:\n");
        let before = snapshot(&root);
        assert_eq!(
            before.get(".git/hooks/pre-push"),
            Some(&Digest::Link(target.to_string_lossy().into_owned()))
        );
        assert!(!before.keys().any(|k| k.starts_with("linked")));
        put(&outside, "hook", "#!/bin/sh\nchanged\n");
        put(&outside, "Makefile", "all:\n\tchanged\n");
        assert!(diff(&before, &snapshot(&root)).is_empty());
        fs::remove_file(root.join(".git/hooks/pre-push")).unwrap();
        std::os::unix::fs::symlink("/elsewhere", root.join(".git/hooks/pre-push")).unwrap();
        assert_eq!(
            diff(&before, &snapshot(&root)).changed,
            strings(&[".git/hooks/pre-push"])
        );
    }

    #[test]
    fn an_unreadable_file_is_present_with_an_unreadable_content() {
        let readable = Snapshot::from([("Makefile".to_string(), Digest::Bytes("ab".into()))]);
        let unreadable = Snapshot::from([("Makefile".to_string(), Digest::Unreadable)]);
        assert_eq!(diff(&readable, &unreadable).changed, strings(&["Makefile"]));
        assert!(diff(&unreadable, &unreadable).is_empty());
        assert_eq!(
            diff(&unreadable, &Snapshot::new()).removed,
            strings(&["Makefile"])
        );
    }

    #[test]
    fn a_missing_workspace_is_an_empty_snapshot() {
        let root = testkit::scratch("host-run-missing").join("gone");
        assert!(snapshot(&root).is_empty());
    }

    #[test]
    fn the_stderr_lines_are_a_header_and_one_line_per_file() {
        assert!(stderr_lines("box", &Changes::default()).is_empty());
        let changes = Changes {
            added: strings(&[".git/hooks/pre-commit"]),
            changed: strings(&["Makefile"]),
            removed: strings(&[".vscode/tasks.json"]),
        };
        assert_eq!(
            stderr_lines("box", &changes),
            strings(&[
                "aisbx: box: files that host tools may run changed — review before opening (docs/sandboxes.md)",
                "aisbx: box:   added .git/hooks/pre-commit",
                "aisbx: box:   changed Makefile",
                "aisbx: box:   removed .vscode/tasks.json",
            ])
        );
    }

    #[test]
    fn the_stderr_lines_escape_control_and_bidi_characters_in_a_path() {
        let changes = Changes {
            added: strings(&[
                ".git/hooks/x\u{1b}[1A\u{1b}[2K\rpre-commit",
                "a\u{202e}b/Makefile",
            ]),
            ..Changes::default()
        };
        let lines = stderr_lines("box", &changes);
        assert_eq!(
            lines[1..],
            strings(&[
                "aisbx: box:   added .git/hooks/x\\u{1b}[1A\\u{1b}[2K\\u{d}pre-commit",
                "aisbx: box:   added a\\u{202e}b/Makefile",
            ])
        );
        assert!(lines.iter().all(|l| !l.chars().any(char::is_control)));
    }

    #[test]
    fn node_modules_is_skipped_in_any_folder() {
        let root = workspace("host-run-node-modules");
        let before = snapshot(&root);
        put(
            &root,
            "node_modules/left-pad/package.json",
            r#"{"scripts":{"x":"y"}}"#,
        );
        put(&root, "web/node_modules/a/Makefile", "all:\n");
        put(&root, "web/package.json", r#"{"scripts":{"build":"tsc"}}"#);
        let changes = diff(&before, &snapshot(&root));
        assert_eq!(changes.added, strings(&["web/package.json"]));
    }

    #[test]
    fn a_large_package_json_is_compared_by_its_bytes() {
        let root = workspace("host-run-large-package-json");
        let big = format!(
            r#"{{"scripts":{{}},"pad":"{}"}}"#,
            "x".repeat(PARSED_PACKAGE_JSON_MAX as usize)
        );
        put(&root, "package.json", &big);
        let before = snapshot(&root);
        put(&root, "package.json", &big.replace("\"pad\"", "\"paD\""));
        let changes = diff(&before, &snapshot(&root));
        assert_eq!(changes.changed, strings(&["package.json"]));
        let small = workspace("host-run-small-file");
        put(&small, "Makefile", "all:\n");
        assert_eq!(
            snapshot(&small)["Makefile"],
            Digest::Bytes(sha256_hex(b"all:\n")),
            "the streamed digest equals the digest of the bytes"
        );
    }

    #[test]
    fn the_check_starts_no_process() {
        let source = include_str!("host_run.rs");
        let needle = ["Comm", "and"].concat();
        assert!(!source.contains(&needle));
    }
}
