//! Copies of the kits that keep volumes on disk, in a folder of aisbx's own. sbx 0.56.0 refuses
//! to create a sandbox from a kit path whose storage an older sbx kept under the same sandbox
//! name; from a copy, the sandbox starts with empty storage and keeps its name.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};

use crate::job::Retry;
use crate::kits;
use crate::sbx;
use crate::state::state_dir;
use crate::tmpfs;

/// What a job and `aisbx up` say before they create a sandbox again from the copies.
pub const NOTE: &str = "sbx keeps storage that an sbx older than 0.56.0 made for this name, and \
                        gives it to no new sandbox of these kits: creating it again from aisbx's \
                        copies of the kits, with empty storage. The agent's earlier sessions stay \
                        behind.";

/// Where the copies live. Under the test guard, a scratch folder instead.
pub fn kits_dir() -> PathBuf {
    if cfg!(any(test, feature = "test-support")) {
        std::env::temp_dir().join("aisbx-tests-relocated")
    } else {
        state_dir().join("relocated")
    }
}

/// A kit path (as `sbx inspect` reports one) that is one of the copies.
pub fn is_copy(path: &Path) -> bool {
    path.starts_with(kits_dir())
}

/// Where the kit in `dir` goes in a create that sbx refused for an older sbx's storage: its copy
/// for a kit that keeps a volume on disk, else `dir` itself.
pub fn target(dir: &Path) -> PathBuf {
    let moves = !is_copy(dir) && tmpfs::declares_disk_volumes(dir).unwrap_or(false);
    match (moves, dir.file_name()) {
        (true, Some(kit)) => kits_dir().join(kit),
        _ => dir.to_path_buf(),
    }
}

/// [`target`] for each kit, in the same order.
pub fn targets(dirs: &[PathBuf]) -> Vec<PathBuf> {
    dirs.iter().map(|d| target(d)).collect()
}

/// Writes the copy of each kit whose [`target`] is not the kit itself, from the kit as it is now,
/// and returns [`targets`].
pub fn copies(dirs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let root = kits_dir();
    dirs.iter()
        .map(|dir| {
            let to = target(dir);
            if to == *dir {
                return Ok(to);
            }
            let kit = dir
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| anyhow!("{} names no kit", dir.display()))?;
            let path = kits::descriptor_path(dir);
            let text =
                fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            tmpfs::mirror(&root, dir, kit, &text)
        })
        .collect()
}

/// The second try of a `sbx create` that sbx refuses for an older sbx's storage: `argv` built
/// over [`targets`] of `dirs`, whose copies are written just before it runs. `None` when no kit
/// moves, so sbx has no reason to refuse.
pub fn retry(dirs: &[PathBuf], argv: impl FnOnce(&[PathBuf]) -> Vec<String>) -> Option<Retry> {
    let to = targets(dirs);
    if to == dirs {
        return None;
    }
    let sources = dirs.to_vec();
    Some(Retry {
        when: sbx::LEGACY_STORAGE,
        note: NOTE.to_string(),
        argv: argv(&to),
        prepare: Some(Arc::new(move || {
            copies(&sources).map(|_| ()).map_err(|e| format!("{e:#}"))
        })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(tag: &str, kit: &str, volume: bool) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!(
                "aisbx-relocate-fixture-{tag}-{}",
                std::process::id()
            ))
            .join(kit);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("files").join("probe")).unwrap();
        let volume = match volume {
            true => "  - type: com.docker.sandbox/volume@1\n    config: {path: /var/lib/probe}\n",
            false => "",
        };
        fs::write(
            kits::descriptor_path(&dir),
            format!(
                "# syntax=docker/sandbox-kit:3\n# The probe's own comment.\nschemaVersion: \"3\"\n\
                 kind: mixin\ndisplayName: {kit}\ndescription: A probe.\ncapabilities:\n{volume}\
                 \x20 - type: com.docker.sandbox/lifecycle@1\n    config:\n      startup:\n\
                 \x20       - command: [\"sh\", \"/x/probe/hook.sh\"]\n          user: \"0\"\n"
            ),
        )
        .unwrap();
        fs::write(dir.join("files").join("probe").join("hook.sh"), "exit 0\n").unwrap();
        dir
    }

    #[test]
    fn only_a_kit_that_keeps_a_volume_on_disk_moves() {
        let disk = fixture("moves", "probe-disk", true);
        let plain = fixture("moves", "probe-plain", false);
        let gone = disk.with_file_name("probe-gone");
        assert_eq!(target(&disk), kits_dir().join("probe-disk"));
        assert_eq!(target(&plain), plain);
        assert_eq!(target(&gone), gone);
        assert_eq!(
            targets(&[plain.clone(), disk.clone()]),
            vec![plain.clone(), kits_dir().join("probe-disk")]
        );
    }

    #[test]
    fn a_retry_builds_its_argv_from_the_copies_and_writes_them_first() {
        let disk = fixture("retry", "probe-retry", true);
        let plain = fixture("retry", "probe-retry-plain", false);
        assert!(retry(std::slice::from_ref(&plain), |_| unreachable!()).is_none());
        let copy = kits_dir().join("probe-retry");
        let _ = fs::remove_dir_all(&copy);
        let dirs = [plain.clone(), disk.clone()];
        let retry = retry(&dirs, |to| {
            to.iter().map(|p| p.display().to_string()).collect()
        })
        .expect("a kit moves");
        assert_eq!(retry.when, sbx::LEGACY_STORAGE);
        assert_eq!(
            retry.argv,
            [plain.display().to_string(), copy.display().to_string()]
        );
        assert!(!copy.exists(), "nothing is written before the retry runs");
        (retry.prepare.expect("it writes the copies"))().unwrap();
        assert!(kits::descriptor_path(&copy).is_file());
    }

    #[test]
    fn a_copy_stays_where_it_is() {
        let disk = fixture("stays", "probe-stays", true);
        let copy = copies(std::slice::from_ref(&disk)).unwrap().remove(0);
        assert!(is_copy(&copy));
        assert_eq!(target(&copy), copy);
        assert!(!is_copy(&disk));
    }

    #[test]
    fn a_copy_is_its_kit_byte_for_byte() {
        let disk = fixture("bytes", "probe-bytes", true);
        let plain = fixture("bytes", "probe-bytes-plain", false);
        let out = copies(&[plain.clone(), disk.clone()]).unwrap();
        assert_eq!(out, vec![plain, kits_dir().join("probe-bytes")]);
        for rel in ["probe-bytes.yaml", "files/probe/hook.sh"] {
            assert_eq!(
                fs::read(out[1].join(rel)).unwrap(),
                fs::read(disk.join(rel)).unwrap(),
                "{rel}"
            );
        }
        fs::remove_file(disk.join("files").join("probe").join("hook.sh")).unwrap();
        let out = copies(std::slice::from_ref(&disk)).unwrap();
        assert!(!out[0].join("files").join("probe").join("hook.sh").exists());
    }
}
