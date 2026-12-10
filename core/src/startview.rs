//! The Start options view: what a sandbox starts with, each option switched with one key or
//! click through the path its own screen takes, and *Run sandbox* to start it.

use std::path::PathBuf;

use super::{
    App, KeyCode, KeyEvent, KeyModifiers, KitsForm, KitsRow, PostJob, Screen, StartDirForm,
    StartDirTarget,
};
use crate::actions::Action;
use crate::folders;
use crate::store_skills::Scope;

/// The view on screen: which sandbox, and the row the cursor is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartView {
    pub sandbox: String,
    pub focus: usize,
    /// The row `focus` was put on, which it follows when a refresh adds or drops rows above it;
    /// `None` until the next [`App::settle_start_view`] records it.
    row: Option<Row>,
}

impl StartView {
    fn on(sandbox: String, focus: usize, row: Row) -> Self {
        StartView {
            sandbox,
            focus,
            row: Some(row),
        }
    }

    /// Put the cursor on row `index`, as a click or a hover does.
    pub fn focus_at(&mut self, index: usize) {
        self.focus = index;
        self.row = None;
    }
}

/// A full screen the view links to, by the list key that opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    StartDir,
    Kits,
    Skills,
    Mcp,
    Folders,
    HostFolders,
}

impl Target {
    pub const ALL: [Target; 6] = [
        Target::StartDir,
        Target::Kits,
        Target::Skills,
        Target::Mcp,
        Target::Folders,
        Target::HostFolders,
    ];

    pub fn action(self) -> Action {
        match self {
            Target::StartDir => Action::StartDir,
            Target::Kits => Action::EditKits,
            Target::Skills => Action::SandboxSkills,
            Target::Mcp => Action::SandboxMcp,
            Target::Folders => Action::SandboxFolders,
            Target::HostFolders => Action::Folders,
        }
    }

    pub fn key(self) -> char {
        match self.action().key().code {
            KeyCode::Char(c) => c,
            _ => '?',
        }
    }

    fn title(self) -> &'static str {
        match self {
            Target::StartDir => "Start folder…",
            Target::Kits => "Kits and models…",
            Target::Skills => "Skills…",
            Target::Mcp => "MCP servers…",
            Target::Folders => "Folders of this sandbox…",
            Target::HostFolders => "Host folder list…",
        }
    }
}

/// One row of the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// The start folder now; opens the picker.
    StartDir,
    /// A start folder used before (`None`: the workspace root); sets it.
    Recent(Option<PathBuf>),
    /// An addon, by its index in the catalog.
    Kit(usize),
    Skill(String),
    Mcp(String),
    /// A folder of the host's list, by its path.
    Folder(PathBuf),
    /// A folder this sandbox alone mounts, by its `sbx create` spec ([`folders::spec_host`]).
    Extra(String),
    Open(Target),
    /// The state its screen reads could not be read; opens that screen, which says why.
    Unread(Target),
    Run,
    Close,
}

/// A row as both frontends draw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowView {
    pub row: Row,
    /// The section it is listed under; `None` for the buttons.
    pub heading: Option<&'static str>,
    pub label: String,
    pub meta: String,
    /// Its switch, where it has one.
    pub on: Option<bool>,
    /// `false` with the reason in [`Self::why_not`]: the row's screen refuses it.
    pub enabled: bool,
    pub why_not: Option<String>,
    /// What activating it does.
    pub hint: String,
}

pub const TITLE: &str = "Start options";
pub const RUN: &str = "Run sandbox";
pub const CLOSE: &str = "Close";
pub const START_FOLDER: &str = "Start folder";
pub const KITS: &str = "Kits";
pub const SKILLS: &str = "Skills";
pub const MCP: &str = "MCP servers";
pub const FOLDERS: &str = "Host folders";
pub const MORE: &str = "All settings";
pub const DIRECT: &str = "Start without options";

fn row(heading: &'static str, row: Row, label: String, meta: String) -> RowView {
    RowView {
        row,
        heading: Some(heading),
        label,
        meta,
        on: None,
        enabled: true,
        why_not: None,
        hint: String::new(),
    }
}

fn refusal(app: &App, action: Action) -> Option<String> {
    match app.can(action) {
        Ok(()) => None,
        Err(crate::actions::Refusal::Info(why) | crate::actions::Refusal::Error(why)) => Some(why),
        Err(crate::actions::Refusal::Silent) => Some("not for this sandbox".into()),
    }
}

impl RowView {
    fn gate(mut self, why: Option<String>) -> Self {
        self.enabled = why.is_none();
        self.why_not = why;
        self
    }
}

