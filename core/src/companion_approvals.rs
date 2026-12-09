//! The user's decision for each folder a workspace's `companion.json` names: approved (mounted)
//! or declined (left out), kept in `state_dir()/companion-approvals.json` per `companion.json`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::folders::CompanionFolder;

pub const FILE: &str = "companion-approvals.json";
const VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Approved,
    Declined,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Approved => "approved",
            Decision::Declined => "declined",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approvals {
    pub version: u32,
    #[serde(default)]
    pub companions: BTreeMap<String, BTreeMap<String, Decision>>,
}

impl Default for Approvals {
    fn default() -> Self {
        Approvals {
            version: VERSION,
            companions: BTreeMap::new(),
        }
    }
}

impl Approvals {
    pub fn get(&self, folder: &CompanionFolder) -> Option<Decision> {
        (self.companions.get(&folder.companion.display().to_string()))
            .and_then(|m| m.get(&folder.key()))
            .copied()
    }

    pub fn set(&mut self, folder: &CompanionFolder, decision: Decision) {
        (self.companions)
            .entry(folder.companion.display().to_string())
            .or_default()
            .insert(folder.key(), decision);
    }
}

pub fn path(state: &Path) -> PathBuf {
    state.join(FILE)
}

/// A missing file holds no decision; a file that does not parse or has another `version` is an
/// error naming the file, so the next save cannot write over it.
pub fn load(path: &Path) -> Result<Approvals> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Approvals::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let approvals: Approvals = serde_json::from_str(&text).with_context(|| {
        format!(
            "{} does not parse; fix or remove it (it is left as it is)",
            path.display()
        )
    })?;
    if approvals.version != VERSION {
        bail!(
            "{} has version {}, this aisbx reads version {VERSION}; it is left as it is",
            path.display(),
            approvals.version
        );
    }
    Ok(approvals)
}

/// Change the decisions under an exclusive lock on `<path>.lock`: load, apply `f`, then write
/// through a temp file and a rename.
pub fn update<T>(path: &Path, f: impl FnOnce(&mut Approvals) -> T) -> Result<T> {
    let dir = path
        .parent()
        .context("the approvals path has no parent directory")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let _lock = crate::skill_repos::lock_file(&path.with_extension("json.lock"))?;
    let mut approvals = load(path)?;
    let out = f(&mut approvals);
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_extension(format!(
        "json.tmp-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let text = serde_json::to_string_pretty(&approvals)? + "\n";
    fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(out)
}

/// [`crate::folders::plan`] with the decisions in the state folder `state`, after
/// [`crate::compat::companion_preapproval_record`] for the folders a sandbox of the workspace
/// mounts already (`mounted`); with the warning that records, to show once.
pub fn plan_in(
    state: &Path,
    workspace: &Path,
    host: &[crate::folders::Entry],
    home: Option<&Path>,
    mounted: &[(PathBuf, crate::folders::Access)],
) -> (crate::folders::Plan, Option<String>) {
    let file = path(state);
    let (approvals, problem) = match load(&file) {
        Ok(a) => (a, None),
        Err(e) => (Approvals::default(), Some(format!("{e:#}"))),
    };
    let mut plan = crate::folders::plan(workspace, host, home, &approvals);
    let mut warned = None;
    if problem.is_none() && !plan.undecided.is_empty() && !mounted.is_empty() {
        match crate::compat::companion_preapproval_record(&file, &plan, mounted) {
            Ok(Some(w)) => {
                let again = load(&file).unwrap_or(approvals);
                plan = crate::folders::plan(workspace, host, home, &again);
                warned = Some(w);
            }
            Ok(None) => {}
            Err(e) => plan.notes.push(format!("{e:#}")),
        }
    }
    plan.notes.extend(problem);
    (plan, warned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Access;

    fn folder(companion: &Path, entry: &str, access: Access) -> CompanionFolder {
        CompanionFolder {
            companion: companion.to_path_buf(),
            entry: entry.into(),
            path: PathBuf::from(entry),
            access,
            public: false,
        }
    }

    #[test]
    fn decisions_survive_a_reload_and_a_changed_entry_asks_again() {
        let dir = crate::testkit::scratch("companion-approvals");
        let file = path(&dir);
        assert_eq!(load(&file).unwrap(), Approvals::default());
        let c = dir.join("ws/companion.json");
        let kb = folder(&c, "../kb", Access::Read);
        update(&file, |a| a.set(&kb, Decision::Approved)).unwrap();
        let back = load(&file).unwrap();
        assert_eq!(back.get(&kb), Some(Decision::Approved));
        assert_eq!(back.get(&folder(&c, "../kb", Access::Write)), None);
        assert_eq!(back.get(&folder(&c, "../other", Access::Read)), None);
        assert_eq!(
            back.get(&folder(
                &dir.join("x/companion.json"),
                "../kb",
                Access::Read
            )),
            None
        );
        update(&file, |a| a.set(&kb, Decision::Declined)).unwrap();
        assert_eq!(load(&file).unwrap().get(&kb), Some(Decision::Declined));
        fs::write(&file, "{").unwrap();
        assert!(load(&file).is_err());
        assert!(update(&file, |_| ()).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{");
        fs::remove_dir_all(&dir).unwrap();
    }
}
