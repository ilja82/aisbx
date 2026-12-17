//! The deprecated ways that still work, one function per item, named after its id in
//! `docs/deprecations.md`. Removing an item is: delete its functions, their calls, their tests
//! and its row there.

/// `skill-repos`: the line `aisbx skill-repo` and `aisbx skill` print on stderr, once per run.
pub fn skill_repos_warning(command: &str) -> String {
    format!(
        "aisbx: `aisbx {command}` is deprecated: add the repository on Skills (K) with a, or \
         with `sbx skills add REPO` and `aisbx skills update --track REPO`, then switch its skills \
         on with `aisbx skills on` (or K); see docs/deprecations.md#skill-repos"
    )
}

/// `skill-repos`: the line `aisbx up --skill` prints on stderr, once per run.
pub fn skill_repos_up_warning() -> String {
    "aisbx: `aisbx up --skill` is deprecated: use `--skill-on SKILL` for a skill of the shared \
     store (`sbx skills add REPO` puts it there); see docs/deprecations.md#skill-repos"
        .to_string()
}

/// `skill-repos`: the line the dashboard's Repo skills screens show under their title.
pub const SKILL_REPOS_SCREEN: &str = "Deprecated: skill repositories make way for the shared \
     skills store. Add the skills there (K, then Add from a Git repository) and switch them on.";

/// `skill-repos`: the title words of the rows that open those screens.
pub const SKILL_REPOS_ROW: &str = "Repo skills (deprecated)";

/// `skill-repos`: whether a `skill` command line is aisbx's own pre-start sync, which warns
/// nothing: the dashboard and `aisbx run` call it, not a person.
pub fn skill_repos_quiet(args: &[String]) -> bool {
    args.first().map(String::as_str) == Some("sync") && args.iter().any(|a| a == "--start")
}

/// `host-skills`: the line `aisbx up --kit host-skills` prints on stderr, once per run; `None` for
/// kits without it.
pub fn host_skills_warning(addons: &[String]) -> Option<String> {
    addons.iter().any(|a| a == crate::kits::HOST_SKILLS).then(|| {
        "aisbx: the host-skills kit is deprecated: import your skills into the shared store with \
         `sbx skills import` (or Skills, K, in the dashboard) and switch them on with \
         `aisbx skills on --global SKILL`; see docs/deprecations.md#host-skills"
            .to_string()
    })
}

/// `kit-add-reuse`: the line `aisbx up --kit` prints on stderr, once per run, before it adds
/// `kits` to the existing sandbox `name` with `sbx kit add`, which sbx 0.56.0 deprecates.
pub fn kit_add_reuse_warning(name: &str, kits: &[&str]) -> String {
    format!(
        "aisbx: adding {} to the existing sandbox {name} is deprecated, as sbx deprecates `sbx \
         kit add`: run `aisbx rm {name}`, then `aisbx up` with every --kit; see \
         docs/deprecations.md#kit-add-reuse",
        kits.join(", ")
    )
}

/// `host-skills`: what the details pane says of a sandbox whose kits (`addons`) hold it, beside
/// the action that removes it (the kits editor); `None` for one without it.
pub fn host_skills_note(addons: &[String]) -> Option<&'static str> {
    addons
        .iter()
        .any(|a| a == crate::kits::HOST_SKILLS)
        .then_some(
            "host-skills is deprecated: import your skills on Skills and switch them on, then \
             remove the kit.",
        )
}

/// `host-skills`: what the status line says when the create wizard opens on the answers of a
/// create that had the kit, which it no longer ticks; `None` when they did not have it.
pub fn host_skills_prefill(saved: &[String]) -> Option<&'static str> {
    saved
        .iter()
        .any(|a| a == crate::kits::HOST_SKILLS)
        .then_some(
            "prefilled with the settings of your last sandbox, without host-skills: it is \
             deprecated — import your skills on Skills (K) instead",
        )
}

