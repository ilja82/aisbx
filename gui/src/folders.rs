//! The host folders screen (`F`): the folders every sandbox mounts beside its workspace, each
//! with its access and purpose, and the fields that add a folder or change one. Browse… opens
//! core's folder picker for the folder field. A git folder also has Sync. Core keeps the list
//! and saves it.
//!
//! One sandbox's folders screen (`f`) is here too: the folders it mounts beside its workspace,
//! a field to add one, and Apply, which saves the list and offers the rebuild that mounts it.

use aisbx_core::app::{
    App, FoldersRow, Hit, SandboxFoldersRow, Screen, FOLDERS_NOTE, SANDBOX_FOLDERS_NOTE, SET_HERE,
};
use aisbx_core::folders::Access;
use aisbx_core::input::{KeyCode, KeyEvent};
use aisbx_core::model;
use eframe::egui;

use crate::controls::{self, Input, Mark};
use crate::form::{self, Look, Rows};
use crate::page::{self, Item, State};
use crate::{theme, wizard};

/// The widest an input box is drawn, as on the wizard.
const FIELD: f32 = 520.0;

/// A folder's buttons and the key each one sends: `↵` puts it in the fields, `d` drops it.
const ROW_ACTIONS: [(&str, KeyCode, Look); 2] = [
    ("Edit", KeyCode::Enter, Look::Plain),
    ("Delete", KeyCode::Char('d'), Look::Danger),
];

/// A git folder's buttons: `s` syncs it, then those of every folder.
const GIT_ROW_ACTIONS: [(&str, KeyCode, Look); 3] = [
    ("Sync", KeyCode::Char('s'), Look::Plain),
    ROW_ACTIONS[0],
    ROW_ACTIONS[1],
];

fn row_actions(f: &aisbx_core::folders::Entry) -> &'static [(&'static str, KeyCode, Look)] {
    match f.source.is_local() {
        true => &ROW_ACTIONS,
        false => &GIT_ROW_ACTIONS,
    }
}

