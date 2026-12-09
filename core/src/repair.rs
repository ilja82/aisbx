use crate::state::{self, Registry};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Area {
    Preferences,
    Connections,
    Tokens,
    ModelKits,
    SandboxRecords,
    Full,
}
pub const ORDER: [Area; 6] = [
    Area::Preferences,
    Area::Connections,
    Area::Tokens,
    Area::ModelKits,
    Area::SandboxRecords,
    Area::Full,
];
impl Area {
    pub fn label(self) -> &'static str {
        match self {
            Self::Preferences => "Preferences",
            Self::Connections => "Connections",
            Self::Tokens => "Tokens",
            Self::ModelKits => "Model kits",
            Self::SandboxRecords => "Sandbox records",
            Self::Full => "Full reset",
        }
    }
    fn slug(self) -> &'static str {
        match self {
            Self::Preferences => "preferences",
            Self::Connections => "connections",
            Self::Tokens => "tokens",
            Self::ModelKits => "models",
            Self::SandboxRecords => "sandbox-records",
            Self::Full => "full",
        }
    }
    fn folder(self) -> Option<&'static str> {
        match self {
            Self::Connections => Some("litellm"),
            Self::Tokens => Some("tokens"),
            Self::ModelKits => Some("models"),
            _ => None,
        }
    }
    pub fn effect(self) -> &'static str {
        match self {
            Self::Preferences => "Reset saved choices; the next create uses defaults. An unreadable registry is backed up only; Sandbox records repairs it later.",
            Self::Connections => "Remove saved connections and their source kits; creates and rebuilds need the connections restored.",
            Self::Tokens => "Remove named token source kits; rebuilds using them need the backup restored. sbx secrets stay stored.",
            Self::ModelKits => "Remove model source kits; rebuilds lose their model pins until restored.",
            Self::SandboxRecords => "Reset labels, start folders and rebuild facts, including skills mode and extra folders; rebuilds cannot repeat them until restored.",
            Self::Full => "Reset all aisbx saved data, including rebuild facts, source kits, each sandbox's host-folder and store-skill switches, and the tracked skill repositories. Restore the backup before rebuilding existing sandboxes: until then a start from aisbx links no store skill into them.",
        }
    }
    pub fn source(self, dir: &Path) -> PathBuf {
        match self {
            Self::Full => dir.to_path_buf(),
            Self::Preferences | Self::SandboxRecords => dir.join("registry.json"),
            _ => dir.join(self.folder().unwrap()),
        }
    }
}
pub fn next_area(area: Area) -> Option<Area> {
    ORDER
        .iter()
        .position(|a| *a == area)
        .and_then(|i| ORDER.get(i + 1))
        .copied()
}
pub fn detected(reg: &Registry) -> Option<Area> {
    reg.is_unreadable().then_some(Area::SandboxRecords)
}
pub fn registry_notice(reg: &Registry) -> Option<String> {
    reg.read_problem().map(|problem| {
        format!(
            "registry.json unreadable; Settings (T) → Repair… — {}: {problem}",
            reg.path().display()
        )
    })
}
pub fn busy(dir: &Path) -> Option<String> {
    (crate::step::running_steps(&crate::step::slots_dir(dir)) > 0)
        .then(|| "Repair refused: a headless step is running. Wait for it to finish.".into())
}
pub fn backup_root(dir: &Path) -> PathBuf {
    let mut name = dir.file_name().unwrap_or_default().to_os_string();
    name.push("-backups");
    dir.with_file_name(name)
}
fn backup_path(dir: &Path, area: Area, now: u64) -> PathBuf {
    let root = backup_root(dir);
    let stamp = time::OffsetDateTime::from_unix_timestamp(now as i64)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    let name = format!(
        "{}-{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        area.slug(),
        stamp.year(),
        u8::from(stamp.month()),
        stamp.day(),
        stamp.hour(),
        stamp.minute(),
        stamp.second()
    );
    let mut path = root.join(&name);
    let mut suffix = 2;
    while path.symlink_metadata().is_ok() {
        path = root.join(format!("{name}-{suffix}"));
        suffix += 1;
    }
    path
}
fn no_link(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(meta) if meta.file_type().is_symlink() => {
            bail!("Refusing symbolic link: {}", path.display())
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
#[derive(Serialize, Deserialize)]
struct Manifest {
    area: Area,
    created: u64,
    format: u8,
}
pub fn run_step(dir: &Path, area: Area, now: u64) -> Result<PathBuf> {
    run_planned(dir, area, now, &backup_path(dir, area, now))
}
fn run_planned(dir: &Path, area: Area, now: u64, backup: &Path) -> Result<PathBuf> {
    if let Some(reason) = busy(dir) {
        bail!(reason);
    }
    no_link(dir)?;
    no_link(&backup_root(dir))?;
    let source = area.source(dir);
    no_link(&source)?;
    fs::create_dir_all(backup_root(dir))
        .context("Could not create backup location; nothing reset")?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(backup)
        .context("Could not reserve backup folder; nothing reset")?;
    fs::write(
        backup.join("repair.json"),
        serde_json::to_vec(&Manifest {
            area,
            created: now,
            format: 1,
        })?,
    )
    .context("Could not write backup manifest; nothing reset")?;
    if matches!(area, Area::Preferences | Area::SandboxRecords) {
        if source.exists() {
            fs::copy(&source, backup.join("registry.json"))
                .context("Could not back up registry; nothing reset")?;
            let mut registry = Registry::in_dir(dir);
            if area == Area::Preferences && registry.is_unreadable() {
                return Ok(backup.into());
            }
            if area == Area::Preferences {
                registry.clear_ui();
            } else {
                registry.clear_sandboxes();
            }
            registry
                .save()
                .context("Registry reset failed; the backup is preserved")?;
        }
    } else if source.exists() {
        let registry = (area == Area::Full).then(|| Registry::in_dir(dir));
        let target = backup.join(area.folder().unwrap_or("state"));
        fs::rename(&source, &target).context("Could not move data into backup; nothing reset")?;
        if let Some(old) = registry.filter(Registry::was_on_disk) {
            Registry::in_dir(dir)
                .keep_clipboard(old.clipboard_keys())
                .context("The state was reset, but the clipboard bookkeeping was not kept")?;
        }
        if area == Area::Full {
            keep_staged_copies(dir, &target).context(
                "The state was reset, but the staged gradle.properties copy was not kept",
            )?;
        }
    }
    Ok(backup.into())
}

/// Move the staged host files ([`crate::model::GRADLE_PROPERTIES_STAGE_DIR`]) back from a Full
/// reset's backup: existing sandboxes mount that folder, and it holds a copy of the host's own
/// file, no aisbx choice.
fn keep_staged_copies(dir: &Path, moved: &Path) -> Result<()> {
    let staged = moved.join(crate::model::GRADLE_PROPERTIES_STAGE_DIR);
    if !staged.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    fs::rename(&staged, dir.join(crate::model::GRADLE_PROPERTIES_STAGE_DIR))?;
    Ok(())
}
#[derive(Debug, Clone)]
pub struct Backup {
    pub path: PathBuf,
    pub area: Area,
    pub created: u64,
    pub bytes: u64,
}
fn size(path: &Path) -> std::io::Result<u64> {
    let meta = path.symlink_metadata()?;
    if meta.is_file() {
        return Ok(meta.len());
    }
    if !meta.is_dir() {
        return Ok(0);
    }
    fs::read_dir(path)?.try_fold(0, |sum, entry| Ok(sum + size(&entry?.path())?))
}
fn read_backup(dir: &Path, path: &Path) -> Result<Backup> {
    no_link(&backup_root(dir))?;
    no_link(path)?;
    anyhow::ensure!(
        path.parent() == Some(backup_root(dir).as_path()),
        "Not a repair backup"
    );
    no_link(&path.join("repair.json"))?;
    let manifest: Manifest = serde_json::from_slice(&fs::read(path.join("repair.json"))?)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    anyhow::ensure!(
        manifest.format == 1
            && name.starts_with(&format!("{}-", manifest.area.slug()))
            && !name.contains(".."),
        "Not a repair backup"
    );
    Ok(Backup {
        path: path.into(),
        area: manifest.area,
        created: manifest.created,
        bytes: size(path)?,
    })
}
pub fn list_backups(dir: &Path) -> Vec<Backup> {
    if no_link(&backup_root(dir)).is_err() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(backup_root(dir)) else {
        return Vec::new();
    };
    let mut backups: Vec<_> = entries
        .flatten()
        .filter_map(|e| read_backup(dir, &e.path()).ok())
        .collect();
    backups.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.path.cmp(&b.path)));
    backups
}
pub fn delete_backup(dir: &Path, backup: &Path) -> Result<()> {
    read_backup(dir, backup).context("Refusing to delete a folder that is not a repair backup")?;
    fs::remove_dir_all(backup)?;
    Ok(())
}

