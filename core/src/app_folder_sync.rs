use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, SystemTime};

use super::{App, FoldersForm, Screen};
use crate::folders::{self, Entry};
use crate::git_folders::{self, Synced};
use crate::model;

/// The outcome of one git folder's sync, sent from its thread.
type Outcome = Result<Synced, String>;

/// A git folder's sync running off the UI thread; `timed` when the interval started it.
pub(super) struct Running {
    path: PathBuf,
    timed: bool,
    rx: Receiver<Outcome>,
}

/// How often the timer reads the host's list again.
const REREAD: Duration = Duration::from_secs(30);

/// The interval timer of the git folders: the list as last read, when, and this run's last timed
/// try per folder. Nothing of it is written to disk.
#[derive(Default)]
pub(super) struct Timer {
    read: Option<SystemTime>,
    tried: HashMap<PathBuf, SystemTime>,
}

impl FoldersForm {
    /// The git folder the fields change, if they change one.
    pub fn editing_git(&self) -> Option<&Entry> {
        let entry = self.folders.get(self.editing?)?;
        (!entry.source.is_local()).then_some(entry)
    }
}

impl App {
    /// Start a sync of the git folder at `i` on the host folders screen, off the UI thread.
    pub fn sync_folder(&mut self, i: usize) {
        let Screen::Folders(form) = &self.screen else {
            return;
        };
        let Some(entry) = form.folders.get(i).cloned() else {
            return;
        };
        let shown = model::tilde(&entry.path);
        if entry.source.is_local() {
            return self.set_info(format!(
                "{shown} is a local folder; only a git folder syncs"
            ));
        }
        if self.folder_syncing(&entry.path) {
            return self.set_error(format!("{shown} is syncing already; wait until it ends"));
        }
        self.start_folder_sync(entry, false);
        self.set_info(format!("syncing {shown}…"));
    }

    fn start_folder_sync(&mut self, entry: Entry, timed: bool) {
        let (tx, rx) = channel();
        let env = crate::skill_repos::Env::from_host();
        let path = entry.path.clone();
        let writers = self.git_writers(&path);
        if writers.is_empty() {
            std::thread::spawn(move || {
                let _ = tx.send(git_folders::sync(&entry, &env));
            });
        } else {
            let _ = tx.send(Err(format!(
                "the running sandbox {} can write its .git folder; stop it, or mount the folder \
                 read-only, then sync again",
                writers.join(", ")
            )));
        }
        self.folder_syncs.push(Running { path, timed, rx });
    }

    /// The running sandboxes, as the list last read them, that can write the `.git` of the
    /// checkout at `checkout` ([`git_folders::git_writable`]).
    fn git_writers(&self, checkout: &Path) -> Vec<String> {
        (self.sandboxes.iter())
            .filter(|sb| sb.running)
            .filter(|sb| {
                git_folders::git_writable(checkout, &sb.workspace, &sb.rw_mounts, &sb.ro_mounts)
            })
            .map(|sb| sb.name.clone())
            .collect()
    }

    /// Whether a sync of the folder at `path` is running.
    pub fn folder_syncing(&self, path: &Path) -> bool {
        self.folder_syncs.iter().any(|s| s.path == path)
    }

    /// Start the sync of each git folder whose interval is due at `now`; the list is read again
    /// at most every [`REREAD`].
    pub(super) fn timed_folder_syncs(&mut self, now: SystemTime) {
        let read = self.folder_timer.read;
        if read.is_some_and(|at| now >= at && now < at + REREAD) {
            return;
        }
        self.folder_timer.read = Some(now);
        let Ok(config) = folders::load(&folders::config_path(&self.mounts_state)) else {
            return;
        };
        for entry in config.folders {
            let every = entry.source.sync_minutes();
            if every.is_none() || self.folder_syncing(&entry.path) {
                continue;
            }
            let tried = self.folder_timer.tried.get(&entry.path).copied();
            if git_folders::due(every, git_folders::last_fetch(&entry.path), tried, now) {
                self.folder_timer.tried.insert(entry.path.clone(), now);
                self.start_folder_sync(entry, true);
            }
        }
    }

    pub(super) fn poll_folder_syncs(&mut self) {
        let mut done = Vec::new();
        self.folder_syncs.retain(|s| match s.rx.try_recv() {
            Ok(result) => {
                done.push((s.path.clone(), s.timed, result));
                false
            }
            Err(TryRecvError::Disconnected) => {
                done.push((s.path.clone(), s.timed, Err("the sync stopped".into())));
                false
            }
            Err(TryRecvError::Empty) => true,
        });
        for (path, timed, result) in done {
            let shown = model::tilde(&path);
            match result {
                Ok(Synced::Updated { to, .. }) => {
                    self.set_info(format!("{shown} updated to {}", git_folders::short(&to)))
                }
                Ok(Synced::UpToDate(_)) if timed => {}
                Ok(Synced::UpToDate(at)) => self.set_info(format!(
                    "{shown} is already up to date ({})",
                    git_folders::short(&at)
                )),
                Err(e) => self.set_error(format!(
                    "{shown} did not sync: {e}; the checkout is left as it is"
                )),
            }
        }
    }
}