/// Every row of the view for `sandbox`, in drawing order, each state read from where its own
/// screen reads it: kits, skills, MCP servers, host folders, then the start folder and the links
/// next to the buttons, which a form scrolled to its buttons shows. Only *Close* while sbx no
/// longer lists the sandbox.
pub fn rows(app: &App, sandbox: &str) -> Vec<RowView> {
    let mut out = Vec::new();
    let button = |r: Row, label: &str| RowView {
        heading: None,
        ..row(START_FOLDER, r, label.into(), String::new())
    };
    let Some(sb) = app.sandboxes.iter().find(|s| s.name == sandbox) else {
        out.push(button(Row::Close, CLOSE));
        return out;
    };
    let ours = app.selected().is_some_and(|s| s.name == sandbox);
    let gate = |action: Action| match ours {
        true => refusal(app, action),
        false => Some("select the sandbox in the list first".into()),
    };

    let kits_why = gate(Action::EditKits);
    let form = kits_form(app, sandbox);
    for i in form.addon_order(&app.catalog) {
        let addon = &app.catalog.addons[i];
        let on = form.original[i];
        let mut r = row(
            KITS,
            Row::Kit(i),
            addon.kit.name.clone(),
            addon.kit.first_sentence().to_string(),
        )
        .gate(kits_why.clone());
        r.on = Some(on);
        r.hint = form.help(&app.catalog, KitsRow::Addon(i)).text;
        out.push(r);
    }

    if let (true, Some(e)) = (app.switches_apply(sandbox), &app.switches_error) {
        out.push(unread(SKILLS, Target::Skills, "the skill switches", e));
    } else if app.switches_apply(sandbox) {
        let scope = Scope::Sandbox(sandbox);
        for (_, skills) in app.skill_sources() {
            for skill in skills {
                let mut r = row(
                    SKILLS,
                    Row::Skill(skill.clone()),
                    skill.clone(),
                    String::new(),
                );
                r.on = Some(app.switches.shown(scope, &skill));
                r.hint = "Applies at the start.".into();
                out.push(r);
            }
        }
    }

    for server in app.sandbox_mcp_rows(sandbox) {
        let crate::app::SandboxMcpRow::Server(name) = &server else {
            continue;
        };
        let (label, meta) = app.sandbox_mcp_view(&server);
        let mut r = row(MCP, Row::Mcp(name.clone()), label, meta);
        r.on = app.sandbox_mcp_switch(sandbox, &server);
        r.hint = app.sandbox_mcp_notes(sandbox, &server).join(" ");
        out.push(r);
    }

    let folders_why = gate(Action::SandboxFolders);
    extra_rows(&mut out, &app.registry.extra_folders(sandbox), &folders_why);
    match folders::load(&folders::config_path(&app.mounts_state)) {
        Err(e) => out.push(unread(
            FOLDERS,
            Target::Folders,
            "the host folder list",
            &format!("{e:#}"),
        )),
        Ok(config) => folder_rows(&mut out, &config, sandbox, folders_why),
    }

    if sb.can_pick_start_dir() {
        let dir_why = gate(Action::StartDir);
        let mut now = row(
            START_FOLDER,
            Row::StartDir,
            sb.start_label(),
            "starts here".into(),
        )
        .gate(dir_why.clone());
        now.hint = "Pick another folder inside the workspace (w).".into();
        out.push(now);
        let current = sb.start_dir.clone().filter(|_| !sb.start_dir_missing());
        for rel in recent_dirs(app, sandbox) {
            if rel == current {
                continue;
            }
            let label = crate::startdir::describe(&sb.workspace, rel.as_deref());
            let mut r = row(START_FOLDER, Row::Recent(rel), label, "used before".into())
                .gate(dir_why.clone());
            r.hint = "Starts here from now on.".into();
            out.push(r);
        }
    }

    for target in Target::ALL {
        if target == Target::StartDir {
            continue;
        }
        let mut r = row(
            MORE,
            Row::Open(target),
            target.title().into(),
            target.key().to_string(),
        )
        .gate(gate(target.action()));
        r.hint = target.action().summary().into();
        out.push(r);
    }

    out.push(button(Row::Run, RUN).gate(gate(Action::Start)));
    out.push(button(Row::Close, CLOSE));
    out
}

/// The host list's folders, each with this sandbox's own switch.
fn folder_rows(
    out: &mut Vec<RowView>,
    config: &folders::Config,
    sandbox: &str,
    why: Option<String>,
) {
    let own = config.own(sandbox);
    for entry in &config.folders {
        let mut r = row(
            FOLDERS,
            Row::Folder(entry.path.clone()),
            crate::model::tilde(&entry.path),
            entry.access.label().to_string(),
        )
        .gate(why.clone());
        r.on = Some(own.mounts(entry));
        r.hint = "sbx fixes a sandbox's folders when it creates it: switching one rebuilds \
                  the sandbox, asked first."
            .into();
        out.push(r);
    }
}