/// `step-protocol`: the last step protocol version, which `aisbx step --protocol` prints and
/// `aisbx doctor --json` reports as `step_protocol`.
#[deprecated(note = "there are no step protocol versions; docs/deprecations.md#step-protocol")]
pub const STEP_PROTOCOL: u32 = 2;

/// `step-protocol`: the spec `protocol` values that still run.
const STEP_PROTOCOL_SPECS: [u32; 2] = [1, 2];

/// `step-protocol`: whether a spec's `protocol` still runs. `None` (no field) always does.
pub fn step_protocol_spec(protocol: Option<u32>) -> Result<(), String> {
    match protocol {
        Some(p) if !STEP_PROTOCOL_SPECS.contains(&p) => Err(format!(
            "protocol {p} is not one this aisbx speaks ({STEP_PROTOCOL_SPECS:?}); the field is \
             deprecated: remove it (docs/deprecations.md#step-protocol)"
        )),
        _ => Ok(()),
    }
}

/// `step-protocol`: the line a spec with `protocol` prints on stderr, once per run; `None` for a
/// spec without it.
pub fn step_protocol_spec_warning(protocol: Option<u32>) -> Option<String> {
    protocol.map(|p| {
        format!(
            "aisbx: the spec field `protocol` ({p}) is deprecated and ignored: the step runs by \
             the current rules; remove the field; see docs/deprecations.md#step-protocol"
        )
    })
}

/// `step-protocol`: `aisbx step --protocol` prints [`STEP_PROTOCOL`] on stdout and one warning on
/// stderr.
pub(crate) fn step_protocol_flag() -> crate::headless::Outcome {
    eprintln!(
        "aisbx: `aisbx step --protocol` is deprecated: there are no step protocol versions; stop \
         pinning it; see docs/deprecations.md#step-protocol"
    );
    #[allow(deprecated)]
    let version = STEP_PROTOCOL;
    println!("{version}");
    Ok(0)
}

/// `step-protocol`: `report.json` carries the spec's `protocol` back, as it did; nothing for a
/// spec without it.
pub fn step_protocol_report(doc: &mut serde_json::Value, protocol: Option<u32>) {
    if let Some(p) = protocol {
        doc["protocol"] = p.into();
    }
}

/// `step-protocol`: the exit code of a step refused because as many steps as may run at once run
/// already. A spec with `protocol` 1 keeps its old [`crate::step::EXIT_REFUSED`].
pub fn step_protocol_busy_exit(protocol: Option<u32>) -> u8 {
    match protocol {
        Some(1) => crate::step::EXIT_REFUSED,
        _ => crate::step::EXIT_BUSY,
    }
}

/// `step-protocol`: `aisbx doctor --json` keeps `step_protocol`.
pub fn step_protocol_doctor(doc: &mut serde_json::Value) {
    #[allow(deprecated)]
    let version = STEP_PROTOCOL;
    doc["step_protocol"] = version.into();
}

pub fn mcp_default_warning() -> String {
    "aisbx: note: a new sandbox now starts without MCP servers; pass `--mcp` to let the agent find \
     the host's servers as before, or `--no-mcp` to keep them off without this note; see \
     docs/deprecations.md#mcp-default"
        .to_string()
}

/// `accounts-default`: the line a create by `aisbx up` prints on stderr while the set `accounts`
/// applies by default; `None` when `--deny-set` or `--no-deny-set` names it.
pub fn accounts_default_note(deny_sets: &[String], no_deny_sets: &[String]) -> Option<String> {
    let named = |list: &[String]| list.iter().any(|n| n == crate::deny_sets::ACCOUNTS);
    (!named(deny_sets) && !named(no_deny_sets)).then(|| {
        "aisbx: note: a new sandbox now denies the account, connector and bridge hosts of the \
         deny set `accounts`; pass `--no-deny-set accounts` to reach them as before (`/login`, \
         claude.ai connectors), or `--deny-set accounts` to keep them closed without this note; \
         see docs/deprecations.md#accounts-default"
            .to_string()
    })
}

