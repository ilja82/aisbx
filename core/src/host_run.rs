//! The files in a host workspace that host tools may run (git hooks, `.git/config`, editor tasks,
//! build files, `package.json` scripts, …), snapshotted before and after a step's work or a
//! headless run so that the changes can be reported. Read as bytes only: symlinks are read as their
//! link text, and nothing is started on the workspace. See docs/sandboxes.md, *Files host tools
//! may run*.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Serialize;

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

const IN_ANY_FOLDER: &[&str] = &[
    ".gitattributes",
    "package.json",
    "Makefile",
    "pom.xml",
    "pyproject.toml",
    "setup.py",
    "Cargo.toml",
    "build.rs",
    ".envrc",
];

const PREFIXES_IN_ANY_FOLDER: &[&str] = &["build.gradle", "settings.gradle"];

/// Whether `rel`, a path relative to the workspace root with `/` between its parts, is on the
/// watch list.
pub fn watched(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    match parts.as_slice() {
        [".git", "hooks", _, ..] | [".git", "config"] => true,
        [".gitmodules"] | [".vscode", "tasks.json"] | [".vscode", "settings.json"] => true,
        [".idea", _, ..] => true,
        _ if parts.contains(&".git") => false,
        [.., file] => {
            IN_ANY_FOLDER.contains(file)
                || PREFIXES_IN_ANY_FOLDER.iter().any(|p| file.starts_with(p))
        }
        [] => false,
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
            if name == ".git" && !rel.is_empty() {
                continue;
            }
            if rel == ".git" && name != "hooks" {
                continue;
            }
            walk(&path, &child, out);
            continue;
        }
        if rel == ".git" && name != "config" {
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
            fs::read(&path).map_or(Digest::Unreadable, |bytes| digest_of(&name, &bytes))
        } else {
            Digest::Unreadable
        };
        out.insert(child, digest);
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
        lines.extend(paths.iter().map(|p| format!("aisbx: {name}:   {kind} {p}")));
    }
    lines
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
        ] {
            assert!(watched(rel), "{rel}");
        }
        for rel in [
            "src/main.rs",
            ".git/HEAD",
            ".git/objects/ab/cdef",
            ".git/hooks",
            ".git/config.lock",
            "sub/.git/config",
            "sub/.git/hooks/pre-commit",
            "sub/.vscode/tasks.json",
            ".vscode/launch.json",
            ".idea",
            "makefile.txt",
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
        put(&root, "sub/.git/hooks/pre-commit", "#!/bin/sh\n");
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
    fn the_check_starts_no_process() {
        let source = include_str!("host_run.rs");
        let needle = ["Comm", "and"].concat();
        assert!(!source.contains(&needle));
    }
}