/// The folders this sandbox alone mounts, each on: switching one off drops it from its list.
fn extra_rows(out: &mut Vec<RowView>, specs: &[String], why: &Option<String>) {
    for spec in specs {
        let (path, read_only) = folders::spec_host(spec);
        let access = match read_only {
            true => folders::Access::Read,
            false => folders::Access::Write,
        };
        let mut r = row(
            FOLDERS,
            Row::Extra(spec.clone()),
            crate::model::tilde(std::path::Path::new(path)),
            format!("{} · this sandbox only", access.label()),
        )
        .gate(why.clone());
        r.on = Some(true);
        r.hint = "Switching it off drops it from this sandbox's folders (f) and rebuilds the \
                  sandbox, asked first; f adds it again."
            .into();
        out.push(r);
    }
}

/// The row that stands for a section whose state could not be read: unknown, not empty.
fn unread(heading: &'static str, target: Target, what: &str, error: &str) -> RowView {
    let mut r = row(
        heading,
        Row::Unread(target),
        format!("Could not read {what}"),
        error.to_string(),
    );
    r.hint = format!(
        "No switch until it reads again; {} opens the full screen.",
        target.key()
    );
    r
}

/// The start folders used before that still exist, most recent first (`None`: the root).
fn recent_dirs(app: &App, sandbox: &str) -> Vec<Option<PathBuf>> {
    let Some(sb) = app.sandboxes.iter().find(|s| s.name == sandbox) else {
        return Vec::new();
    };
    (app.registry.recent_start_dirs(sandbox).into_iter())
        .filter(|rel| !crate::startdir::missing(&sb.workspace, rel.as_deref()))
        .collect()
}

/// The kits editor's form for `sandbox`, as `e` opens it, for its order and help.
fn kits_form(app: &App, sandbox: &str) -> KitsForm {
    let sb = app.sandboxes.iter().find(|s| s.name == sandbox);
    let addons: Vec<bool> = (app.catalog.addons.iter())
        .map(|a| sb.is_some_and(|sb| sb.addons.iter().any(|n| n == &a.kit.name)))
        .collect();
    KitsForm {
        sandbox: sandbox.to_string(),
        original: addons.clone(),
        addons,
        models_offered: false,
        models: Default::default(),
        original_models: Default::default(),
        model_pick: None,
        focus: 0,
        ram_volumes: sb.is_some_and(|s| s.tmpfs_volumes),
        history_in_volumes: sb.is_some_and(|s| s.history_in_volumes && !app.legacy_storage(s)),
        harness: sb.and_then(|s| crate::kits::agent_command(&s.agent).map(str::to_string)),
    }
}

impl App {
    /// ↵ or the click that starts a sandbox: the Start options view, the cursor on *Run sandbox*.
    pub fn open_start_view(&mut self) {
        let Some(sb) = self.selected() else { return };
        let sandbox = sb.name.clone();
        self.reload_switches();
        let rows = rows(self, &sandbox);
        let focus = rows.iter().position(|r| r.row == Row::Run).unwrap_or(0);
        let row = rows[focus].row.clone();
        self.start_view_back = None;
        self.screen = Screen::StartOptions(StartView::on(sandbox, focus, row));
    }

    /// Start the selected sandbox at once, as the list's start did before the view: Shift-↵ and
    /// the GUI's *Start without options*.
    pub fn start_now(&mut self) {
        if self.on_new_card() {
            return self.open_new_form();
        }
        if self.cleared(Action::Start) {
            self.action_start();
        }
    }

    /// The view's rows on screen, or none.
    pub fn start_view_rows(&self) -> Vec<RowView> {
        match &self.screen {
            Screen::StartOptions(v) => rows(self, &v.sandbox),
            _ => Vec::new(),
        }
    }

    /// Remember where `name` starts now as a recent start folder, unless the folder is gone, and
    /// a start of a stopped sandbox as its last start ([`crate::state::Entry::started_at`]).
    pub(super) fn remember_start(&mut self, name: &str) {
        let Some(sb) = self.sandboxes.iter().find(|s| s.name == name) else {
            return;
        };
        if !sb.running {
            self.registry
                .set_started_at(name, crate::state::now_epoch());
        }
        if !sb.mountless() {
            let rel = sb.start_dir.clone().filter(|_| !sb.start_dir_missing());
            self.registry.push_recent_start_dir(name, rel.as_deref());
        }
        if let Err(e) = self.registry.save() {
            self.set_error(format!("could not save the recent start folders: {e}"));
        }
    }

    /// The first session of a sandbox the create form made and started: remember the start
    /// folder the form chose, read from what the create registers (the snapshot has no row yet).
    pub(super) fn remember_created_start(&mut self, post: &PostJob) {
        let (Some(name), Some(made)) = (&post.attach, &post.register) else {
            return;
        };
        if &made.name == name {
            self.registry
                .push_recent_start_dir(name, made.start_dir.as_deref());
        }
    }

    /// Keep the cursor on the row it was put on while the rows change under it (a refresh adds
    /// skills or MCP servers above it); a row that is gone leaves it where it is, within the list.
    pub(super) fn settle_start_view(&mut self) {
        let Screen::StartOptions(view) = &self.screen else {
            return;
        };
        let rows = rows(self, &view.sandbox.clone());
        let Screen::StartOptions(view) = &mut self.screen else {
            return;
        };
        let found = (view.row.as_ref()).and_then(|want| rows.iter().position(|r| &r.row == want));
        view.focus = found.unwrap_or(view.focus).min(rows.len() - 1);
        view.row = Some(rows[view.focus].row.clone());
    }