/// `companion-preapproval`: record *approved* for each undecided `companion.json` folder of `plan`
/// that a sandbox on the same workspace mounts already (`mounted`, as `sbx ls` reports its
/// folders) with at least the access the folder asks for, and return the warning to show once;
/// `None` when there was none.
pub fn companion_preapproval_record(
    file: &std::path::Path,
    plan: &crate::folders::Plan,
    mounted: &[(std::path::PathBuf, crate::folders::Access)],
) -> anyhow::Result<Option<String>> {
    let known: Vec<&crate::folders::CompanionFolder> = (plan.undecided.iter())
        .filter(|f| (mounted.iter()).any(|(path, access)| *path == f.path && *access >= f.access))
        .collect();
    if known.is_empty() {
        return Ok(None);
    }
    crate::companion_approvals::update(file, |a| {
        for f in &known {
            if a.get(f).is_none() {
                a.set(f, crate::companion_approvals::Decision::Approved);
            }
        }
    })?;
    let shown: Vec<String> = known.iter().map(|f| f.path.display().to_string()).collect();
    Ok(Some(format!(
        "aisbx: approved {} of {}, as a sandbox of this workspace mounts it already; change it \
         with `aisbx folders companion decline` or on F; see \
         docs/deprecations.md#companion-preapproval",
        shown.join(", "),
        known[0].companion.display()
    )))
}

/// `no-telemetry-env`: the environment variable sbx 0.57.0 retired. While it asks for telemetry
/// off and `telemetry.disabled` is not `true`, sbx refuses most commands.
const NO_TELEMETRY_ENV: &str = "SBX_NO_TELEMETRY";

/// `no-telemetry-env`: what [`no_telemetry_env_take`] found: `None` while unset, else whether it
/// asked for telemetry off.
static NO_TELEMETRY_ENV_FOUND: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();

/// `no-telemetry-env`: whether a value of `SBX_NO_TELEMETRY` asks for telemetry off, as sbx reads
/// it: every value but an empty one, `0` and `false`.
pub fn no_telemetry_env_asks_off(value: &std::ffi::OsStr) -> bool {
    let value = value.to_string_lossy();
    let value = value.trim();
    !(value.is_empty() || value == "0" || value.eq_ignore_ascii_case("false"))
}

/// `no-telemetry-env`: take the user's `SBX_NO_TELEMETRY` out of this process's environment, so
/// no `sbx` it starts sees it, and remember what it asked for. Call first in `main`, before any
/// thread starts.
pub fn no_telemetry_env_take() {
    let found = std::env::var_os(NO_TELEMETRY_ENV).map(|v| no_telemetry_env_asks_off(&v));
    if found.is_some() {
        std::env::remove_var(NO_TELEMETRY_ENV);
    }
    let _ = NO_TELEMETRY_ENV_FOUND.set(found);
}

/// `no-telemetry-env`: what [`no_telemetry_env_take`] found in this run.
pub fn no_telemetry_env_found() -> Option<bool> {
    NO_TELEMETRY_ENV_FOUND.get().copied().flatten()
}

/// `no-telemetry-env`: whether aisbx saves `telemetry.disabled true` for the variable, sbx's own
/// upgrade step: it asked for telemetry off (`found`) and the setting is not `true` yet.
pub fn no_telemetry_env_turns_off(found: Option<bool>, telemetry: &crate::sbx::Setting) -> bool {
    found == Some(true)
        && telemetry.key == crate::sbx::TELEMETRY_DISABLED
        && telemetry.value != serde_json::Value::Bool(true)
}