use crate::{
    app::{App, Confirm, Modal, PendingJob, PostJob, Screen},
    input::{KeyCode, KeyEvent},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Pick,
    Ask,
    Backups,
}
#[derive(Debug, Clone)]
enum Operation {
    Reset { now: u64, backup: PathBuf },
    Delete(PathBuf),
}
#[derive(Debug, Clone)]
pub struct Flow {
    pub area: Area,
    pub stage: Stage,
    pub focus: usize,
    pub broken: bool,
    pub message: String,
    pub backups: Vec<Backup>,
    pending: Option<Operation>,
}
#[derive(Debug, Clone)]
pub struct Row {
    pub label: String,
    pub note: String,
}
impl Flow {
    pub fn pick(reg: &Registry) -> Self {
        let area = detected(reg).unwrap_or(Area::Preferences);
        Self {
            area,
            stage: Stage::Pick,
            focus: ORDER.iter().position(|a| *a == area).unwrap_or(0),
            broken: reg.is_unreadable(),
            message: "Choose one area to repair. Every step backs up its data first. Sandboxes and sbx settings stay as they are.".into(),
            backups: Vec::new(),
            pending: None,
        }
    }
    pub fn title(&self) -> &'static str {
        match self.stage {
            Stage::Pick => "Repair…",
            Stage::Ask => "Does it work now?",
            Stage::Backups => "Backups",
        }
    }
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = match self.stage {
            Stage::Pick => ORDER
                .iter()
                .map(|area| Row {
                    label: format!(
                        "{}{}",
                        area.label(),
                        if self.broken && matches!(area, Area::Preferences | Area::SandboxRecords) {
                            " — broken registry"
                        } else {
                            ""
                        }
                    ),
                    note: area.effect().into(),
                })
                .collect(),
            Stage::Ask => {
                let mut rows = vec![Row {
                    label: "Yes".into(),
                    note: "Finish repair. You can delete its backups from Settings → Backups."
                        .into(),
                }];
                if next_area(self.area).is_some() {
                    rows.push(Row {
                        label: "No – try next step".into(),
                        note: format!(
                            "Ask before repairing {}.",
                            next_area(self.area).unwrap().label()
                        ),
                    });
                }
                rows
            }
            Stage::Backups => self
                .backups
                .iter()
                .flat_map(|b| {
                    let name = b.path.file_name().unwrap_or_default().to_string_lossy();
                    let note = format!(
                        "{} · {} · {} bytes\n{}",
                        b.area.label(),
                        state::format_local(b.created),
                        b.bytes,
                        b.path.display()
                    );
                    [
                        Row {
                            label: format!("Show path: {name}"),
                            note: note.clone(),
                        },
                        Row {
                            label: format!("Delete: {name}"),
                            note,
                        },
                    ]
                })
                .collect(),
        };
        rows.push(Row {
            label: if self.stage == Stage::Ask {
                "Stop"
            } else {
                "Close"
            }
            .into(),
            note: "Return to Settings.".into(),
        });
        rows
    }
}

