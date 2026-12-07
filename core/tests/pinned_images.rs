use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("core/ sits in the repository root")
        .to_path_buf()
}

fn dockerfiles(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for kit in fs::read_dir(root.join("kits")).unwrap().map(Result::unwrap) {
        if !kit.path().is_dir() {
            continue;
        }
        for entry in fs::read_dir(kit.path()).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "dockerfile") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

fn is_digest_pinned(reference: &str) -> bool {
    let Some((name, digest)) = reference.split_once("@sha256:") else {
        return false;
    };
    let tagged = name
        .rsplit_once(':')
        .is_some_and(|(image, tag)| !image.is_empty() && !tag.is_empty() && !tag.contains('/'));
    tagged
        && digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_exact_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn instructions(text: &str) -> Vec<(usize, String)> {
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut open = false;
    for (i, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if open {
            if !trimmed.starts_with('#') {
                let last = out.last_mut().unwrap();
                last.1.push(' ');
                last.1.push_str(trimmed.trim_end_matches('\\'));
            }
        } else if trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        } else {
            out.push((i + 1, trimmed.trim_end_matches('\\').to_string()));
        }
        if !trimmed.starts_with('#') {
            open = trimmed.ends_with('\\');
        }
    }
    out
}

fn unquote(word: &str) -> &str {
    word.trim_matches(|c| c == '"' || c == '\'')
}

fn resolve<'a>(value: &'a str, vars: &'a HashMap<String, String>) -> Option<&'a str> {
    let name = value
        .strip_prefix("${")
        .and_then(|v| v.strip_suffix('}'))
        .or_else(|| value.strip_prefix('$'));
    match name {
        Some(name) => vars.get(name).map(String::as_str),
        None => Some(value),
    }
}

fn package_version(spec: &str) -> Option<&str> {
    let at = spec.rfind('@').filter(|&i| i > 0)?;
    Some(&spec[at + 1..])
}

fn npm_packages(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut words = command.split_whitespace().peekable();
    while let Some(word) = words.next() {
        if word != "npm" || !matches!(words.peek(), Some(&"install") | Some(&"i")) {
            continue;
        }
        words.next();
        while let Some(&next) = words.peek() {
            if matches!(next, "&&" | "||" | ";" | "|") {
                break;
            }
            words.next();
            let word = next.trim_end_matches(';');
            if word == "--prefix" {
                words.next();
            } else if !word.starts_with('-') {
                out.push(unquote(word).to_string());
            }
            if word.len() < next.len() {
                break;
            }
        }
    }
    out
}

fn build_script_versions(command: &str) -> Vec<Option<String>> {
    let words: Vec<&str> = command.split_whitespace().collect();
    words
        .windows(2)
        .enumerate()
        .filter(|(_, w)| w[0].ends_with("update.sh") && w[1] == "build")
        .map(|(i, _)| {
            words
                .get(i + 2)
                .filter(|w| !matches!(**w, "&&" | "||" | ";"))
                .map(|w| unquote(w).to_string())
        })
        .collect()
}

fn unpinned_lines(text: &str) -> Vec<(usize, String)> {
    let mut bad = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if let Some(frontend) = line.strip_prefix("# syntax=") {
            if !is_digest_pinned(frontend.trim()) {
                bad.push((i + 1, format!("frontend without a digest: {line}")));
            }
        }
    }
    let mut stages: HashSet<String> = HashSet::new();
    let mut vars: HashMap<String, String> = HashMap::new();
    for (n, instruction) in instructions(text) {
        let (keyword, rest) = instruction
            .split_once(char::is_whitespace)
            .unwrap_or((instruction.as_str(), ""));
        match keyword.to_ascii_uppercase().as_str() {
            "FROM" => {
                let words: Vec<&str> = rest
                    .split_whitespace()
                    .filter(|w| !w.starts_with("--"))
                    .collect();
                let image = words.first().copied().unwrap_or("");
                let lower = image.to_ascii_lowercase();
                if lower != "scratch" && !stages.contains(&lower) && !is_digest_pinned(image) {
                    bad.push((n, format!("FROM without a digest: {instruction}")));
                }
                if let [_, as_kw, name, ..] = words.as_slice() {
                    if as_kw.eq_ignore_ascii_case("as") {
                        stages.insert(name.to_ascii_lowercase());
                    }
                }
            }
            "ARG" | "ENV" => {
                for pair in rest.split_whitespace() {
                    if let Some((name, value)) = pair.split_once('=') {
                        vars.insert(name.to_string(), unquote(value).to_string());
                    }
                }
            }
            "RUN" => {
                for package in npm_packages(rest) {
                    let exact = package_version(&package)
                        .and_then(|v| resolve(v, &vars))
                        .is_some_and(is_exact_version);
                    if !exact {
                        bad.push((
                            n,
                            format!("npm install without an exact version: {package}"),
                        ));
                    }
                }
                for version in build_script_versions(rest) {
                    let exact = version
                        .as_deref()
                        .and_then(|v| resolve(v, &vars))
                        .is_some_and(is_exact_version);
                    if !exact {
                        bad.push((
                            n,
                            format!("update.sh build without an exact version: {instruction}"),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    bad
}

fn report(path: &str, bad: &[(usize, String)]) -> Vec<String> {
    bad.iter()
        .map(|(n, what)| format!("{path}:{n}: {what}"))
        .collect()
}

#[test]
fn every_shipped_kit_image_is_pinned() {
    let root = repo_root();
    let files = dockerfiles(&root);
    assert!(
        files.len() > 20,
        "found only {} kit Dockerfiles",
        files.len()
    );
    let mut bad = Vec::new();
    for path in files {
        let text = fs::read_to_string(&path).unwrap();
        let rel = path.strip_prefix(&root).unwrap().display().to_string();
        bad.extend(report(&rel, &unpinned_lines(&text)));
    }
    assert!(
        bad.is_empty(),
        "run python3 scripts/pin_images.py:\n{}",
        bad.join("\n")
    );
}

#[test]
fn the_model_fetch_recipe_is_pinned() {
    let recipe = format!("FROM {}\n", aisbx_core::model_fetch::FETCHER_IMAGE);
    let bad = unpinned_lines(&recipe);
    assert!(
        bad.is_empty(),
        "{}",
        report("core/src/model_fetch.rs (FETCHER_IMAGE)", &bad).join("\n")
    );
}

#[test]
fn pi_builds_the_version_it_is_given() {
    for kit in ["pi-litellm", "pi-local"] {
        let script = repo_root().join(format!("kits/{kit}/files/pi/update.sh"));
        let text = fs::read_to_string(&script).unwrap();
        let build = text
            .split("  build)")
            .nth(1)
            .and_then(|b| b.split(";;").next())
            .unwrap_or_else(|| panic!("{}: no build) branch", script.display()));
        assert!(
            build.contains("npm install -g --prefix \"$prefix\" \"$pkg@$version\""),
            "{}: {build}",
            script.display()
        );
    }
}

const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn an_unpinned_from_fails() {
    let bad = unpinned_lines("# A kit.\nFROM docker.io/sbx/shell-image:latest\nENV A=1\n");
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert_eq!(bad[0].0, 2);
    let bad = unpinned_lines("FROM docker.io/library/node:22-bookworm-slim AS build\n");
    assert_eq!(bad.len(), 1, "{bad:?}");
    let bad = unpinned_lines("FROM --platform=$BUILDPLATFORM docker.io/sbx/shell-image:latest\n");
    assert_eq!(bad.len(), 1, "{bad:?}");
    let short = format!(
        "FROM docker.io/sbx/shell-image:latest@sha256:{}\n",
        &DIGEST[..63]
    );
    assert_eq!(unpinned_lines(&short).len(), 1);
    let untagged = format!("FROM docker.io/sbx/shell-image@sha256:{DIGEST}\n");
    assert_eq!(
        unpinned_lines(&untagged).len(),
        1,
        "the tag stays for readers"
    );
}

#[test]
fn an_unpinned_frontend_fails() {
    let bad = unpinned_lines("# syntax=docker/dockerfile:1\nFROM scratch\n");
    assert_eq!(
        bad,
        [(
            1,
            "frontend without a digest: # syntax=docker/dockerfile:1".to_string()
        )]
    );
}

#[test]
fn an_unpinned_npm_install_fails() {
    for recipe in [
        "FROM scratch\nRUN npm install -g @openai/codex \\\n && npm cache clean --force\n",
        "FROM scratch\nRUN npm install -g @openai/codex@latest\n",
        "FROM scratch\nRUN npm install -g \"@opencode/cli@2\"\n",
        "FROM scratch\nENV V=2\nRUN npm install -g \"@opencode/cli@${V}\"\n",
        "FROM scratch\nRUN npm install -g \"@opencode/cli@${UNSET}\"\n",
        "FROM scratch\nRUN set -eu; \\\n    npm install --prefix \"$d/pkg\" --omit=optional \\\n      pkg; \\\n    true\n",
        "FROM scratch\nRUN sh /usr/local/lib/aisbx/pi/update.sh build\n",
        "FROM scratch\nRUN sh /usr/local/lib/aisbx/pi/update.sh build \"${PI_VERSION}\"\n",
    ] {
        let bad = unpinned_lines(recipe);
        assert_eq!(bad.len(), 1, "{recipe}: {bad:?}");
        let run = recipe.lines().position(|l| l.starts_with("RUN")).unwrap() + 1;
        assert_eq!(bad[0].0, run, "{recipe}");
    }
}

#[test]
fn pinned_recipes_pass() {
    let recipe = format!(
        "# syntax=docker/dockerfile:1@sha256:{DIGEST}\n\
         FROM docker.io/library/node:22-bookworm-slim@sha256:{DIGEST} AS build\n\
         ARG ACP_VERSION=0.113.0\n\
         RUN set -eu; \\\n\
         \x20   npm install --prefix \"$d/pkg\" --omit=optional --no-audit \\\n\
         \x20     \"@agentclientprotocol/claude-agent-acp@${{ACP_VERSION}}\"; \\\n\
         \x20   true\n\
         FROM scratch\n\
         COPY --from=build /out/ /\n\
         FROM build\n\
         FROM docker/sandbox-templates:claude-code-docker@sha256:{DIGEST}\n\
         ENV OPENCODE_LITELLM_VERSION=2\n\
         ARG OPENCODE_BUILD_VERSION=2.4.5\n\
         RUN npm install -g \"@opencode/cli@${{OPENCODE_BUILD_VERSION}}\" \\\n\
         \x20&& npm cache clean --force\n\
         RUN npm install -g pkg@1.2.3\n\
         ARG PI_VERSION=1.8.0\n\
         RUN sh /usr/local/lib/aisbx/pi/update.sh build \"${{PI_VERSION}}\"\n"
    );
    assert_eq!(unpinned_lines(&recipe), Vec::<(usize, String)>::new());
}
