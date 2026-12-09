//! Named deny sets: host lists `aisbx up` denies at creation, by name (`--deny-set NAME`), and
//! the hosts each backend needs, which no set may close. See docs/network.md, *Deny sets*.

use crate::kits;
use crate::step::{deny_pattern, host_of, port_of};

/// A named list of hosts and patterns, each one `--deny-network` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DenySet {
    pub name: &'static str,
    pub hosts: &'static [&'static str],
    /// Whether the set leaves out the hosts the selected backend needs, instead of refusing them.
    pub minus_needed: bool,
}

/// The set `aisbx up` applies unless `--no-deny-set accounts` is given.
pub const ACCOUNTS: &str = "accounts";

pub const SETS: &[DenySet] = &[
    DenySet {
        name: ACCOUNTS,
        hosts: &[
            "claude.ai",
            "claude.com",
            "console.anthropic.com",
            "mcp-proxy.anthropic.com",
            "mcp-proxy-staging.anthropic.com",
            "bridge.claudeusercontent.com",
            "openai.com",
            "chatgpt.com",
            "www.chatgpt.com",
            "aiplatform.googleapis.com",
            "vertexai.googleapis.com",
        ],
        minus_needed: true,
    },
    DenySet {
        name: "github",
        hosts: &[
            "github.com",
            "**.github.com",
            "**.githubusercontent.com",
            "**.githubcopilot.com",
            "ghcr.io",
            "**.ghcr.io",
        ],
        minus_needed: false,
    },
];

/// The backends whose needed hosts are a fixed list, not their kit's runtime allows.
const FIXED_NEEDS: &[(&str, &[&str])] = &[(
    "claude-anthropic",
    &["api.anthropic.com", "platform.claude.com"],
)];

/// The backends whose kit opens GitHub without needing it: the set `github` may close it.
const GITHUB_OPTIONAL: &[&str] = &["opencode-litellm", "opencode-local"];

pub fn find(name: &str) -> Option<&'static DenySet> {
    SETS.iter().find(|s| s.name == name)
}

pub fn known() -> String {
    SETS.iter().map(|s| s.name).collect::<Vec<_>>().join(", ")
}

/// The hosts `backend` needs to work: a fixed list, else its kit's runtime allows (`kit_allows`)
/// plus `extra` (the connection's or engine's allow entry).
pub fn needed_for(backend: &str, kit_allows: &[String], extra: &[String]) -> Vec<String> {
    if let Some((_, hosts)) = FIXED_NEEDS.iter().find(|(b, _)| *b == backend) {
        return hosts.iter().map(|h| h.to_string()).collect();
    }
    let github = find("github").map(|s| s.hosts).unwrap_or_default();
    let optional = |h: &String| GITHUB_OPTIONAL.contains(&backend) && covered(github, h);
    let mut out: Vec<String> = Vec::new();
    for host in kit_allows.iter().chain(extra) {
        if !optional(host) && !out.contains(host) {
            out.push(host.clone());
        }
    }
    out
}

/// [`needed_for`] of a backend kit read from its folder.
pub fn needed_hosts(backend: &kits::Backend, extra: &[String]) -> Vec<String> {
    needed_for(
        &backend.kit.name,
        &kits::runtime_allows(&backend.kit.dir),
        extra,
    )
}

/// Whether one of `patterns` covers the needed `resource` (a host, `host:port`, or a kit's own
/// wildcard), by the step's `deny_hosts` rules.
fn covered(patterns: &[&str], resource: &str) -> bool {
    let host = host_of(resource);
    let port = port_of(resource).unwrap_or(443);
    patterns
        .iter()
        .any(|p| deny_pattern(p).is_ok_and(|p| p.matches(&host, port)))
}

/// The hosts of `set` for a backend that needs `needed`: a [`DenySet::minus_needed`] set leaves
/// those out.
pub fn hosts_for(set: &DenySet, needed: &[String]) -> Vec<String> {
    set.hosts
        .iter()
        .filter(|h| !set.minus_needed || !needed.iter().any(|n| covered(&[h], n)))
        .map(|h| h.to_string())
        .collect()
}

/// The refusal when a host of the named `set` would close one `backend` needs.
pub fn conflict(set: &DenySet, needed: &[String], backend: &str) -> Option<String> {
    let hosts = hosts_for(set, needed);
    hosts.iter().find_map(|host| {
        let hit = needed.iter().find(|n| covered(&[host], n))?;
        let what = match hit == host {
            true => String::new(),
            false => format!(" (it covers {hit})"),
        };
        Some(format!(
            "the deny set {} holds {host}{what}, which the backend {backend} needs; leave the \
             set out, or deny the hosts you want with --deny-network",
            set.name
        ))
    })
}