/// An action list as an item draws it: label and look.
fn labels(actions: &[(&'static str, KeyCode, Look)]) -> Vec<(&'static str, Look)> {
    actions.iter().map(|(l, _, k)| (*l, *k)).collect()
}

pub fn show(ui: &mut egui::Ui, app: &mut App) {
    let Screen::Folders(folders) = &app.screen else {
        return;
    };
    let rows = folders.rows();
    let focus = folders.focus.min(rows.len() - 1);
    let focused = rows[focus];
    let mut list = Rows::new(ui, "folders", focus);
    let index = |row: FoldersRow| form::index_of(&rows, row);
    let dark = ui.visuals().dark_mode;
    let mut picked = None;
    let mut action = None;
    let mut access = None;
    let mut switched = None;
    let mut key = None;

    // Save says what it does: the fields add a folder, or change the one being edited.
    let save = match folders.editing {
        Some(_) => "Save changes",
        None => "Add folder",
    };
    page::bar(ui, "folders", |ui| {
        list.buttons(
            ui,
            &[
                (save, index(FoldersRow::Save), false),
                ("Close", index(FoldersRow::Close), false),
            ],
        );
    });
    page::body(ui, "folders", "Host folders", FOLDERS_NOTE, |ui| {
        let weak = ui.visuals().weak_text_color();
        if let Some(error) = &folders.error {
            page::paragraph(ui, error, theme::danger(dark));
        }
        page::heading(ui, "Folders", "");
        if folders.folders.is_empty() {
            page::paragraph(ui, "None yet.", weak);
        } else {
            let widest = match folders.folders.iter().any(|f| !f.source.is_local()) {
                true => labels(&GIT_ROW_ACTIONS),
                false => labels(&ROW_ACTIONS),
            };
            let reserve = page::actions_width(ui, &widest);
            page::group(ui, |ui| {
                for (n, f) in folders.folders.iter().enumerate() {
                    // The folders are the screen's first rows.
                    let i = n;
                    // A path, as the field below takes it: in the code face.
                    let title = format!("`{}`", model::tilde(&f.path));
                    let actions = row_actions(f);
                    let shown = labels(actions);
                    let access = wizard::sentence(f.access.label());
                    let item = Item {
                        title: &title,
                        mark: None,
                        meta: &f.purpose,
                        state: Some(State {
                            text: match (f.source.is_local(), app.folder_syncing(&f.path)) {
                                (true, _) => access,
                                (false, false) => format!("{access} · git"),
                                (false, true) => format!("{access} · git, syncing…"),
                            },
                            color: access_color(f.access, ui.visuals()),
                            value: false,
                        }),
                        actions: &shown,
                        switch: Some(f.enabled),
                        reserve,
                        selected: list.is_focused(i),
                        rule: n > 0,
                    };
                    let got = page::item(ui, item, list.follows(i), |_| {});
                    if got.switch {
                        switched = Some(i);
                    }
                    if got.item {
                        picked = Some(i);
                    }
                    if let Some(a) = got.action {
                        action = Some((i, actions[a].1));
                    }
                }
            });
        }
        if !folders.companion.is_empty() {
            page::heading(ui, aisbx_core::folders::COMPANION_FILE, "");
            page::group(ui, |ui| {
                for (n, f) in folders.companion.iter().enumerate() {
                    let i = index(FoldersRow::Companion(n)).unwrap_or(0);
                    let title = format!("`{}`", model::tilde(&f.path));
                    let decision = folders.companion_kept.get(f);
                    let item = Item {
                        title: &title,
                        mark: None,
                        meta: "",
                        state: Some(State {
                            text: wizard::sentence(&aisbx_core::companion_ui::detail(f, decision)),
                            color: access_color(f.access, ui.visuals()),
                            value: false,
                        }),
                        actions: &[],
                        switch: Some(
                            decision == Some(aisbx_core::companion_approvals::Decision::Approved),
                        ),
                        reserve: 0.0,
                        selected: list.is_focused(i),
                        rule: n > 0,
                    };
                    let got = page::item(ui, item, list.follows(i), |_| {});
                    if got.switch {
                        switched = Some(i);
                    }
                    if got.item {
                        picked = Some(i);
                    }
                }
            });
        }
        let heading = match folders.editing {
            Some(_) => "Change the folder",
            None => "Add a folder",
        };
        page::heading_with(ui, heading, "", |ui| {
            if folders.editing.is_some() {
                ui.add_space(8.0);
                let new = egui::Button::new("Add a new one instead").sense(egui::Sense::CLICK);
                if ui.add(new).clicked() {
                    key = Some(KeyCode::Char('n'));
                }
            }
        });
        let width = ui.available_width().min(FIELD);
        let mut fields = vec![
            (
                FoldersRow::Path,
                "Folder",
                &folders.path,
                "/path/to/folder or ~/folder",
            ),
            (
                FoldersRow::Purpose,
                "Purpose",
                &folders.purpose,
                "what the agent finds there",
            ),
        ];
        if folders.editing_git().is_some() {
            fields.push((
                FoldersRow::SyncEvery,
                "Sync every",
                &folders.sync_every,
                "minutes, 1 to 1440; empty: off",
            ));
        }
        for (row, label, input, placeholder) in fields {
            let gloss = folders.help(row).text;
            let response = controls::labelled(ui, label, &gloss, None, |ui| {
                let field = Input {
                    label,
                    input,
                    masked: false,
                    placeholder,
                    focused: focused == row,
                    problem: false,
                    monospace: row == FoldersRow::Path,
                    suggested: false,
                };
                controls::input_box(ui, field, width)
            });
            list.take(&response, index(row));
            if row == FoldersRow::Path {
                ui.add_space(4.0);
                list.button(ui, "Browse…", index(FoldersRow::Browse), Look::Plain)
                    .on_hover_text(folders.help(FoldersRow::Browse).text);
                let at = rows
                    .iter()
                    .position(|r| *r == FoldersRow::Access)
                    .unwrap_or(0);
                ui.add_space(4.0);
                ui.label(theme::strong(egui::RichText::new("Access").size(13.5)));
                // Side by side: two answers to one question.
                let half = (width - ui.spacing().item_spacing.x) / 2.0;
                ui.horizontal_top(|ui| {
                    for value in Access::ALL {
                        let item = controls::Item {
                            mark: Mark::Radio,
                            title: &wizard::sentence(value.label()),
                            detail: value.meaning(),
                            badges: Vec::new(),
                            color: theme::accent(dark),
                            checked: folders.access == value,
                            enabled: true,
                            focused: focused == FoldersRow::Access && folders.access == value,
                        };
                        if controls::check_item(ui, item, half).clicked() {
                            access = Some((at, value));
                        }
                    }
                });
            }
        }
    });
    if let Some(i) = switched {
        app.click(Hit::FormFocus(i));
        app.on_key(KeyEvent::from(KeyCode::Char(' ')));
    } else if let Some((i, code)) = action {
        app.click(Hit::FormFocus(i));
        app.on_key(KeyEvent::from(code));
    } else if let Some(i) = picked {
        app.click(Hit::FormFocus(i));
    } else if let Some((at, value)) = access {
        app.click(Hit::FormFocus(at));
        let current = matches!(&app.screen, Screen::Folders(f) if f.access == value);
        if !current {
            app.on_key(KeyEvent::from(KeyCode::Char(' ')));
        }
    } else if let Some(hit) = list.clicked {
        app.click(hit);
    } else if let Some(code) = key {
        // Off the text fields first, or the key is typed into the one the cursor is on.
        app.click(Hit::FormFocus(index(FoldersRow::Save).unwrap_or(0)));
        app.on_key(KeyEvent::from(code));
    }
}

/// A sandbox folder's buttons and the key each one sends: space switches its access, `d` drops
/// it.
const SANDBOX_ROW_ACTIONS: [(&str, KeyCode, Look); 2] = [
    ("Switch access", KeyCode::Char(' '), Look::Plain),
    ("Drop", KeyCode::Char('d'), Look::Danger),
];

pub fn show_sandbox(ui: &mut egui::Ui, app: &mut App) {
    let Screen::SandboxFolders(form) = &app.screen else {
        return;
    };
    let rows = form.rows();
    let focus = form.focus.min(rows.len() - 1);
    let focused = rows[focus];
    let mut list = Rows::new(ui, "sandbox-folders", focus);
    let index = |row: SandboxFoldersRow| form::index_of(&rows, row);
    let dark = ui.visuals().dark_mode;
    let mut picked = None;
    let mut action = None;
    let mut access = None;
    let mut switched = None;
    let label = (app.sandboxes.iter())
        .find(|s| s.name == form.sandbox)
        .map_or(form.sandbox.clone(), |s| s.label.clone());

    page::bar(ui, "sandbox-folders", |ui| {
        list.buttons(
            ui,
            &[
                ("Apply", index(SandboxFoldersRow::Apply), false),
                ("Close", index(SandboxFoldersRow::Close), false),
            ],
        );
    });
    let title = format!("Folders of {label}");
    page::body(ui, "sandbox-folders", &title, SANDBOX_FOLDERS_NOTE, |ui| {
        let weak = ui.visuals().weak_text_color();
        page::heading(ui, "Folders", "");
        if form.folders.is_empty() {
            page::paragraph(ui, "None yet.", weak);
        } else {
            let labels: Vec<(&str, Look)> = (SANDBOX_ROW_ACTIONS.iter())
                .map(|(l, _, k)| (*l, *k))
                .collect();
            let reserve = page::actions_width(ui, &labels);
            page::group(ui, |ui| {
                for i in 0..form.folders.len() {
                    let Some((path, folder_access)) = form.shown(i) else {
                        continue;
                    };
                    let title = format!("`{path}`");
                    let new = !form.original.contains(&form.folders[i]);
                    let item = Item {
                        title: &title,
                        mark: None,
                        meta: if new { "new" } else { "" },
                        state: Some(State {
                            text: wizard::sentence(folder_access.label()),
                            color: access_color(folder_access, ui.visuals()),
                            value: false,
                        }),
                        actions: &labels,
                        switch: None,
                        reserve,
                        selected: list.is_focused(i),
                        rule: i > 0,
                    };
                    let got = page::item(ui, item, list.follows(i), |_| {});
                    if got.item {
                        picked = Some(i);
                    }
                    if let Some(a) = got.action {
                        action = Some((i, SANDBOX_ROW_ACTIONS[a].1));
                    }
                }
            });
        }
        if !form.host.is_empty() {
            page::heading(ui, "Host folders", "");
            let first = form.folders.len();
            page::group(ui, |ui| {
                for (n, e) in form.host.iter().enumerate() {
                    let i = first + n;
                    let title = format!("`{}`", model::tilde(&e.path));
                    let item = Item {
                        title: &title,
                        mark: None,
                        meta: if form.host_own(n) { SET_HERE } else { "" },
                        state: Some(State {
                            text: wizard::sentence(e.access.label()),
                            color: access_color(e.access, ui.visuals()),
                            value: false,
                        }),
                        actions: &[],
                        switch: Some(form.host_on(n)),
                        reserve: 0.0,
                        selected: list.is_focused(i),
                        rule: n > 0,
                    };
                    let got = page::item(ui, item, list.follows(i), |_| {});
                    if got.switch {
                        switched = Some(i);
                    } else if got.item {
                        picked = Some(i);
                    }
                }
            });
        }
        if form.changed() {
            page::paragraph(ui, "Apply rebuilds the sandbox with this list.", weak);
        }
        page::heading(ui, "Add a folder", "");
        let width = ui.available_width().min(FIELD);
        let row = SandboxFoldersRow::Path;
        let gloss = form.help(row).text;
        let response = controls::labelled(ui, "Folder", &gloss, None, |ui| {
            let field = Input {
                label: "Folder",
                input: &form.path,
                masked: false,
                placeholder: "/path/to/folder or ~/folder",
                focused: focused == row,
                problem: false,
                monospace: true,
                suggested: false,
            };
            controls::input_box(ui, field, width)
        });
        list.take(&response, index(row));
        ui.add_space(4.0);
        list.button(ui, "Browse…", index(SandboxFoldersRow::Browse), Look::Plain)
            .on_hover_text(form.help(SandboxFoldersRow::Browse).text);
        let at = index(SandboxFoldersRow::Access).unwrap_or(0);
        ui.add_space(4.0);
        ui.label(theme::strong(egui::RichText::new("Access").size(13.5)));
        let half = (width - ui.spacing().item_spacing.x) / 2.0;
        ui.horizontal_top(|ui| {
            for value in Access::ALL {
                let item = controls::Item {
                    mark: Mark::Radio,
                    title: &wizard::sentence(value.label()),
                    detail: value.meaning(),
                    badges: Vec::new(),
                    color: theme::accent(dark),
                    checked: form.access == value,
                    enabled: true,
                    focused: focused == SandboxFoldersRow::Access && form.access == value,
                };
                if controls::check_item(ui, item, half).clicked() {
                    access = Some((at, value));
                }
            }
        });
        ui.add_space(4.0);
        list.button(ui, "Add folder", index(SandboxFoldersRow::Add), Look::Plain)
            .on_hover_text(form.help(SandboxFoldersRow::Add).text);
    });
    if let Some(i) = switched {
        app.click(Hit::FormFocus(i));
        app.on_key(KeyEvent::from(KeyCode::Char(' ')));
    } else if let Some((i, code)) = action {
        app.click(Hit::FormFocus(i));
        app.on_key(KeyEvent::from(code));
    } else if let Some(i) = picked {
        app.click(Hit::FormFocus(i));
    } else if let Some((at, value)) = access {
        app.click(Hit::FormFocus(at));
        let current = matches!(&app.screen, Screen::SandboxFolders(f) if f.access == value);
        if !current {
            app.on_key(KeyEvent::from(KeyCode::Char(' ')));
        }
    } else if let Some(hit) = list.clicked {
        app.click(hit);
    }
}

/// How a folder's access reads in the list: read-write, where the agent can delete, in the
/// warning colour; read-only muted.
fn access_color(access: Access, visuals: &egui::Visuals) -> egui::Color32 {
    match access {
        Access::Read => visuals.weak_text_color(),
        Access::Write => theme::warn(visuals.dark_mode),
    }
}
