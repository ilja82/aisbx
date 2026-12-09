//! The dashboard's approve and decline of the folders a workspace's `companion.json` names: the
//! create wizard's rows and the rows of the host folders screen (`F`).

use std::path::Path;

use anyhow::Result;

use crate::app::CreateForm;
use crate::companion_approvals::{self as approvals, Approvals, Decision};
use crate::folders::CompanionFolder;

/// What a row says of a folder's decision.
pub fn word(decision: Option<Decision>) -> &'static str {
    decision.map_or("undecided", Decision::as_str)
}

/// Space, ↵ and a click: approve an undecided or declined folder, decline an approved one.
pub fn next(decision: Option<Decision>) -> Decision {
    match decision {
        Some(Decision::Approved) => Decision::Declined,
        _ => Decision::Approved,
    }
}

/// A row's detail: the access and the decision.
pub fn detail(folder: &CompanionFolder, decision: Option<Decision>) -> String {
    format!("{} · {}", folder.access.label(), word(decision))
}

/// Record `picks` in the state folder `state`.
pub fn save(state: &Path, picks: &[(CompanionFolder, Decision)]) -> Result<()> {
    if picks.is_empty() {
        return Ok(());
    }
    approvals::update(&approvals::path(state), |a| {
        for (f, d) in picks {
            a.set(f, *d);
        }
    })
}

/// The folders of `workspace`'s `companion.json` and the decisions in `state`, for the `F` screen.
pub fn listed(state: &Path, workspace: &Path) -> (Vec<CompanionFolder>, Approvals) {
    let folders = crate::folders::companion_folders(workspace)
        .ok()
        .flatten()
        .unwrap_or_default();
    let kept = approvals::load(&approvals::path(state)).unwrap_or_default();
    (folders, kept)
}

/// What the `F` screen says of `companion.json` folder `i`.
pub fn folders_help(form: &crate::app::FoldersForm, i: usize) -> crate::create::Help {
    let Some(f) = form.companion.get(i) else {
        return crate::create::Help::new("", "");
    };
    let path = crate::model::tilde(&f.path);
    crate::create::Help::new(
        path.clone(),
        format!(
            "{} names {path}, {}; it is {}. Space approves or declines it for every sandbox of \
             this project, from its next create or rebuild. No sandbox is made or rebuilt while \
             a folder is undecided.",
            crate::folders::COMPANION_FILE,
            f.access.label(),
            word(form.companion_kept.get(f))
        ),
    )
}

impl crate::app::App {
    /// Space and ↵ on a `companion.json` folder of the `F` screen: decide it the other way, now.
    pub(crate) fn cycle_folders_companion(&mut self, i: usize) {
        let crate::app::Screen::Folders(form) = &mut self.screen else {
            return;
        };
        let Some(folder) = form.companion.get(i).cloned() else {
            return;
        };
        let decision = next(form.companion_kept.get(&folder));
        match save(&self.mounts_state, &[(folder.clone(), decision)]) {
            Ok(()) => {
                form.companion_kept.set(&folder, decision);
                let path = crate::model::tilde(&folder.path);
                self.set_info(format!(
                    "{path} {} — from the next create or rebuild",
                    decision.as_str()
                ));
            }
            Err(e) => self.set_error(format!("{e:#}")),
        }
    }
}

impl CreateForm {
    /// The decision for `companion.json` folder `i`, as the form has it.
    pub fn companion_decision(&self, i: usize) -> Option<Decision> {
        let ws = &self.workspace;
        (ws.companion_listed.get(i)).and_then(|f| ws.companion_approvals.get(f))
    }

    /// Space, ↵ and a click on a `companion.json` folder's row: decide it the other way, kept
    /// from the create on, and plan the folders again.
    pub(crate) fn cycle_companion_folder(&mut self, i: usize) {
        let Some(folder) = self.workspace.companion_listed.get(i).cloned() else {
            return;
        };
        let decision = next(self.companion_decision(i));
        self.workspace.companion_approvals.set(&folder, decision);
        let picked = &mut self.workspace.companion_picked;
        picked.retain(|(f, _)| f.key() != folder.key() || f.companion != folder.companion);
        picked.push((folder, decision));
        self.replan_folders();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_cycles_approve_and_decline() {
        assert_eq!(next(None), Decision::Approved);
        assert_eq!(next(Some(Decision::Approved)), Decision::Declined);
        assert_eq!(next(Some(Decision::Declined)), Decision::Approved);
        assert_eq!(word(None), "undecided");
    }
}