impl App {
    pub fn repair_flow(&self) -> Option<&Flow> {
        match &self.screen {
            Screen::Settings(form) => form.repair.as_ref(),
            _ => None,
        }
    }
    fn repair_flow_mut(&mut self) -> Option<&mut Flow> {
        match &mut self.screen {
            Screen::Settings(form) => form.repair.as_mut(),
            _ => None,
        }
    }
    pub fn open_repair(&mut self, backups: bool) {
        let mut flow = Flow::pick(&self.registry);
        if backups {
            flow.stage = Stage::Backups;
            flow.backups = list_backups(&self.mounts_state);
            flow.message = format!(
                "Repair backups in {}. Restore by hand; see the dashboard documentation.",
                backup_root(&self.mounts_state).display()
            );
        }
        if let Screen::Settings(form) = &mut self.screen {
            form.focus = flow.focus;
            form.repair = Some(flow);
        }
    }
    fn close_repair(&mut self) {
        if let Screen::Settings(form) = &mut self.screen {
            form.repair = None;
            form.focus = 0;
        }
    }
    pub(crate) fn repair_key(&mut self, key: KeyEvent) {
        let Screen::Settings(form) = &mut self.screen else {
            return;
        };
        let Some(flow) = &form.repair else { return };
        let n = flow.rows().len();
        form.focus = form.focus.min(n - 1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_repair(),
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                form.focus = (form.focus + n - 1) % n
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => form.focus = (form.focus + 1) % n,
            KeyCode::Home => form.focus = 0,
            KeyCode::End => form.focus = n - 1,
            KeyCode::F(5) if flow.stage == Stage::Backups => self.open_repair(true),
            KeyCode::Enter | KeyCode::Char(' ') => self.activate_repair(),
            _ => {}
        }
    }
    fn activate_repair(&mut self) {
        let Screen::Settings(form) = &self.screen else {
            return;
        };
        let Some(flow) = &form.repair else { return };
        let i = form.focus;
        if i + 1 == flow.rows().len() {
            self.close_repair();
            return;
        }
        match flow.stage {
            Stage::Pick => {
                let area = ORDER[i];
                self.ask_repair(area);
            }
            Stage::Ask if i == 0 => {
                self.close_repair();
                self.set_info("Repair finished. Delete backups in Settings → Backups when you no longer need them.");
            }
            Stage::Ask => {
                if let Some(area) = next_area(flow.area) {
                    self.ask_repair(area);
                }
            }
            Stage::Backups => {
                let backup = flow.backups[i / 2].path.clone();
                if i % 2 == 0 {
                    let message = format!("Backup path: {}", backup.display());
                    self.repair_flow_mut().unwrap().message = message;
                } else {
                    self.repair_flow_mut().unwrap().pending =
                        Some(Operation::Delete(backup.clone()));
                    self.repair_confirmation(
                        "Delete repair backup".into(),
                        vec![format!(
                            "Permanently delete only {}? This cannot be undone.",
                            backup.display()
                        )],
                        "Delete",
                    );
                }
            }
        }
    }
    fn ask_repair(&mut self, area: Area) {
        if let Some(reason) = self.repair_busy().or_else(|| busy(&self.mounts_state)) {
            self.set_error(reason);
            return;
        }
        let now = state::now_epoch();
        let backup = backup_path(&self.mounts_state, area, now);
        let flow = self.repair_flow_mut().unwrap();
        flow.area = area;
        flow.stage = Stage::Pick;
        flow.pending = Some(Operation::Reset {
            now,
            backup: backup.clone(),
        });
        if let Screen::Settings(form) = &mut self.screen {
            form.focus = ORDER.iter().position(|a| *a == area).unwrap();
        }
        let body = vec![
            format!("Repair {} at {}?", area.label(), area.source(&self.mounts_state).display()),
            format!("Back up first to {}.", backup.display()),
            area.effect().into(),
            "Existing sandboxes are not removed. No sbx settings, secrets, volumes, installed kits or images are changed.".into(),
        ];
        self.repair_confirmation(format!("Repair {}", area.label()), body, "Repair");
    }
    fn repair_confirmation(&mut self, title: String, body: Vec<String>, label: &str) {
        self.modal = Some(Modal::Confirm(Confirm {
            title: title.clone(),
            body,
            danger: true,
            confirm_label: label.into(),
            yes: false,
            option: None,
            job: PendingJob {
                title,
                steps: Vec::new(),
                post: PostJob::default(),
                fallback: None,
                fallback_hint: None,
            },
        }));
    }
    pub(crate) fn repair_answer(&mut self, yes: bool) -> bool {
        let Some(flow) = self.repair_flow_mut() else {
            return false;
        };
        let Some(operation) = flow.pending.take() else {
            return false;
        };
        let area = flow.area;
        self.modal = None;
        if !yes {
            return true;
        }
        if let Some(reason) = self.repair_busy().or_else(|| busy(&self.mounts_state)) {
            self.set_error(reason);
            return true;
        }
        let result = match operation {
            Operation::Delete(path) => delete_backup(&self.mounts_state, &path).map(|()| {
                self.open_repair(true);
            }),
            Operation::Reset { now, backup } => {
                run_planned(&self.mounts_state, area, now, &backup).map(|path| {
                    self.registry = Registry::in_dir(&self.mounts_state);
                    self.show_other = !self.registry.hide_other_folders();
                    let unreadable = self.registry.is_unreadable();
                    let detail = if area == Area::Full {
                        " If it still fails, restore a backup by hand or report the problem."
                    } else if area == Area::Preferences && unreadable {
                        " The unreadable registry was backed up without rewriting it; Sandbox records repairs it later."
                    } else {
                        ""
                    };
                    let flow = self.repair_flow_mut().unwrap();
                    flow.stage = Stage::Ask;
                    flow.broken = unreadable;
                    flow.message = format!("Backup: {}. Does it work now?{detail}", path.display());
                    if let Screen::Settings(form) = &mut self.screen {
                        form.focus = 0;
                    }
                    self.refresh();
                })
            }
        };
        if let Err(e) = result {
            self.set_error(format!("{e:#}"));
        }
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{App, Hit, Modal, Screen, SettingsRow},
        input::{KeyCode, KeyEvent},
        kits::Catalog,
        testkit,
    };