    /// Back to the view once a screen opened from it returned to the list, unless a start
    /// handed the terminal over meanwhile.
    pub(super) fn return_to_start_view(&mut self) {
        self.settle_start_view();
        if self.handoff.is_some() {
            self.start_view_back = None;
            return;
        }
        if !matches!(self.screen, Screen::List) {
            return;
        }
        if let Some(view) = self.start_view_back.take() {
            if let Some(cell) = self.cell_of(&view.sandbox) {
                self.select(cell);
                self.screen = Screen::StartOptions(view);
            }
        }
    }

    pub(super) fn start_view_key(&mut self, key: KeyEvent) {
        self.settle_start_view();
        let Screen::StartOptions(view) = &self.screen else {
            return;
        };
        let sandbox = view.sandbox.clone();
        let rows = rows(self, &sandbox);
        let Screen::StartOptions(view) = &mut self.screen else {
            return;
        };
        let n = rows.len();
        let focus = view.focus;
        let run = rows.iter().position(|r| r.row == Row::Run);
        let mut put =
            |i: usize| *view = StartView::on(view.sandbox.clone(), i, rows[i].row.clone());
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.screen = Screen::List,
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => put((focus + n - 1) % n),
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => put((focus + 1) % n),
            KeyCode::Left | KeyCode::Right | KeyCode::Char('h') | KeyCode::Char('l')
                if run.is_some_and(|r| focus >= r) =>
            {
                put(match focus == n - 1 {
                    true => n - 2,
                    false => n - 1,
                })
            }
            KeyCode::Home | KeyCode::Char('g') => put(0),
            KeyCode::End | KeyCode::Char('G') => put(n - 1),
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                if let Some(r) = run {
                    self.start_view_activate(r)
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.start_view_activate(focus),
            KeyCode::Char(c) => {
                let row = match Target::ALL.into_iter().find(|t| t.key() == c) {
                    Some(Target::StartDir) => Some(Row::StartDir),
                    Some(t) => Some(Row::Open(t)),
                    None => None,
                };
                if let Some(i) = rows.iter().position(|r| Some(&r.row) == row.as_ref()) {
                    self.start_view_activate(i);
                }
            }
            KeyCode::F(5) => self.refresh(),
            _ => {}
        }
    }

    /// ↵, Space or a click on row `index` of the view: what the option's own screen does.
    pub fn start_view_activate(&mut self, index: usize) {
        let Screen::StartOptions(view) = &mut self.screen else {
            return;
        };
        let sandbox = view.sandbox.clone();
        let rows = rows(self, &sandbox);
        let Some(row) = rows.get(index) else { return };
        if let Screen::StartOptions(view) = &mut self.screen {
            *view = StartView::on(sandbox.clone(), index, row.row.clone());
        }
        if let Some(why) = &row.why_not {
            return self.set_error(why.clone());
        }
        if row.row == Row::Close {
            self.screen = Screen::List;
            return;
        }
        if let Some(cell) = self.cell_of(&sandbox) {
            self.select(cell);
        }
        let back = StartView::on(sandbox.clone(), index, row.row.clone());
        if row.row == Row::Run {
            self.screen = Screen::List;
            return self.start_now();
        }
        self.start_view_back = Some(back);
        self.screen = Screen::List;
        match row.row.clone() {
            Row::StartDir => self.perform(Action::StartDir),
            Row::Open(target) | Row::Unread(target) => self.perform(target.action()),
            Row::Recent(rel) => self.use_recent_start_dir(&sandbox, rel),
            Row::Kit(i) => self.switch_kit(i),
            Row::Skill(skill) => self.switch_store_skill(Scope::Sandbox(&sandbox), &skill),
            Row::Mcp(server) => self.switch_sandbox_mcp(&sandbox, &server),
            Row::Folder(path) => self.switch_host_folder(&path),
            Row::Extra(spec) => self.drop_extra_folder(&spec),
            Row::Run | Row::Close => {}
        }
        self.return_to_start_view();
    }

    /// A start folder used before, set as `w`'s *Use this folder* sets one.
    fn use_recent_start_dir(&mut self, sandbox: &str, rel: Option<PathBuf>) {
        let Some(sb) = self.sandboxes.iter().find(|s| s.name == sandbox) else {
            return;
        };
        let form = StartDirForm::open(
            StartDirTarget::Sandbox(sandbox.to_string()),
            sb.label.clone(),
            sb.workspace.clone(),
            rel,
        );
        self.screen = Screen::StartDir(form);
        self.submit_start_dir(false);
        if matches!(self.screen, Screen::StartDir(_)) {
            self.screen = Screen::List;
        }
    }

