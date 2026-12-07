//! The requests a kit's harness is refused on every run, as its [`crate::kits::EXPECTED_FILE`]
//! names them, and the one matcher that tells such a refused log row from the others: the step
//! report and the dashboard's network log both call [`explain`].

use crate::kits::Kit;
use crate::step::{deny_pattern, DenyPattern};

/// One line of a kit's [`crate::kits::EXPECTED_FILE`]: a host as `deny_hosts` writes one
/// (`github.com`, `*.example.com`, `**.example.com`, with an optional port), and an optional path
/// pattern after it (`chatgpt.com/backend-api/plugins/**`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedEntry {
    pub host: DenyPattern,
    /// The path pattern, with its leading `/`: `*` stands for any characters but `/`, `**` for
    /// any characters. `None`: every path of the host.
    pub path: Option<String>,
}

/// The kits of one sandbox or step with what each expects refused, in kit order.
pub type KitEntries = Vec<(String, Vec<ExpectedEntry>)>;

/// Parse one line of a [`crate::kits::EXPECTED_FILE`].
pub fn parse_entry(line: &str) -> Result<ExpectedEntry, String> {
    let line = line.trim();
    let (host, path) = match line.find('/') {
        Some(i) => (&line[..i], Some(&line[i..])),
        None => (line, None),
    };
    let host = deny_pattern(host)?;
    if let Some(p) = path {
        if p.chars().any(|c| c.is_whitespace() || c == '?' || c == '#') {
            return Err("a path has no spaces, query or fragment".into());
        }
    }
    Ok(ExpectedEntry {
        host,
        path: path.map(str::to_string),
    })
}

/// The entries of each kit that names any, in the order given.
pub fn kit_entries<'a>(kits: impl IntoIterator<Item = &'a Kit>) -> KitEntries {
    kits.into_iter()
        .filter(|k| !k.expected_blocked.is_empty())
        .map(|k| (k.name.clone(), k.expected_blocked.clone()))
        .collect()
}

impl ExpectedEntry {
    /// Whether a log row for `row_host` (`host` or `host:port`) with `row_path` is this entry. A
    /// path entry never matches a row without a path.
    pub fn matches(&self, row_host: &str, row_path: Option<&str>) -> bool {
        let (host, port) = split_port(row_host);
        if !self.host.matches(host, port) {
            return false;
        }
        match (&self.path, row_path) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(pattern), Some(path)) => {
                let path = path.split(['?', '#']).next().unwrap_or_default();
                glob(pattern.as_bytes(), path.as_bytes())
            }
        }
    }
}

/// The kit whose entry explains a refused row, the first in `kits` order; `None` leaves the row
/// unexplained.
pub fn explain<'k>(
    row_host: &str,
    row_path: Option<&str>,
    kits: &'k KitEntries,
) -> Option<&'k str> {
    kits.iter()
        .find(|(_, entries)| entries.iter().any(|e| e.matches(row_host, row_path)))
        .map(|(kit, _)| kit.as_str())
}

/// `host:port` -> (`host`, port); a row without a port has port 0, which only a portless entry
/// matches.
fn split_port(row_host: &str) -> (&str, u16) {
    let row_host = row_host.trim();
    match row_host.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => match port.parse::<u16>() {
            Ok(port) => (host, port),
            Err(_) => (row_host, 0),
        },
        _ => (row_host, 0),
    }
}

fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern {
        [] => text.is_empty(),
        [b'*', b'*', rest @ ..] => (0..=text.len()).any(|i| glob(rest, &text[i..])),
        [b'*', rest @ ..] => {
            let segment = text.iter().position(|&c| c == b'/').unwrap_or(text.len());
            (0..=segment).any(|i| glob(rest, &text[i..]))
        }
        [c, rest @ ..] => text.first() == Some(c) && glob(rest, &text[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kits(lines: &[(&str, &[&str])]) -> KitEntries {
        lines
            .iter()
            .map(|(kit, entries)| {
                let parsed = entries.iter().map(|l| parse_entry(l).unwrap()).collect();
                (kit.to_string(), parsed)
            })
            .collect()
    }

    #[test]
    fn a_host_entry_matches_the_host_without_port_or_case() {
        let k = kits(&[("codex-openai", &["github.com"])]);
        assert_eq!(explain("GitHub.com:443", None, &k), Some("codex-openai"));
        assert_eq!(explain("github.com", None, &k), Some("codex-openai"));
        assert_eq!(explain("github.com:80", None, &k), Some("codex-openai"));
        assert_eq!(explain("api.github.com:443", None, &k), None);
        assert_eq!(explain("notgithub.com:443", None, &k), None);
    }

    #[test]
    fn a_port_in_the_entry_matches_that_port_only() {
        let k = kits(&[("k", &["github.com:443"])]);
        assert_eq!(explain("github.com:443", None, &k), Some("k"));
        assert_eq!(explain("github.com:80", None, &k), None);
        assert_eq!(explain("github.com", None, &k), None);
    }

    #[test]
    fn wildcards_follow_deny_hosts() {
        let one = kits(&[("k", &["*.example.com"])]);
        assert_eq!(explain("a.example.com:443", None, &one), Some("k"));
        assert_eq!(explain("a.b.example.com:443", None, &one), None);
        assert_eq!(explain("example.com:443", None, &one), None);
        let deep = kits(&[("k", &["**.example.com"])]);
        assert_eq!(explain("a.example.com:443", None, &deep), Some("k"));
        assert_eq!(explain("a.b.example.com:443", None, &deep), Some("k"));
        assert_eq!(explain("example.com:443", None, &deep), None);
    }

    #[test]
    fn a_path_entry_needs_a_row_with_a_matching_path() {
        let k = kits(&[("codex-openai", &["chatgpt.com/backend-api/plugins/**"])]);
        let path = Some("/backend-api/plugins/list?x=1");
        assert_eq!(explain("chatgpt.com:443", path, &k), Some("codex-openai"));
        assert_eq!(
            explain("chatgpt.com:443", Some("/backend-api/codex"), &k),
            None
        );
        assert_eq!(explain("chatgpt.com:443", None, &k), None);
        let star = kits(&[("k", &["example.com/a/*/c"])]);
        assert_eq!(explain("example.com", Some("/a/b/c"), &star), Some("k"));
        assert_eq!(explain("example.com", Some("/a/b/x/c"), &star), None);
    }

    #[test]
    fn no_entry_leaves_a_row_unexplained() {
        assert_eq!(explain("github.com:443", None, &Vec::new()), None);
        assert_eq!(explain("github.com:443", None, &kits(&[("k", &[])])), None);
    }

    #[test]
    fn the_first_kit_that_explains_a_row_names_it() {
        let k = kits(&[
            ("a", &["example.org"]),
            ("b", &["github.com"]),
            ("c", &["github.com"]),
        ]);
        assert_eq!(explain("github.com:443", None, &k), Some("b"));
    }

    #[test]
    fn a_bad_line_says_why() {
        for bad in [
            "",
            "https://github.com",
            "git hub.com",
            "*.com",
            "a.com/x y",
            "a.com/x?q",
        ] {
            assert!(parse_entry(bad).is_err(), "{bad}");
        }
    }
}
