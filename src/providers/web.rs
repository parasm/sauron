//! Quicklinks, alias-triggered web searches, fallbacks, typed URLs and paths.

use std::path::Path;

use crate::config::{Config, Quicklink};
use crate::platform::wording::{self, per_os};
use crate::search::{Action, ActionEntry, Icon, Item, Kind, Tone};

/// Percent-encodes everything except RFC 3986 unreserved characters.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Fills `{query}` (Sauron's shorthand) or Raycast-style `{argument …}` placeholders.
fn fill(url: &str, query: &str) -> String {
    if url.contains("{argument") {
        use sauron_snippets::placeholders::{Context, Encoding, Template};
        let template = Template::parse(url);
        let mut ctx = Context::new().with_encoding(Encoding::Percent).with_argument("argument1", query);
        for spec in template.arguments() {
            ctx = ctx.with_argument(spec.name, query);
        }
        template.render(&ctx).text
    } else {
        url.replace("{query}", &encode(query))
    }
}

fn takes_query(ql: &Quicklink) -> bool {
    ql.url.contains("{query}") || ql.url.contains("{argument")
}

/// Catalog entries for every quicklink (searchable by name or alias).
pub fn quicklink_items(links: &[Quicklink]) -> Vec<Item> {
    links
        .iter()
        .map(|ql| {
            let key = ql.alias.clone().unwrap_or_else(|| ql.name.to_lowercase());
            let mut item = Item::new(format!("ql:{key}"), ql.name.clone(), Kind::Quicklink, Icon::Glyph("🔗", Tone::Steel));
            item.alias = ql.alias.as_ref().map(|a| a.to_lowercase());
            if takes_query(ql) {
                let alias = ql.alias.clone().unwrap_or_else(|| ql.name.to_lowercase());
                item.subtitle = format!("Type “{alias} ” then your search");
                item.actions.push(ActionEntry::new("Search…", Action::SetQuery(format!("{alias} "))));
                item.actions.push(ActionEntry::new("Open Site", Action::Open(site_root(&ql.url))));
            } else {
                item.subtitle = ql.url.clone();
                item.actions.push(ActionEntry::new("Open", Action::Open(ql.url.clone())));
                item.actions.push(ActionEntry::new("Copy Link", Action::Copy(ql.url.clone())));
            }
            item.actions.push(ActionEntry::new("Reset Ranking", Action::ResetRanking(item.id.clone())));
            item
        })
        .collect()
}

fn site_root(url: &str) -> String {
    let after_scheme = url.find("://").map(|i| i + 3).unwrap_or(0);
    match url[after_scheme..].find('/') {
        Some(i) => url[..after_scheme + i].to_owned(),
        None => url.to_owned(),
    }
}

/// `yt lord of the rings` → "Search YouTube for “lord of the rings”".
pub fn alias_item(query: &str, links: &[Quicklink]) -> Option<Item> {
    let (head, rest) = query.trim_start().split_once(' ')?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    let head = head.to_lowercase();
    let ql = links.iter().find(|l| l.alias.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&head)) && takes_query(l))?;
    let url = fill(&ql.url, rest);
    Some(
        Item::new(format!("ql:{head}"), format!("Search {} for “{rest}”", ql.name), Kind::Quicklink, Icon::Glyph("🔎", Tone::Ember))
            .subtitle(url.clone())
            .action(ActionEntry::new("Open in Browser", Action::Open(url.clone())))
            .action(ActionEntry::new("Copy Link", Action::Copy(url))),
    )
}

/// "Search Google for …" items shown under everything else.
pub fn fallback_items(query: &str, cfg: &Config) -> Vec<Item> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    cfg.fallbacks
        .iter()
        .filter_map(|alias| cfg.quicklinks.iter().find(|l| l.alias.as_deref() == Some(alias.as_str())))
        .filter(|l| takes_query(l))
        .map(|ql| {
            let url = fill(&ql.url, q);
            Item::new(format!("dyn:fallback:{}", ql.name), format!("Search {} for “{q}”", ql.name), Kind::Web, Icon::Glyph("🔎", Tone::Steel))
                .action(ActionEntry::new("Open in Browser", Action::Open(url.clone())))
                .action(ActionEntry::new("Copy Link", Action::Copy(url)))
        })
        .collect()
}