    /// Switch addon `i` the other way through the kits editor's Apply (`e`): added live, or a
    /// rebuild behind its confirmation.
    fn switch_kit(&mut self, i: usize) {
        self.action_edit_kits();
        let Screen::Kits(form) = &mut self.screen else {
            return;
        };
        let Some(on) = form.addons.get_mut(i) else {
            self.screen = Screen::List;
            return;
        };
        *on = !*on;
        self.submit_kits();
    }

    /// Switch a folder of the host's list for this sandbox through its folders screen's Apply
    /// (`f`): its own switch saved, then the rebuild behind its confirmation.
    fn switch_host_folder(&mut self, path: &std::path::Path) {
        self.action_sandbox_folders();
        let Screen::SandboxFolders(form) = &mut self.screen else {
            return;
        };
        let Some(i) = form.host.iter().position(|e| e.path == path) else {
            self.screen = Screen::List;
            return self.set_error(format!("{} is no longer on the list", path.display()));
        };
        form.toggle_host(i);
        self.apply_sandbox_folders();
        if matches!(self.screen, Screen::SandboxFolders(_)) {
            self.screen = Screen::List;
        }
    }

    /// Drop a folder this sandbox alone mounts through its folders screen (`f`): `d` on its row,
    /// then *Apply*, which saves the list and asks before the rebuild.
    fn drop_extra_folder(&mut self, spec: &str) {
        self.action_sandbox_folders();
        let Screen::SandboxFolders(form) = &mut self.screen else {
            return;
        };
        let Some(i) = form.folders.iter().position(|f| f == spec) else {
            self.screen = Screen::List;
            let (path, _) = folders::spec_host(spec);
            let path = crate::model::tilde(std::path::Path::new(path));
            return self.set_error(format!("{path} is no longer on this sandbox's list"));
        };
        form.folders.remove(i);
        self.apply_sandbox_folders();
        if matches!(self.screen, Screen::SandboxFolders(_)) {
            self.screen = Screen::List;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Handoff, Modal, PendingJob};
    use crate::input::KeyCode;
    use crate::kits::Catalog;
    use crate::model::{self, Sandbox};
    use crate::testkit;

    const SB: &str = "box";

    fn app_with(sb: Sandbox) -> App {
        let mut app = App::for_test(Catalog::load().unwrap(), vec![sb]);
        let cell = app.cell_of(SB).expect("listed");
        app.select(cell);
        app
    }

    fn sandbox(workspace: &std::path::Path) -> Sandbox {
        let mut sb = model::sample(SB, Some("claude-anthropic"), &[]);
        sb.workspace = workspace.to_path_buf();
        sb.skills = Some(model::Skills::Unrecorded);
        sb
    }

    fn view(app: &App) -> &StartView {
        match &app.screen {
            Screen::StartOptions(v) => v,
            other => panic!("not the view: {other:?}"),
        }
    }

    fn at(app: &App, row: &Row) -> usize {
        (app.start_view_rows().iter())
            .position(|r| &r.row == row)
            .unwrap_or_else(|| panic!("no {row:?}"))
    }

    #[test]
    fn a_start_from_the_list_opens_the_view_on_run_and_run_hands_over_as_before() {
        let ws = testkit::scratch("startview-run");
        let mut direct = app_with(sandbox(&ws));
        direct.start_now();
        let want = direct.handoff.clone().expect("a direct start hands over");

        let mut app = app_with(sandbox(&ws));
        app.on_key(KeyCode::Enter.into());
        assert!(app.handoff.is_none());
        let focus = view(&app).focus;
        assert_eq!(app.start_view_rows()[focus].row, Row::Run);
        app.on_key(KeyCode::Enter.into());
        assert!(matches!(app.screen, Screen::List));
        assert_eq!(app.handoff, Some(want));
        assert!(matches!(app.handoff, Some(Handoff::Agent { ref name, .. }) if name == SB));
    }

    #[test]
    fn shift_enter_and_a_double_click_take_their_paths() {
        let ws = testkit::scratch("startview-shift");
        let mut app = app_with(sandbox(&ws));
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        assert!(app.handoff.is_some() && matches!(app.screen, Screen::List));

        let mut app = app_with(sandbox(&ws));
        let cell = app.cursor;
        app.click(crate::app::Hit::Card(cell));
        app.click(crate::app::Hit::Card(cell));
        assert!(matches!(app.screen, Screen::StartOptions(_)) && app.handoff.is_none());
    }

    #[test]
    fn esc_leaves_the_view_without_a_start() {
        let ws = testkit::scratch("startview-esc");
        let mut app = app_with(sandbox(&ws));
        app.open_start_view();
        app.on_key(KeyCode::Esc.into());
        assert!(matches!(app.screen, Screen::List) && app.handoff.is_none());
        app.open_start_view();
        let close = at(&app, &Row::Close);
        app.start_view_activate(close);
        assert!(matches!(app.screen, Screen::List) && app.handoff.is_none());
    }

    #[test]
    fn the_rows_show_each_options_state_from_its_own_store() {
        let ws = testkit::scratch("startview-rows");
        let mut sb = sandbox(&ws);
        let kit = first_kit();
        sb.addons = vec![kit.clone()];
        sb.mcp_gateway = true;
        sb.mcp = Some(crate::sbx::McpGateway {
            mode: crate::sbx::McpMode::Static,
            servers: vec!["github".into()],
        });
        let mut app = app_with(sb);
        let rows = rows(&app, SB);
        let kit_row = rows.iter().find(|r| r.label == kit).expect("the kit");
        assert_eq!(kit_row.on, Some(true));
        assert!(rows
            .iter()
            .any(|r| r.row == Row::Mcp("github".into()) && r.on == Some(true)));
        assert!(rows.iter().any(|r| r.row == Row::StartDir));
        assert!(rows.iter().filter(|r| r.heading == Some(KITS)).count() > 1);

        app.switches.set(Scope::Sandbox(SB), "lint", false);
        app.skills = Some(store(&["lint"]));
        let skill = (rows_of(&app).into_iter()).find(|r| r.row == Row::Skill("lint".into()));
        assert_eq!(skill.map(|r| r.on), Some(Some(false)));
    }

    fn first_kit() -> String {
        let catalog = Catalog::load().unwrap();
        let sb = model::sample(SB, Some("claude-anthropic"), &[]);
        let harness = crate::kits::agent_command(&sb.agent);
        (catalog.addons.iter())
            .find(|a| !a.kit.deprecated() && harness.is_none_or(|h| a.applies_to(h)))
            .expect("a kit for Claude Code")
            .kit
            .name
            .clone()
    }

    fn store(skills: &[&str]) -> crate::sbx::SkillsStore {
        crate::sbx::SkillsStore {
            store: String::new(),
            skills: skills.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn rows_of(app: &App) -> Vec<RowView> {
        rows(app, SB)
    }

    #[test]
    fn host_folders_show_this_sandboxs_own_switch() {
        let ws = testkit::scratch("startview-folders-ws");
        let state = testkit::scratch("startview-folders-state");
        let docs = testkit::scratch("startview-folders-docs");
        let mut app = app_with(sandbox(&ws));
        app.mounts_state = state.clone();
        let entry = folders::Entry {
            path: docs.clone(),
            access: folders::Access::Read,
            purpose: String::new(),
            enabled: true,
            source: folders::Source::Local,
        };
        folders::put(&state, entry).unwrap();
        let mut own = folders::Own::default();
        own.set(&docs, false, true);
        folders::set_own(&state, SB, own).unwrap();
        let row = (rows_of(&app).into_iter())
            .find(|r| r.row == Row::Folder(docs.clone()))
            .expect("the folder");
        assert_eq!(row.on, Some(false));
        assert!(row.enabled, "{:?}", row.why_not);

        app.open_start_view();
        let i = at(&app, &Row::Folder(docs.clone()));
        app.start_view_activate(i);
        let config = folders::load(&folders::config_path(&state)).unwrap();
        assert!(config.own(SB).is_empty(), "back to the switch for all");
        assert!(matches!(&app.modal, Some(Modal::Confirm(_))));
        assert!(matches!(app.screen, Screen::StartOptions(_)));
    }

    #[test]
    fn a_folder_this_sandbox_alone_mounts_is_listed_and_dropped_through_its_apply() {
        let ws = testkit::scratch("startview-extra-ws");
        let state = testkit::scratch("startview-extra-state");
        let kb = testkit::scratch("startview-extra-kb");
        let spec = format!("{}:ro", kb.display());
        let mut app = app_with(sandbox(&ws));
        app.mounts_state = state.clone();
        app.registry.set_extra_folders(SB, vec![spec.clone()]);
        let row = (rows_of(&app).into_iter())
            .find(|r| r.row == Row::Extra(spec.clone()))
            .expect("the sandbox's own folder");
        assert_eq!((row.heading, row.on), (Some(FOLDERS), Some(true)));
        assert_eq!(row.label, model::tilde(&kb));
        assert!(row.meta.contains("read-only") && row.enabled, "{row:?}");
        assert!(!rows_of(&app)
            .iter()
            .any(|r| matches!(r.row, Row::Folder(_))));

        app.open_start_view();
        let i = at(&app, &Row::Extra(spec.clone()));
        app.start_view_activate(i);
        assert!(
            matches!(&app.modal, Some(Modal::Confirm(c)) if c.title.contains("Apply folder changes")),
            "{:?}",
            app.modal
        );
        assert!(app.registry.extra_folders(SB).is_empty());
        assert!(matches!(app.screen, Screen::StartOptions(_)));
        assert!(!app
            .start_view_rows()
            .iter()
            .any(|r| r.row == Row::Extra(spec.clone())));
    }

    #[test]
    fn a_kit_removal_asks_for_the_rebuild_and_runs_nothing_first() {
        let ws = testkit::scratch("startview-kit");
        let mut sb = sandbox(&ws);
        sb.addons = vec![first_kit()];
        let mut app = app_with(sb);
        app.open_start_view();
        let i = (app.start_view_rows().iter())
            .position(|r| matches!(r.row, Row::Kit(_)) && r.on == Some(true))
            .expect("the kit's row");
        app.start_view_activate(i);
        assert!(
            matches!(&app.modal, Some(Modal::Confirm(c)) if c.title.contains("Apply kit changes")),
            "{:?}",
            app.modal
        );
        assert!(matches!(app.screen, Screen::StartOptions(_)));
        app.on_key(KeyCode::Esc.into());
        assert!(app.modal.is_none() && matches!(app.screen, Screen::StartOptions(_)));
    }

    #[test]
    fn a_kit_added_takes_the_kits_editors_job() {
        let ws = testkit::scratch("startview-kit-add");
        let mut app = app_with(sandbox(&ws));
        app.open_start_view();
        let i = (app.start_view_rows().iter())
            .position(|r| matches!(r.row, Row::Kit(_)) && r.on == Some(false))
            .expect("an addon to add");
        let Row::Kit(k) = app.start_view_rows()[i].row else {
            unreachable!()
        };
        let name = app.catalog.addons[k].kit.name.clone();
        app.start_view_activate(i);
        let added = |p: &PendingJob| p.steps.iter().any(|s| s.label.contains(&name));
        match &app.modal {
            Some(Modal::Running(_, p)) => assert!(added(p), "{:?}", p.title),
            Some(Modal::Confirm(c)) => assert!(c.title.contains("kit"), "{}", c.title),
            other => panic!("neither the job nor its confirmation: {other:?}"),
        }
    }

    #[test]
    fn mcp_and_skill_switches_take_their_screens_paths() {
        let ws = testkit::scratch("startview-mcp");
        let mut sb = sandbox(&ws);
        sb.mcp_gateway = true;
        sb.mcp = Some(crate::sbx::McpGateway {
            mode: crate::sbx::McpMode::Static,
            servers: vec!["github".into()],
        });
        let mut app = app_with(sb);
        app.skills = Some(store(&["lint"]));
        app.open_start_view();
        let i = at(&app, &Row::Mcp("github".into()));
        app.start_view_activate(i);
        let unload = crate::sbx::mcp_unload_argv("github", SB);
        assert!(
            matches!(&app.modal, Some(Modal::Running(_, p)) if p.steps[0].argv == unload),
            "{:?}",
            app.modal
        );
        app.modal = None;
        let i = at(&app, &Row::Skill("lint".into()));
        let before = app.switches.shown(Scope::Sandbox(SB), "lint");
        app.start_view_activate(i);
        assert_eq!(app.switches.shown(Scope::Sandbox(SB), "lint"), !before);
        assert_eq!(view(&app).focus, i);
    }

    #[test]
    fn a_session_records_a_start_only_of_a_stopped_sandbox() {
        let ws = testkit::scratch("startview-started");
        let mut running = sandbox(&ws);
        running.running = true;
        let mut app = app_with(running);
        app.remember_start(SB);
        assert_eq!(app.registry.started_at(SB), None);
        assert_eq!(app.log_scope(), crate::insight::LogScope::StartUnknown);
        let mut app = app_with(sandbox(&ws));
        app.remember_start(SB);
        let at = app.registry.started_at(SB).expect("recorded");
        assert_eq!(app.log_scope(), crate::insight::LogScope::SinceStart(at));
        app.toggle_log_scope();
        assert_eq!(app.log_scope(), crate::insight::LogScope::All(at));
    }

    #[test]
    fn remembered_folders_are_buttons_and_a_missing_one_is_hidden() {
        let ws = testkit::scratch("startview-recent");
        std::fs::create_dir_all(ws.join("api")).unwrap();
        let mut app = app_with(sandbox(&ws));
        app.registry
            .push_recent_start_dir(SB, Some(std::path::Path::new("gone")));
        app.registry
            .push_recent_start_dir(SB, Some(std::path::Path::new("api")));
        app.registry.push_recent_start_dir(SB, None);
        app.open_start_view();
        let recent: Vec<Row> = (app.start_view_rows().into_iter())
            .filter(|r| matches!(r.row, Row::Recent(_)))
            .map(|r| r.row)
            .collect();
        assert_eq!(recent, vec![Row::Recent(Some("api".into()))]);
        let i = at(&app, &Row::Recent(Some("api".into())));
        app.start_view_activate(i);
        assert_eq!(app.registry.start_dir(SB), Some(PathBuf::from("api")));
        assert!(matches!(app.screen, Screen::StartOptions(_)));
        assert!(app
            .start_view_rows()
            .iter()
            .any(|r| r.row == Row::Recent(None)));
    }

    #[test]
    fn a_start_remembers_its_folder() {
        let ws = testkit::scratch("startview-remember");
        std::fs::create_dir_all(ws.join("api")).unwrap();
        let mut sb = sandbox(&ws);
        sb.start_dir = Some("api".into());
        let mut app = app_with(sb);
        app.start_now();
        assert_eq!(
            app.registry.recent_start_dirs(SB),
            vec![Some(PathBuf::from("api"))]
        );
        app.handoff = None;
        app.sandboxes[0].start_dir = Some("gone".into());
        app.start_now();
        let want = vec![None, Some(PathBuf::from("api"))];
        assert_eq!(app.registry.recent_start_dirs(SB), want);
    }

    #[test]
    fn enter_still_runs_when_a_refresh_adds_rows_above_run() {
        let ws = testkit::scratch("startview-settle");
        let mut sb = sandbox(&ws);
        sb.mcp_gateway = true;
        let mut app = app_with(sb);
        app.open_start_view();
        let before = view(&app).focus;
        app.skills = Some(store(&["a", "b", "c"]));
        app.sandboxes[0].mcp = Some(crate::sbx::McpGateway {
            mode: crate::sbx::McpMode::Static,
            servers: vec!["github".into()],
        });
        assert_ne!(at(&app, &Row::Run), before, "the refresh moved Run");
        let shown = |app: &App| {
            (["a", "b", "c"].iter())
                .map(|k| app.switches.shown(Scope::Sandbox(SB), k))
                .collect::<Vec<_>>()
        };
        let switches = shown(&app);
        app.on_key(KeyCode::Enter.into());
        assert!(matches!(app.handoff, Some(Handoff::Agent { ref name, .. }) if name == SB));
        assert_eq!(shown(&app), switches, "no skill switched");
    }

    #[test]
    fn a_click_focus_is_kept_through_a_refresh() {
        let ws = testkit::scratch("startview-settle-click");
        let mut app = app_with(sandbox(&ws));
        app.open_start_view();
        let close = at(&app, &Row::Close);
        app.click(crate::app::Hit::FormFocus(close));
        app.tick();
        app.skills = Some(store(&["a"]));
        app.tick();
        assert_eq!(view(&app).focus, at(&app, &Row::Close));
    }

    #[test]
    fn an_unreadable_store_shows_why_instead_of_an_empty_list() {
        let ws = testkit::scratch("startview-unread-ws");
        let state = testkit::scratch("startview-unread-state");
        let mut app = app_with(sandbox(&ws));
        app.mounts_state = state.clone();
        std::fs::write(folders::config_path(&state), "{ not json").unwrap();
        app.switches_error = Some("switches.json: expected value".into());
        app.skills = Some(store(&["lint"]));
        let rows = rows_of(&app);
        let folders = (rows.iter())
            .find(|r| r.row == Row::Unread(Target::Folders))
            .expect("the folders' read error");
        assert_eq!(folders.heading, Some(FOLDERS));
        assert!(!folders.meta.is_empty());
        let skills = (rows.iter())
            .find(|r| r.row == Row::Unread(Target::Skills))
            .expect("the switches' read error");
        assert!(skills.meta.contains("expected value"), "{}", skills.meta);
        assert!(!rows
            .iter()
            .any(|r| matches!(r.row, Row::Skill(_) | Row::Folder(_))));

        app.open_start_view();
        app.switches_error = Some("switches.json: expected value".into());
        let i = at(&app, &Row::Unread(Target::Folders));
        app.start_view_activate(i);
        assert!(
            matches!(app.screen, Screen::SandboxFolders(_)),
            "{:?}",
            app.screen
        );
    }

    #[test]
    fn create_and_start_remembers_the_chosen_folder() {
        let mut app = app_with(sandbox(&testkit::scratch("startview-create")));
        let made = |start_dir: Option<&str>| crate::app::Registered {
            name: "fresh".into(),
            label: "Fresh".into(),
            clone: false,
            skills: None,
            start_dir: start_dir.map(PathBuf::from),
            static_mcp: Vec::new(),
            extra_folders: Vec::new(),
            store_skills: Default::default(),
            folders: Default::default(),
            page_size: None,
        };
        let only_create = PostJob {
            register: Some(made(Some("web"))),
            ..Default::default()
        };
        app.apply_post(&only_create);
        assert!(app.registry.recent_start_dirs("fresh").is_empty());
        let started = PostJob {
            register: Some(made(Some("api"))),
            attach: Some("fresh".into()),
            ..Default::default()
        };
        app.apply_post(&started);
        assert!(app.handoff.is_some());
        assert_eq!(
            app.registry.recent_start_dirs("fresh"),
            vec![Some(PathBuf::from("api"))]
        );
    }

    #[test]
    fn a_link_opens_the_full_screen_and_its_close_comes_back() {
        let ws = testkit::scratch("startview-link");
        let mut app = app_with(sandbox(&ws));
        app.open_start_view();
        app.on_key(KeyCode::Char('t').into());
        assert!(matches!(app.screen, Screen::SandboxMcp(_)));
        app.on_key(KeyCode::Esc.into());
        assert!(matches!(app.screen, Screen::StartOptions(_)));
    }
}