/// `no-telemetry-env`: the line a headless run prints on stderr, once per run; `None` without the
/// variable.
pub fn no_telemetry_env_warning(found: Option<bool>) -> Option<&'static str> {
    match found? {
        true => Some(
            "aisbx: SBX_NO_TELEMETRY no longer works with sbx 0.57.0: aisbx keeps \
             telemetry.disabled true instead; remove the variable; see \
             docs/deprecations.md#no-telemetry-env",
        ),
        false => Some(
            "aisbx: SBX_NO_TELEMETRY no longer works with sbx 0.57.0, and aisbx ignores it: \
             telemetry.disabled decides; remove the variable; see \
             docs/deprecations.md#no-telemetry-env",
        ),
    }
}

/// `no-telemetry-env`: the dashboard's status line for the variable; `None` without it.
pub fn no_telemetry_env_status(found: Option<bool>) -> Option<&'static str> {
    match found? {
        true => {
            Some("SBX_NO_TELEMETRY is retired: telemetry.disabled is true; remove the variable")
        }
        false => Some("SBX_NO_TELEMETRY is retired and ignored; remove the variable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_telemetry_env_reads_its_values_as_sbx_does() {
        use std::ffi::OsStr;
        for off in ["1", "true", "yes", " 1 "] {
            assert!(no_telemetry_env_asks_off(OsStr::new(off)), "{off:?}");
        }
        for on in ["", " ", "0", "false", "FALSE"] {
            assert!(!no_telemetry_env_asks_off(OsStr::new(on)), "{on:?}");
        }
    }

    #[test]
    fn no_telemetry_env_leaves_the_environment_and_is_remembered() {
        std::env::set_var(NO_TELEMETRY_ENV, "1");
        no_telemetry_env_take();
        assert_eq!(
            std::env::var_os(NO_TELEMETRY_ENV),
            None,
            "no sbx child sees it"
        );
        assert_eq!(no_telemetry_env_found(), Some(true));
    }

    #[test]
    fn no_telemetry_env_saves_the_setting_only_where_it_asked_for_off() {
        use crate::sbx::{Setting, TELEMETRY_DISABLED};
        let at = |value: bool, source: &str| Setting {
            source: source.into(),
            ..crate::testkit::bool_setting(TELEMETRY_DISABLED, value)
        };
        assert!(no_telemetry_env_turns_off(
            Some(true),
            &at(false, "default")
        ));
        assert!(
            no_telemetry_env_turns_off(Some(true), &at(false, "override")),
            "sbx refuses the variable beside a stored false"
        );
        assert!(!no_telemetry_env_turns_off(
            Some(true),
            &at(true, "override")
        ));
        assert!(!no_telemetry_env_turns_off(
            Some(false),
            &at(false, "default")
        ));
        assert!(!no_telemetry_env_turns_off(None, &at(false, "default")));
        let other = Setting {
            key: crate::sbx::CLIPBOARD_TEXT_COPY.into(),
            ..at(false, "default")
        };
        assert!(!no_telemetry_env_turns_off(Some(true), &other));
    }

    #[test]
    fn no_telemetry_env_warns_with_its_replacement() {
        assert_eq!(no_telemetry_env_warning(None), None);
        assert_eq!(no_telemetry_env_status(None), None);
        for found in [true, false] {
            let line = no_telemetry_env_warning(Some(found)).unwrap();
            assert!(line.starts_with("aisbx: "), "{line}");
            assert!(line.contains("telemetry.disabled"), "{line}");
            assert!(
                line.contains("docs/deprecations.md#no-telemetry-env"),
                "{line}"
            );
            assert!(!line.contains("  "), "{line}");
            let status = no_telemetry_env_status(Some(found)).unwrap();
            assert!(status.chars().count() <= 77, "{status}");
        }
    }

    #[test]
    fn companion_preapproval_approves_only_what_a_sandbox_mounts_already() {
        use crate::companion_approvals as approvals;
        use crate::folders;
        let root = crate::testkit::scratch("compat-preapproval");
        let ws = root.join("proj-dev");
        for d in ["proj-dev", "proj", "kb"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(
            ws.join(folders::COMPANION_FILE),
            r#"{"public": "../proj", "related": [{"path": "../kb", "access": "write"}]}"#,
        )
        .unwrap();
        let state = root.join("state");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(
            state.join(folders::CONFIG_FILE),
            r#"{"version": 1, "folders": []}"#,
        )
        .unwrap();
        let file = approvals::path(&state);
        assert!(!file.exists());
        let before = folders::plan(&ws, &[], None, &approvals::load(&file).unwrap());
        let proj = before.undecided[0].path.clone();
        let kb = before.undecided[1].path.clone();
        let (read, write) = (folders::Access::Read, folders::Access::Write);
        assert_eq!(before.undecided[0].access, write, "the public repo");
        assert_eq!(
            companion_preapproval_record(&file, &before, &[(proj.clone(), read)]).unwrap(),
            None,
            "a read-only mount does not approve a read-write folder"
        );
        assert!(!file.exists(), "nothing recorded");
        let warned =
            companion_preapproval_record(&file, &before, &[(proj.clone(), write)]).unwrap();
        let warned = warned.expect("one warning");
        assert!(warned.contains(&proj.display().to_string()), "{warned}");
        assert!(warned.contains("docs/deprecations.md#companion-preapproval"));
        let after = folders::plan(&ws, &[], None, &approvals::load(&file).unwrap());
        assert_eq!(after.folders.len(), 1);
        assert_eq!(after.undecided.len(), 1);
        assert!(after.blocked().is_some());
        assert_eq!(
            companion_preapproval_record(&file, &after, &[(proj, write), (kb.clone(), read)])
                .unwrap(),
            None,
            "the related repo asks for read-write: {kb:?}"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn step_protocol_keeps_the_old_values_and_names_the_row() {
        assert_eq!(step_protocol_spec(None), Ok(()));
        assert_eq!(step_protocol_spec(Some(1)), Ok(()));
        assert_eq!(step_protocol_spec(Some(2)), Ok(()));
        for bad in [0, 3, 75] {
            let err = step_protocol_spec(Some(bad)).unwrap_err();
            assert!(
                err.starts_with(&format!("protocol {bad} is not one")),
                "{err}"
            );
            assert!(
                err.ends_with("(docs/deprecations.md#step-protocol)"),
                "{err}"
            );
            assert!(!err.contains("  "), "{err}");
        }
        assert_eq!(step_protocol_spec_warning(None), None);
        let line = step_protocol_spec_warning(Some(2)).expect("a warning");
        assert!(
            line.starts_with("aisbx: the spec field `protocol` (2)"),
            "{line}"
        );
        assert!(
            line.ends_with("docs/deprecations.md#step-protocol"),
            "{line}"
        );
        assert!(!line.contains("  "), "{line}");

        let mut doc = serde_json::json!({"ok": true});
        step_protocol_report(&mut doc, None);
        assert_eq!(doc, serde_json::json!({"ok": true}));
        step_protocol_report(&mut doc, Some(1));
        assert_eq!(doc["protocol"], 1);
        let mut doctor = serde_json::json!({});
        step_protocol_doctor(&mut doctor);
        assert_eq!(doctor["step_protocol"], 2);
    }

    #[test]
    fn step_protocol_1_keeps_exit_3_when_the_host_is_busy() {
        assert_eq!(step_protocol_busy_exit(Some(1)), 3);
        assert_eq!(step_protocol_busy_exit(Some(2)), 5);
        assert_eq!(step_protocol_busy_exit(None), 5);
    }

    #[test]
    fn kit_add_reuse_warning_names_the_kits_the_replacement_and_the_row() {
        let line = kit_add_reuse_warning("box", &["rtk", "jdk25"]);
        assert!(
            line.starts_with("aisbx: adding rtk, jdk25 to the existing sandbox box"),
            "{line}"
        );
        assert!(line.contains("`aisbx rm box`, then `aisbx up`"), "{line}");
        assert!(!line.contains("  "), "{line}");
        assert!(
            line.ends_with("docs/deprecations.md#kit-add-reuse"),
            "{line}"
        );
    }

    #[test]
    fn mcp_default_warning_names_the_flag_and_the_row() {
        let line = mcp_default_warning();
        assert!(line.starts_with("aisbx: "), "{line}");
        assert!(line.contains("`--mcp`"), "{line}");
        assert!(
            line.contains("`--no-mcp` to keep them off without this note"),
            "{line}"
        );
        assert!(!line.contains("  "), "{line}");
        assert!(line.ends_with("docs/deprecations.md#mcp-default"), "{line}");
    }

    #[test]
    fn accounts_default_note_names_the_opt_out_and_the_row() {
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let line = accounts_default_note(&words(&["github"]), &[]).expect("a note");
        assert!(line.starts_with("aisbx: note: "), "{line}");
        assert!(line.contains("`--no-deny-set accounts`"), "{line}");
        assert!(!line.contains("  "), "{line}");
        assert!(
            line.ends_with("docs/deprecations.md#accounts-default"),
            "{line}"
        );
        assert_eq!(accounts_default_note(&words(&["accounts"]), &[]), None);
        assert_eq!(accounts_default_note(&[], &words(&["accounts"])), None);
    }

    #[test]
    fn host_skills_lines_name_the_replacement_and_the_row() {
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let with = words(&["rtk", "host-skills"]);
        let line = host_skills_warning(&with).expect("a warning");
        assert!(
            line.starts_with("aisbx: the host-skills kit is deprecated"),
            "{line}"
        );
        assert!(line.contains("`sbx skills import`"), "{line}");
        assert!(line.contains("`aisbx skills on --global SKILL`"), "{line}");
        assert!(line.ends_with("docs/deprecations.md#host-skills"), "{line}");
        assert!(!line.contains("  "), "{line}");
        for other in [words(&["rtk"]), words(&["host-skills-old"]), Vec::new()] {
            assert_eq!(host_skills_warning(&other), None, "{other:?}");
            assert_eq!(host_skills_note(&other), None, "{other:?}");
            assert_eq!(host_skills_prefill(&other), None, "{other:?}");
        }
        let note = host_skills_note(&with).expect("a note");
        assert!(note.starts_with("host-skills is deprecated"), "{note}");
        assert!(!note.contains("  "), "{note}");
        let prefill = host_skills_prefill(&with).expect("a status line");
        assert!(prefill.starts_with(crate::create::PREFILLED), "{prefill}");
        assert!(prefill.ends_with("on Skills (K) instead"), "{prefill}");
        assert!(!prefill.contains("  "), "{prefill}");
    }

    #[test]
    fn skill_repos_warnings_name_the_replacement_and_the_row() {
        for line in [skill_repos_warning("skill-repo"), skill_repos_up_warning()] {
            assert!(line.starts_with("aisbx: `aisbx "), "{line}");
            assert!(line.contains("sbx skills add REPO"), "{line}");
            assert!(line.ends_with("docs/deprecations.md#skill-repos"), "{line}");
        }
        assert!(skill_repos_warning("skill").contains("`aisbx skill` is deprecated"));
        assert!(skill_repos_up_warning().contains("--skill-on SKILL"));
        assert!(SKILL_REPOS_SCREEN.starts_with("Deprecated: "));
        assert!(SKILL_REPOS_ROW.ends_with("(deprecated)"));
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(skill_repos_quiet(&words(&["sync", "--start", "box"])));
        assert!(!skill_repos_quiet(&words(&["sync", "box"])));
        assert!(!skill_repos_quiet(&words(&["add", "box", "--start"])));
        assert!(!skill_repos_quiet(&[]));
    }
}