/// Recognises `example.com`, `https://…`, `localhost:3000`.
pub fn url_item(query: &str) -> Option<Item> {
    let q = query.trim();
    if q.contains(char::is_whitespace) || q.len() < 4 {
        return None;
    }
    let lower = q.to_lowercase();
    let url = if lower.starts_with("http://") || lower.starts_with("https://") {
        q.to_owned()
    } else if lower.starts_with("localhost") || looks_like_domain(&lower) {
        format!("https://{q}")
    } else {
        return None;
    };
    Some(
        Item::new("dyn:url", format!("Open {q}"), Kind::Url, Icon::Glyph("🌐", Tone::Ember))
            .subtitle(url.clone())
            .action(ActionEntry::new("Open in Browser", Action::Open(url.clone())))
            .action(ActionEntry::new("Copy Link", Action::Copy(url))),
    )
}

fn looks_like_domain(s: &str) -> bool {
    let host = s.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    let labels: Vec<&str> = host.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && labels.last().is_some_and(|tld| (2..=24).contains(&tld.len()) && tld.chars().all(|c| c.is_ascii_alphabetic()))
}

/// Recognises existing paths: `C:\…`, `\\server\share`, `~\…`, `%APPDATA%\…` on Windows;
/// `/…`, `~/…` and `$HOME/…` on macOS.
pub fn path_item(query: &str) -> Option<Item> {
    let q = query.trim().trim_matches('"');
    let looks_like_path = per_os!(
        win: q.starts_with("\\\\")
            || q.starts_with('~')
            || q.starts_with('%')
            || (q.len() >= 2 && q.as_bytes()[1] == b':' && q.as_bytes()[0].is_ascii_alphabetic()),
        mac: q.starts_with('/') || q.starts_with('~') || q.starts_with('$'),
    );
    if !looks_like_path {
        return None;
    }
    let expanded = expand(q);
    // Looking at a path on a server signs in there with the user's account, and the text may come
    // from a link on a web page. So nothing happens before Enter.
    if cfg!(windows) && is_network_path(&expanded) {
        return Some(
            Item::new("dyn:path", expanded.clone(), Kind::Path, Icon::Glyph("📁", Tone::Ember))
                .subtitle("On the network")
                .action(ActionEntry::new("Open", Action::Open(expanded.clone())))
                .action(ActionEntry::new("Copy Path", Action::Copy(expanded))),
        );
    }
    let path = Path::new(&expanded);
    if !path.exists() {
        return None;
    }
    let is_dir = path.is_dir();
    Some(
        Item::new("dyn:path", expanded.clone(), Kind::Path, Icon::Glyph(if is_dir { "📁" } else { "📄" }, Tone::Ember))
            .subtitle(if is_dir { "Folder" } else { "File" })
            .action(ActionEntry::new("Open", Action::Open(expanded.clone())))
            .action(ActionEntry::new(wording::REVEAL, Action::Reveal(expanded.clone())))
            .action(ActionEntry::new("Copy Path", Action::Copy(expanded))),
    )
}

/// Whether Windows may have to ask another computer about this path: `\\server\share`, also
/// with forward slashes and in the `\\?\UNC\` form.
fn is_network_path(path: &str) -> bool {
    path.starts_with(['/', '\\']) && path[1..].starts_with(['/', '\\'])
}

/// Expands `~` and `%VAR%` (`$VAR` on macOS) in a path string.
pub fn expand_env(q: &str) -> String {
    expand(q)
}