    fn fixture(name: &str) -> PathBuf {
        let root = testkit::scratch(name);
        let dir = root.join("state");
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn preferences_preserve_records_and_back_up_corruption_without_rewriting_it() {
        let dir = fixture("repair-preferences");
        let old = br#"{"ui":{"last_token":"t"},"sandboxes":{"one":{"display_name":"One"},"two":{"clone":true}}}"#;
        fs::write(dir.join("registry.json"), old).unwrap();
        let backup = run_step(&dir, Area::Preferences, 1).unwrap();
        assert_eq!(fs::read(backup.join("registry.json")).unwrap(), old);
        let doc: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("registry.json")).unwrap()).unwrap();
        assert_eq!(doc["sandboxes"].as_object().unwrap().len(), 2);
        assert_eq!(doc["sandboxes"]["one"]["display_name"], "One");
        assert_eq!(doc["sandboxes"]["two"]["clone"], true);
        assert!(doc
            .get("ui")
            .is_none_or(|v| v.as_object().unwrap().is_empty()));
        fs::write(dir.join("registry.json"), b"{ broken").unwrap();
        let backup = run_step(&dir, Area::Preferences, 2).unwrap();
        assert_eq!(fs::read(backup.join("registry.json")).unwrap(), b"{ broken");
        assert_eq!(fs::read(dir.join("registry.json")).unwrap(), b"{ broken");
        assert_eq!(detected(&Registry::at(&dir)), Some(Area::SandboxRecords));
        run_step(&dir, Area::SandboxRecords, 3).unwrap();
        assert!(!Registry::at(&dir).is_unreadable());
    }

    #[test]
    fn folder_repairs_move_every_file_and_leave_other_areas_unchanged() {
        for area in [Area::Connections, Area::Tokens, Area::ModelKits] {
            let dir = fixture(&format!("repair-{}", area.slug()));
            for name in ["litellm", "tokens", "models"] {
                fs::create_dir_all(dir.join(name).join("nested")).unwrap();
                fs::write(dir.join(name).join("nested/file"), name).unwrap();
            }
            fs::write(dir.join("registry.json"), "{}").unwrap();
            let backup = run_step(&dir, area, 42).unwrap();
            for name in ["litellm", "tokens", "models"] {
                let base = if Some(name) == area.folder() {
                    &backup
                } else {
                    &dir
                };
                assert_eq!(
                    fs::read_to_string(base.join(name).join("nested/file")).unwrap(),
                    name
                );
            }
            assert!(!dir.join(area.folder().unwrap()).exists());
            assert_eq!(fs::read_to_string(dir.join("registry.json")).unwrap(), "{}");
        }
    }

    #[test]
    fn resets_keep_the_clipboard_bookkeeping_so_no_launch_changes_sbx_settings() {
        let dir = fixture("repair-clipboard");
        let old = br#"{"ui":{"last_token":"t","clipboard_handled":["clipboard.textCopy"]},"sandboxes":{"one":{"clone":true}}}"#;
        fs::write(dir.join("registry.json"), old).unwrap();
        run_step(&dir, Area::Preferences, 1).unwrap();
        let registry = Registry::at(&dir);
        assert!(registry.clipboard_handled("clipboard.textCopy"));
        assert_eq!(registry.last_token(), None);
        let backup = run_step(&dir, Area::Full, 2).unwrap();
        assert!(backup.join("state/registry.json").exists());
        let registry = Registry::at(&dir);
        assert!(registry.was_on_disk(), "the next launch is no first run");
        assert!(registry.clipboard_handled("clipboard.textCopy"));
        let doc: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("registry.json")).unwrap()).unwrap();
        assert!(doc
            .get("sandboxes")
            .is_none_or(|v| v.as_object().unwrap().is_empty()));
        fs::write(dir.join("registry.json"), b"{ broken").unwrap();
        run_step(&dir, Area::Full, 3).unwrap();
        assert!(Registry::at(&dir).was_on_disk());
        assert!(!Registry::at(&dir).is_unreadable());
    }

    #[test]
    fn full_reset_keeps_the_staged_gradle_copy_that_sandboxes_mount() {
        let dir = fixture("repair-full-staged");
        let stage = dir.join(crate::model::GRADLE_PROPERTIES_STAGE_DIR);
        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join("gradle.properties"), "k=v").unwrap();
        fs::write(dir.join("mounts.json"), "{}").unwrap();
        let backup = run_step(&dir, Area::Full, 1).unwrap();
        assert_eq!(
            fs::read_to_string(stage.join("gradle.properties")).unwrap(),
            "k=v"
        );
        assert!(!backup
            .join("state")
            .join(crate::model::GRADLE_PROPERTIES_STAGE_DIR)
            .exists());
        assert!(backup.join("state/mounts.json").exists());
        assert!(!dir.join("mounts.json").exists());
    }

    #[test]
    fn full_reset_moves_everything_and_names_are_unique() {
        let dir = fixture("repair-full");
        fs::write(dir.join("unknown"), "keep").unwrap();
        let first = run_step(&dir, Area::Full, 1).unwrap();
        assert_eq!(
            fs::read_to_string(first.join("state/unknown")).unwrap(),
            "keep"
        );
        assert!(!dir.exists());
        let second = run_step(&dir, Area::Full, 1).unwrap();
        assert_ne!(first, second);
        let backups = list_backups(&dir);
        assert_eq!(backups.len(), 2);
        assert!(backups
            .iter()
            .any(|b| b.path == first && b.area == Area::Full && b.created == 1 && b.bytes >= 4));
        assert!(delete_backup(&dir, &dir).is_err());
        let foreign = backup_root(&dir).join("foreign");
        fs::create_dir(&foreign).unwrap();
        assert!(delete_backup(&dir, &foreign).is_err());
        delete_backup(&dir, &first).unwrap();
        assert!(!first.exists());
        assert!(second.exists());
        assert!(foreign.exists());
    }

    #[test]
    fn backup_failure_and_a_held_step_slot_change_nothing() {
        let dir = fixture("repair-failure");
        fs::write(dir.join("registry.json"), "{}").unwrap();
        fs::write(backup_root(&dir), "occupied").unwrap();
        assert!(run_step(&dir, Area::Preferences, 1).is_err());
        assert_eq!(fs::read_to_string(dir.join("registry.json")).unwrap(), "{}");
        fs::remove_file(backup_root(&dir)).unwrap();
        let slot = crate::step::take_slot(&crate::step::slots_dir(&dir), 1)
            .unwrap()
            .unwrap();
        for area in ORDER {
            assert!(run_step(&dir, area, 1).is_err());
        }
        assert!(!backup_root(&dir).exists());
        drop(slot);
        assert!(busy(&dir).is_none());
    }

    #[test]
    fn order_detection_and_startup_notice() {
        for (i, area) in ORDER.iter().enumerate() {
            assert_eq!(next_area(*area), ORDER.get(i + 1).copied());
        }
        let dir = fixture("repair-detection");
        assert_eq!(detected(&Registry::at(&dir)), None);
        assert!(registry_notice(&Registry::at(&dir)).is_none());
        fs::write(dir.join("registry.json"), "{}").unwrap();
        assert!(registry_notice(&Registry::at(&dir)).is_none());
        fs::write(dir.join("registry.json"), "broken").unwrap();
        let reg = Registry::at(&dir);
        let notice = registry_notice(&reg).unwrap();
        assert!(
            notice.contains("registry.json")
                && notice.contains("Settings (T)")
                && notice.contains("Repair")
        );
        let records = ORDER.iter().position(|a| *a == Area::SandboxRecords);
        assert_eq!(Some(Flow::pick(&reg).focus), records);
        assert_eq!(Flow::pick(&reg).area, Area::SandboxRecords);
        assert!(Flow::pick(&reg).broken);
    }

    #[test]
    fn corrupt_registry_survives_normal_saves_until_explicit_record_repair() {
        let dir = fixture("repair-corruption-save");
        fs::write(dir.join("registry.json"), "{ broken").unwrap();
        let mut registry = Registry::at(&dir);
        registry.set_display_name("one", Some("One".into()));
        let refused = format!("{:#}", registry.save().unwrap_err());
        assert!(
            refused.contains("registry.json") && refused.contains("Settings (T) → Repair"),
            "{refused}"
        );
        assert!(Registry::at(&dir).save().is_ok(), "nothing changed");
        assert_eq!(
            fs::read_to_string(dir.join("registry.json")).unwrap(),
            "{ broken"
        );
        let backup = run_step(&dir, Area::SandboxRecords, 5).unwrap();
        assert_eq!(
            fs::read_to_string(backup.join("registry.json")).unwrap(),
            "{ broken"
        );
        assert!(!Registry::at(&dir).is_unreadable());
    }

    #[test]
    fn sandbox_record_repair_preserves_preferences_and_other_files() {
        let dir = fixture("repair-records");
        fs::write(
            dir.join("registry.json"),
            br#"{"ui":{"last_token":"kept"},"sandboxes":{"one":{"clone":true}}}"#,
        )
        .unwrap();
        fs::write(dir.join("unrelated"), "kept").unwrap();
        run_step(&dir, Area::SandboxRecords, 1).unwrap();
        let reg = Registry::at(&dir);
        assert_eq!(reg.last_token(), Some("kept"));
        assert_eq!(reg.display_name("one"), None);
        let doc: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("registry.json")).unwrap()).unwrap();
        assert!(doc["sandboxes"].as_object().unwrap().is_empty());
        assert_eq!(fs::read_to_string(dir.join("unrelated")).unwrap(), "kept");
    }

    #[test]
    fn dashboard_job_blocks_each_repair_without_replacing_the_job() {
        use crate::job::{Job, StepState, StepView};
        let dir = fixture("repair-job");
        let mut app = App::for_test(Catalog::load().unwrap(), Vec::new());
        app.mounts_state = dir.clone();
        app.open_settings();
        app.open_repair(false);
        let pending = PendingJob {
            title: "Busy".into(),
            steps: Vec::new(),
            post: PostJob::default(),
            fallback: None,
            fallback_hint: None,
        };
        let job = Job::frozen(
            "Busy",
            vec![StepView {
                label: "Working".into(),
                command: "working".into(),
                output: Vec::new(),
                state: StepState::Running,
                elapsed: None,
            }],
            None,
        );
        app.modal = Some(Modal::Running(job, pending));
        for area in ORDER {
            app.ask_repair(area);
            assert!(matches!(&app.modal, Some(Modal::Running(_, _))));
            assert!(app.status.as_ref().unwrap().0.contains("dashboard job"));
        }
        assert!(!backup_root(&dir).exists());
        app.modal = None;
        app.background_fetches.push("connection".into());
        app.ask_repair(Area::Connections);
        assert!(app.modal.is_none());
        assert!(app.status.as_ref().unwrap().0.contains("dashboard job"));
        assert!(!backup_root(&dir).exists());
    }

    #[test]
    fn final_step_has_no_next_and_backups_delete_requires_confirmation() {
        let dir = fixture("repair-final");
        let mut app = App::for_test(Catalog::load().unwrap(), Vec::new());
        app.mounts_state = dir.clone();
        app.open_settings();
        app.open_repair(false);
        app.click(Hit::FormFocus(5));
        app.on_key(KeyEvent::from(KeyCode::Enter));
        let Some(Modal::Confirm(c)) = &app.modal else {
            panic!()
        };
        assert!(c.body.join(" ").contains("No sbx settings"));
        app.confirm_answer(true);
        let flow = app.repair_flow().unwrap();
        assert_eq!(
            flow.rows()
                .iter()
                .map(|r| r.label.as_str())
                .collect::<Vec<_>>(),
            ["Yes", "Stop"]
        );
        assert!(flow.message.contains("restore a backup"));
        let backup = list_backups(&dir)[0].path.clone();
        app.open_repair(true);
        app.click(Hit::FormFocus(0));
        app.on_key(KeyEvent::from(KeyCode::Enter));
        assert!(app
            .repair_flow()
            .unwrap()
            .message
            .contains(&backup.display().to_string()));
        app.click(Hit::FormFocus(1));
        app.on_key(KeyEvent::from(KeyCode::Enter));
        assert!(backup.exists());
        assert!(
            matches!(&app.modal, Some(Modal::Confirm(c)) if c.danger && c.title.contains("Delete"))
        );
        app.confirm_answer(false);
        assert!(backup.exists());
        app.on_key(KeyEvent::from(KeyCode::Enter));
        app.confirm_answer(true);
        assert!(!backup.exists());
        assert!(app.repair_flow().unwrap().backups.is_empty());
    }

    #[test]
    fn a_slot_taken_after_confirmation_was_opened_prevents_the_reset() {
        let dir = fixture("repair-confirm-race");
        fs::create_dir(dir.join("tokens")).unwrap();
        fs::write(dir.join("tokens/kept"), "keep").unwrap();
        let mut app = App::for_test(Catalog::load().unwrap(), Vec::new());
        app.mounts_state = dir.clone();
        app.open_settings();
        app.open_repair(false);
        app.ask_repair(Area::Tokens);
        let slot = crate::step::take_slot(&crate::step::slots_dir(&dir), 1)
            .unwrap()
            .unwrap();
        app.confirm_answer(true);
        assert!(app.status.as_ref().unwrap().0.contains("headless step"));
        assert!(!backup_root(&dir).exists());
        assert_eq!(fs::read_to_string(dir.join("tokens/kept")).unwrap(), "keep");
        drop(slot);
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_cannot_redirect_a_repair_or_backup_deletion() {
        use std::os::unix::fs::symlink;
        let dir = fixture("repair-links");
        let outside = dir.parent().unwrap().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("kept"), "keep").unwrap();
        symlink(&outside, dir.join("tokens")).unwrap();
        assert!(run_step(&dir, Area::Tokens, 1).is_err());
        let backup = run_step(&dir, Area::Full, 1).unwrap();
        symlink(&outside, backup.join("external")).unwrap();
        let link = backup_root(&dir).join("full-link");
        symlink(&backup, &link).unwrap();
        assert!(delete_backup(&dir, &link).is_err());
        delete_backup(&dir, &backup).unwrap();
        assert_eq!(fs::read_to_string(outside.join("kept")).unwrap(), "keep");
    }

    #[test]
    fn settings_confirmation_cancel_and_escalation_use_scratch_state() {
        let dir = fixture("repair-app");
        let mut app = App::for_test(Catalog::load().unwrap(), Vec::new());
        app.mounts_state = dir.clone();
        fs::write(dir.join("registry.json"), "{}").unwrap();
        fs::create_dir(dir.join("litellm")).unwrap();
        fs::write(dir.join("litellm/connection.json"), "connection fixture").unwrap();
        app.registry = Registry::at(&dir);
        app.open_settings();
        let Screen::Settings(form) = &app.screen else {
            panic!()
        };
        assert_eq!(
            &form.rows()[form.rows().len() - 3..],
            &[
                SettingsRow::Repair,
                SettingsRow::Backups,
                SettingsRow::Close
            ]
        );
        app.open_repair(false);
        app.on_key(KeyEvent::from(KeyCode::Down));
        app.on_key(KeyEvent::from(KeyCode::Enter));
        assert!(matches!(&app.modal, Some(Modal::Confirm(c)) if c.danger));
        assert!(!backup_root(&dir).exists());
        app.confirm_answer(false);
        assert!(!backup_root(&dir).exists());
        assert_eq!(
            fs::read_to_string(dir.join("litellm/connection.json")).unwrap(),
            "connection fixture"
        );
        app.on_key(KeyEvent::from(KeyCode::Enter));
        app.confirm_answer(true);
        assert!(!dir.join("litellm").exists());
        let backup = list_backups(&dir)[0].path.clone();
        assert_eq!(
            fs::read_to_string(backup.join("litellm/connection.json")).unwrap(),
            "connection fixture"
        );
        let flow = app.repair_flow().unwrap();
        assert!(
            flow.message.contains("Does it work now?") && flow.message.contains("connections-")
        );
        app.click(Hit::FormFocus(1));
        app.on_key(KeyEvent::from(KeyCode::Enter));
        assert!(matches!(&app.modal, Some(Modal::Confirm(c)) if c.title.contains("Tokens")));
        assert_eq!(app.repair_flow().unwrap().area, Area::Tokens);
    }
}