/// The create-time denies of `aisbx up`: the sets `names` names (`--deny-set`), and
/// [`ACCOUNTS`] unless `off` (`--no-deny-set`) names it, in the order of [`SETS`], each host once.
/// An unknown name, a name both given and taken off, or a named set that would close a host the
/// backend needs is an error.
pub fn resolve(
    names: &[String],
    off: &[String],
    backend: &str,
    needed: &[String],
) -> Result<Vec<String>, String> {
    for (flag, name) in
        (names.iter().map(|n| ("--deny-set", n))).chain(off.iter().map(|n| ("--no-deny-set", n)))
    {
        if find(name).is_none() {
            return Err(format!(
                "{flag} {name:?}: no such deny set — one of: {}",
                known()
            ));
        }
    }
    if let Some(both) = names.iter().find(|n| off.contains(n)) {
        return Err(format!(
            "--deny-set {both} and --no-deny-set {both} exclude each other"
        ));
    }
    let mut out: Vec<String> = Vec::new();
    for set in SETS {
        let named = names.iter().any(|n| n == set.name);
        let default = set.name == ACCOUNTS && !off.iter().any(|n| n == set.name);
        if !named && !default {
            continue;
        }
        if named {
            if let Some(refusal) = conflict(set, needed, backend) {
                return Err(refusal);
            }
        }
        for host in hosts_for(set, needed) {
            if !out.contains(&host) {
                out.push(host);
            }
        }
    }
    Ok(out)
}