/// `~`, `$VAR` and `${VAR}`; unknown variables stay as typed.
#[cfg(target_os = "macos")]
fn expand(q: &str) -> String {
    let mut s = q.to_owned();
    if let Some(rest) = s.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with('/'))
    {
        s = format!("{}{rest}", std::env::var("HOME").unwrap_or_default());
    }
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let (name, end) = match after.strip_prefix('{') {
            Some(inner) => match inner.find('}') {
                Some(j) => (&inner[..j], j + 2),
                None => ("", 0),
            },
            None => {
                let j = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(after.len());
                (&after[..j], j)
            }
        };
        match std::env::var(name).ok().filter(|_| !name.is_empty()) {
            Some(v) => out.push_str(&v),
            None => out.push_str(&rest[i..i + 1 + end]),
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(windows)]
fn expand(q: &str) -> String {
    let mut s = q.to_owned();
    if let Some(rest) = s.strip_prefix('~') {
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        s = format!("{home}{rest}");
    }
    // %VAR% expansion
    let mut out = String::new();
    let mut parts = s.split('%');
    if let Some(first) = parts.next() {
        out.push_str(first);
    }
    let rest: Vec<&str> = parts.collect();
    let mut i = 0;
    while i < rest.len() {
        if i + 1 < rest.len() {
            match std::env::var(rest[i]) {
                Ok(v) => out.push_str(&v),
                Err(_) => {
                    out.push('%');
                    out.push_str(rest[i]);
                    out.push('%');
                }
            }
            out.push_str(rest[i + 1]);
            i += 2;
        } else {
            out.push('%');
            out.push_str(rest[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_queries() {
        assert_eq!(encode("lord of the rings"), "lord%20of%20the%20rings");
        assert_eq!(encode("c++ & rust"), "c%2B%2B%20%26%20rust");
    }

    #[test]
    fn network_paths() {
        for path in [r"\\server\share", "//server/share", r"\/server", r"\\?\UNC\server\share"] {
            assert!(is_network_path(path), "{path}");
        }
        for path in ["", "/", r"C:\Users", "/Users/me", "~"] {
            assert!(!is_network_path(path), "{path}");
        }
    }

    #[test]
    fn detects_urls_not_numbers() {
        assert!(url_item("github.com").is_some());
        assert!(url_item("https://example.org/x").is_some());
        assert!(url_item("3.14").is_none());
        assert!(url_item("notepad").is_none());
    }

    #[test]
    fn alias_search() {
        let links = Config::default().quicklinks;
        let item = alias_item("yt lord of the rings", &links).unwrap();
        assert!(item.title.contains("YouTube"));
        assert!(alias_item("yt", &links).is_none());
        assert!(alias_item("zz cats", &links).is_none());
    }

    #[test]
    fn raycast_argument_placeholders_work_in_quicklinks() {
        let links = vec![Quicklink { name: "DDG".into(), alias: Some("d".into()), url: "https://duckduckgo.com/?q={argument name=\"query\"}".into() }];
        let item = alias_item("d lord of the rings", &links).unwrap();
        assert_eq!(item.subtitle, "https://duckduckgo.com/?q=lord%20of%20the%20rings");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn expands_paths() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(expand("~"), home);
        assert_eq!(expand("~/Music"), format!("{home}/Music"));
        assert_eq!(expand("~other/x"), "~other/x");
        assert_eq!(expand("$HOME/a b"), format!("{home}/a b"));
        assert_eq!(expand("${HOME}/x"), format!("{home}/x"));
        assert_eq!(expand("/tmp/$SAURON_NOT_SET/$"), "/tmp/$SAURON_NOT_SET/$");
        assert_eq!(expand("/tmp/${oops"), "/tmp/${oops");
        assert!(path_item("/System/Library").is_some());
        assert!(path_item("/no/such/path").is_none());
    }

    #[test]
    #[cfg(windows)]
    fn expands_env_vars() {
        let windir = std::env::var("WINDIR").unwrap();
        assert_eq!(expand("%WINDIR%\\System32"), format!("{windir}\\System32"));
    }
}