/// `deny_network` with `hosts` appended, leaving out each one it already names (in any case).
pub fn merge(deny_network: &[String], hosts: &[String]) -> Vec<String> {
    let mut out = deny_network.to_vec();
    for host in hosts {
        if !out.iter().any(|d| d.eq_ignore_ascii_case(host)) {
            out.push(host.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kits::Catalog;

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    fn needed(backend: &str) -> Vec<String> {
        let catalog = Catalog::load().unwrap();
        needed_hosts(catalog.backend(backend).expect(backend), &[])
    }

    fn set(name: &str) -> &'static DenySet {
        find(name).expect(name)
    }

    #[test]
    fn the_sets_hold_the_listed_hosts_and_every_host_parses() {
        assert_eq!(
            SETS.iter().map(|s| s.name).collect::<Vec<_>>(),
            [ACCOUNTS, "github"]
        );
        assert_eq!(
            set("github").hosts,
            [
                "github.com",
                "**.github.com",
                "**.githubusercontent.com",
                "**.githubcopilot.com",
                "ghcr.io",
                "**.ghcr.io"
            ]
        );
        for host in [
            "github.com",
            "api.github.com",
            "ghcr.io",
            "pkg-containers.ghcr.io",
        ] {
            assert!(
                (set("github").hosts.iter())
                    .any(|h| crate::step::deny_pattern(h).unwrap().matches(host, 443)),
                "{host}"
            );
        }
        for host in [
            "claude.ai",
            "claude.com",
            "console.anthropic.com",
            "mcp-proxy.anthropic.com",
            "mcp-proxy-staging.anthropic.com",
            "bridge.claudeusercontent.com",
            "openai.com",
            "chatgpt.com",
            "www.chatgpt.com",
            "aiplatform.googleapis.com",
            "vertexai.googleapis.com",
        ] {
            assert!(set(ACCOUNTS).hosts.contains(&host), "{host}");
        }
        for s in SETS {
            for host in s.hosts {
                assert!(deny_pattern(host).is_ok(), "{host}");
            }
        }
    }

    #[test]
    fn claude_anthropic_needs_only_the_api_and_the_token_endpoint() {
        assert_eq!(
            needed("claude-anthropic"),
            ["api.anthropic.com", "platform.claude.com"]
        );
        let all = resolve(&[], &[], "claude-anthropic", &needed("claude-anthropic")).unwrap();
        assert_eq!(all, set(ACCOUNTS).hosts);
    }

    #[test]
    fn accounts_leaves_out_every_host_codex_and_agy_open() {
        for backend in ["codex-openai", "agy"] {
            let catalog = Catalog::load().unwrap();
            let dir = &catalog.backend(backend).unwrap().kit.dir;
            let allows = kits::runtime_allows(dir);
            assert!(!allows.is_empty(), "{backend}");
            let need = needed(backend);
            assert_eq!(need, allows, "{backend}");
            let hosts = resolve(&[], &[], backend, &need).unwrap();
            for host in &hosts {
                assert!(!allows.contains(host), "{backend}: {host}");
            }
            let named = resolve(&words(&[ACCOUNTS]), &[], backend, &need).unwrap();
            assert_eq!(named, hosts, "{backend}");
        }
        let codex = resolve(&[], &[], "codex-openai", &needed("codex-openai")).unwrap();
        assert!(!codex.contains(&"chatgpt.com".to_string()));
        assert!(!codex.contains(&"openai.com".to_string()));
        assert!(codex.contains(&"www.chatgpt.com".to_string()));
        assert!(codex.contains(&"claude.ai".to_string()));
        let agy = resolve(&[], &[], "agy", &needed("agy")).unwrap();
        assert!(agy.contains(&"aiplatform.googleapis.com".to_string()));
    }

    #[test]
    fn other_backends_need_their_kit_and_their_connection() {
        let need = needed_for(
            "pi-litellm",
            &words(&["registry.npmjs.org"]),
            &words(&["gateway.example:443"]),
        );
        assert_eq!(need, ["registry.npmjs.org", "gateway.example:443"]);
        let local = needed_for("claude-local", &[], &words(&["localhost:11434"]));
        assert_eq!(local, ["localhost:11434"]);
    }

    #[test]
    fn the_default_and_the_opt_out() {
        let need = needed("claude-anthropic");
        let off = resolve(&[], &words(&[ACCOUNTS]), "claude-anthropic", &need).unwrap();
        assert!(off.is_empty(), "{off:?}");
        let github = resolve(
            &words(&["github"]),
            &words(&[ACCOUNTS]),
            "claude-anthropic",
            &need,
        )
        .unwrap();
        assert_eq!(github, set("github").hosts);
    }

    #[test]
    fn github_adds_its_patterns_once_each_with_and_without_the_default() {
        let need = needed("claude-anthropic");
        for off in [Vec::new(), words(&[ACCOUNTS])] {
            let names = words(&["github", "github"]);
            let hosts = resolve(&names, &off, "claude-anthropic", &need).unwrap();
            for pattern in set("github").hosts {
                let n = hosts.iter().filter(|h| h == pattern).count();
                assert_eq!(n, 1, "{pattern} in {hosts:?}");
            }
            let merged = merge(&words(&["GitHub.com", "example.com"]), &hosts);
            assert_eq!(merged[..2], words(&["GitHub.com", "example.com"]));
            assert_eq!(
                merged
                    .iter()
                    .filter(|h| h.eq_ignore_ascii_case("github.com"))
                    .count(),
                1
            );
            assert_eq!(merged.len(), 1 + hosts.len());
        }
    }

    #[test]
    fn an_unknown_set_names_the_known_ones() {
        for (names, off) in [
            (words(&["nope"]), Vec::new()),
            (Vec::new(), words(&["nope"])),
        ] {
            let e = resolve(&names, &off, "claude-anthropic", &[]).unwrap_err();
            assert!(e.contains("\"nope\""), "{e}");
            assert!(e.ends_with("one of: accounts, github"), "{e}");
        }
        let e = resolve(
            &words(&["github"]),
            &words(&["github"]),
            "claude-anthropic",
            &[],
        )
        .unwrap_err();
        assert!(e.contains("exclude each other"), "{e}");
    }

    #[test]
    fn a_named_set_that_closes_a_needed_host_is_refused() {
        let chat = DenySet {
            name: "chat",
            hosts: &["example.org", "chatgpt.com"],
            minus_needed: false,
        };
        let e = conflict(&chat, &needed("codex-openai"), "codex-openai").unwrap();
        assert!(e.starts_with("the deny set chat holds chatgpt.com,"), "{e}");
        assert!(e.contains("the backend codex-openai needs"), "{e}");
        assert!(!e.contains("  "), "{e}");

        let wide = DenySet {
            name: "anthropic",
            hosts: &["**.anthropic.com"],
            minus_needed: false,
        };
        let need = needed("claude-anthropic");
        let e = conflict(&wide, &need, "claude-anthropic").unwrap();
        assert!(
            e.starts_with(
                "the deny set anthropic holds **.anthropic.com (it covers api.anthropic.com),"
            ),
            "{e}"
        );
        assert!(e.contains("claude-anthropic"), "{e}");
        assert_eq!(
            conflict(&wide, &needed("codex-openai"), "codex-openai"),
            None
        );

        let port = DenySet {
            name: "engine",
            hosts: &["localhost"],
            minus_needed: false,
        };
        let local = needed_for("claude-local", &[], &words(&["localhost:11434"]));
        assert!(conflict(&port, &local, "claude-local").is_some());
    }

    #[test]
    fn github_is_allowed_on_opencode_and_refused_where_a_kit_needs_it() {
        for backend in ["opencode-litellm", "opencode-local"] {
            let need = needed(backend);
            assert!(!need.iter().any(|h| h.contains("github")), "{need:?}");
            let hosts = resolve(&words(&["github"]), &[], backend, &need).unwrap();
            assert!(hosts.contains(&"**.githubusercontent.com".to_string()));
        }
        let need = needed_for("pi-litellm", &words(&["api.github.com"]), &[]);
        let e = resolve(&words(&["github"]), &[], "pi-litellm", &need).unwrap_err();
        assert!(
            e.contains("**.github.com (it covers api.github.com)"),
            "{e}"
        );
    }
}
