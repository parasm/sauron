//! Text classification (link / e-mail / colour / text) and one-line previews. Pure functions.

use crate::{ClipKind, PREVIEW_CHARS};

/// Classifies copied text. Only whole-entry matches count: "see https://x.y" is Text.
pub(crate) fn classify(text: &str) -> ClipKind {
    let t = text.trim();
    if t.is_empty() {
        ClipKind::Text
    } else if parse_color(t).is_some() {
        ClipKind::Color
    } else if is_email(t) {
        ClipKind::Email
    } else if is_url(t) {
        ClipKind::Link
    } else {
        ClipKind::Text
    }
}

/// One line of at most [`PREVIEW_CHARS`] characters: whitespace/control runs become one space,
/// and an ellipsis marks a cut.
pub(crate) fn preview(text: &str) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut gap = false;
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() {
            gap = count > 0;
            continue;
        }
        let needed = if gap { 2 } else { 1 };
        if count + needed > PREVIEW_CHARS {
            // Leave room for the ellipsis.
            while count >= PREVIEW_CHARS {
                out.pop();
                count -= 1;
            }
            let trimmed = out.trim_end().len();
            out.truncate(trimmed);
            out.push('…');
            return out;
        }
        if gap {
            out.push(' ');
            count += 1;
            gap = false;
        }
        out.push(c);
        count += 1;
    }
    out
}

/// True when `t` (already trimmed) is a single URL.
pub(crate) fn is_url(t: &str) -> bool {
    if t.len() > 16 * 1024 || t.chars().any(char::is_whitespace) {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    if let Some(pos) = lower.find("://") {
        let scheme = &lower[..pos];
        let rest = &t[pos + 3..];
        let valid_scheme = scheme.len() >= 2
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if !valid_scheme || rest.is_empty() {
            return false;
        }
        return match scheme {
            "http" | "https" | "ftp" | "ftps" | "ws" | "wss" => valid_host(authority_host(rest), true),
            "file" => true,
            // App deep links (vscode://, obsidian://, raycast://...).
            _ => true,
        };
    }
    if lower.starts_with("www.") {
        return valid_host(authority_host(t), true);
    }
    false
}

/// The host part of `host[:port][/path][?q][#f]`, without user info.
fn authority_host(rest: &str) -> &str {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if authority.starts_with('[') {
        // IPv6 literal: keep the brackets, drop any port.
        return authority.find(']').map_or(authority, |i| &authority[..=i]);
    }
    authority.rsplit_once(':').map_or(
        authority,
        |(h, port)| {
            if port.chars().all(|c| c.is_ascii_digit()) { h } else { authority }
        },
    )
}

fn valid_host(host: &str, need_dot: bool) -> bool {
    if host.is_empty() {
        return false;
    }
    if host.starts_with('[') && host.ends_with(']') {
        return host[1..host.len() - 1].chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.');
    }
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if need_dot && labels.len() < 2 {
        return false;
    }
    labels.iter().all(|l| {
        !l.is_empty()
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    })
}

/// True when `t` (already trimmed) is a single e-mail address, optionally as `mailto:`.
pub(crate) fn is_email(t: &str) -> bool {
    if t.len() > 320 + 7 {
        return false;
    }
    let t =
        if t.len() > 7 && t[..7].eq_ignore_ascii_case("mailto:") { t[7..].split('?').next().unwrap_or("") } else { t };
    if t.chars().any(char::is_whitespace) || t.matches('@').count() != 1 {
        return false;
    }
    let Some((local, domain)) = t.split_once('@') else { return false };
    let local_ok = !local.is_empty()
        && local.len() <= 64
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local.chars().all(|c| c.is_alphanumeric() || "!#$%&'*+/=?^_`{|}~.-".contains(c));
    if !local_ok || domain.len() > 253 || !valid_host(domain, true) || domain.contains('_') {
        return false;
    }
    let tld = domain.rsplit('.').next().unwrap_or("");
    tld.len() >= 2 && (tld.chars().all(char::is_alphabetic) || tld.to_ascii_lowercase().starts_with("xn--"))
}

/// Parses a CSS-style colour into straight RGBA bytes.
///
/// Accepts `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()`/`rgba()` (0–255 or percentages,
/// comma- or space-separated, optional `/ alpha`) and `hsl()`/`hsla()` (hue in deg/turn/rad/grad).
/// Out-of-range components are rejected rather than clamped.
///
/// ```
/// assert_eq!(sauron_clipboard::parse_color("#ff8000"), Some([255, 128, 0, 255]));
/// assert_eq!(sauron_clipboard::parse_color("rgb(0 0 255 / 50%)"), Some([0, 0, 255, 128]));
/// assert_eq!(sauron_clipboard::parse_color("hello"), None);
/// ```
pub fn parse_color(s: &str) -> Option<[u8; 4]> {
    let s = s.trim();
    if s.len() > 80 {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex(hex);
    }
    let lower = s.to_ascii_lowercase();
    let open = lower.find('(')?;
    let inner = lower[open + 1..].strip_suffix(')')?;
    match lower[..open].trim_end() {
        "rgb" | "rgba" => parse_rgb(inner),
        "hsl" | "hsla" => parse_hsl(inner),
        _ => None,
    }
}

fn parse_hex(hex: &str) -> Option<[u8; 4]> {
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let nib = |i: usize| u8::from_str_radix(&hex[i..=i], 16).ok().map(|v| v * 17);
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    match hex.len() {
        3 => Some([nib(0)?, nib(1)?, nib(2)?, 255]),
        4 => Some([nib(0)?, nib(1)?, nib(2)?, nib(3)?]),
        6 => Some([byte(0)?, byte(2)?, byte(4)?, 255]),
        8 => Some([byte(0)?, byte(2)?, byte(4)?, byte(6)?]),
        _ => None,
    }
}

/// Splits colour-function arguments into exactly three components plus an optional alpha.
fn split_args(inner: &str) -> Option<(Vec<&str>, Option<&str>)> {
    if inner.contains(',') {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.iter().any(|p| p.is_empty()) {
            return None;
        }
        return match parts.len() {
            3 => Some((parts, None)),
            4 => Some((parts[..3].to_vec(), Some(parts[3]))),
            _ => None,
        };
    }
    let (main, alpha) = match inner.split_once('/') {
        Some((m, a)) => (m, Some(a.trim())),
        None => (inner, None),
    };
    let parts: Vec<&str> = main.split_whitespace().collect();
    if parts.len() != 3 || alpha.is_some_and(|a| a.is_empty() || a.contains(char::is_whitespace)) {
        return None;
    }
    Some((parts, alpha))
}

fn number(s: &str) -> Option<f64> {
    let v: f64 = s.parse().ok()?;
    v.is_finite().then_some(v)
}

/// `n%` → 0..=1, rejecting values outside 0–100 %.
fn percent(s: &str) -> Option<f64> {
    let v = number(s.strip_suffix('%')?)?;
    (0.0..=100.0).contains(&v).then_some(v / 100.0)
}

fn parse_alpha(a: Option<&str>) -> Option<u8> {
    let Some(a) = a else { return Some(255) };
    let v = if a.ends_with('%') { percent(a)? } else { number(a)? };
    (0.0..=1.0).contains(&v).then(|| (v * 255.0).round() as u8)
}

fn parse_rgb(inner: &str) -> Option<[u8; 4]> {
    let (parts, alpha) = split_args(inner)?;
    let mut rgb = [0u8; 3];
    for (slot, p) in rgb.iter_mut().zip(parts) {
        let v = if p.ends_with('%') { percent(p)? * 255.0 } else { number(p)? };
        if !(0.0..=255.0).contains(&v) {
            return None;
        }
        *slot = v.round() as u8;
    }
    Some([rgb[0], rgb[1], rgb[2], parse_alpha(alpha)?])
}

fn parse_hsl(inner: &str) -> Option<[u8; 4]> {
    let (parts, alpha) = split_args(inner)?;
    let hue = parse_hue(parts[0])?;
    // CSS Color 4 allows bare numbers for saturation/lightness in the space syntax.
    let pct = |p: &str| -> Option<f64> {
        if p.ends_with('%') { percent(p) } else { number(p).filter(|v| (0.0..=100.0).contains(v)).map(|v| v / 100.0) }
    };
    let (s, l) = (pct(parts[1])?, pct(parts[2])?);
    let [r, g, b] = hsl_to_rgb(hue, s, l);
    Some([r, g, b, parse_alpha(alpha)?])
}

fn parse_hue(p: &str) -> Option<f64> {
    let (num, factor) = if let Some(n) = p.strip_suffix("deg") {
        (n, 1.0)
    } else if let Some(n) = p.strip_suffix("grad") {
        (n, 0.9)
    } else if let Some(n) = p.strip_suffix("rad") {
        (n, 180.0 / std::f64::consts::PI)
    } else if let Some(n) = p.strip_suffix("turn") {
        (n, 360.0)
    } else {
        (p, 1.0)
    };
    Some((number(num)? * factor).rem_euclid(360.0))
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to = |v: f64| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    [to(r), to(g), to(b)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        for url in [
            "https://example.com",
            "  http://example.com/path?q=1#frag \n",
            "https://user:pw@example.co.uk:8080/x",
            "http://localhost:3000/api",
            "http://[::1]:8080/",
            "ftp://files.example.org/pub",
            "www.rust-lang.org/learn",
            "file:///C:/Users/me/notes.txt",
            "vscode://file/c:/x.rs",
        ] {
            assert_eq!(classify(url), ClipKind::Link, "{url}");
        }
        for not in [
            "see https://example.com",
            "https://",
            "http://nodot",
            "example.com",
            "C:\\Windows",
            "c://drive",
            "https://exa mple.com",
        ] {
            assert_ne!(classify(not), ClipKind::Link, "{not}");
        }
    }

    #[test]
    fn emails() {
        for e in ["someone@example.com", " first.last+tag@sub.example.org ", "mailto:a@b.io?subject=hi"] {
            assert_eq!(classify(e), ClipKind::Email, "{e}");
        }
        for not in ["a@b", "@example.com", "a@@b.com", "a b@c.com", "a..b@c.com", "x@example.c0m", "a@-x.com"] {
            assert_ne!(classify(not), ClipKind::Email, "{not}");
        }
    }

    #[test]
    fn colors() {
        assert_eq!(parse_color("#fff"), Some([255, 255, 255, 255]));
        assert_eq!(parse_color("#F80"), Some([255, 136, 0, 255]));
        assert_eq!(parse_color("#11223344"), Some([0x11, 0x22, 0x33, 0x44]));
        assert_eq!(parse_color("#1234"), Some([0x11, 0x22, 0x33, 0x44]));
        assert_eq!(parse_color("rgb(255, 0, 10)"), Some([255, 0, 10, 255]));
        assert_eq!(parse_color("RGBA(255,0,10,0.5)"), Some([255, 0, 10, 128]));
        assert_eq!(parse_color("rgb(100% 0% 50%)"), Some([255, 0, 128, 255]));
        assert_eq!(parse_color("rgb(1 2 3 / 25%)"), Some([1, 2, 3, 64]));
        assert_eq!(parse_color("hsl(0, 100%, 50%)"), Some([255, 0, 0, 255]));
        assert_eq!(parse_color("hsl(120deg 100% 25%)"), Some([0, 128, 0, 255]));
        assert_eq!(parse_color("hsla(0.5turn, 100%, 50%, 1)"), Some([0, 255, 255, 255]));
        assert_eq!(parse_color("hsl(240 100 50)"), Some([0, 0, 255, 255]));
        for bad in [
            "#ff",
            "#fffff",
            "#ggg",
            "fff",
            "rgb(256,0,0)",
            "rgb(1,2)",
            "rgb(1,2,3,4,5)",
            "rgb(1,,3)",
            "rgba(1,2,3,2)",
            "hsl(0, 120%, 50%)",
            "rgb 1 2 3",
            "cmyk(0,0,0,0)",
            "rgb(1 2 3 /)",
        ] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
        assert_eq!(classify(" #00ff00 "), ClipKind::Color);
        assert_eq!(classify("color: #00ff00"), ClipKind::Text);
    }

    #[test]
    fn plain_text() {
        assert_eq!(classify("hello world"), ClipKind::Text);
        assert_eq!(classify("fn main() {}\n"), ClipKind::Text);
        assert_eq!(classify(""), ClipKind::Text);
    }

    #[test]
    fn previews() {
        assert_eq!(preview("  hello\r\n\tworld  "), "hello world");
        assert_eq!(preview("a\u{0}b"), "a b");
        let long = "word ".repeat(100);
        let p = preview(&long);
        assert!(p.chars().count() <= PREVIEW_CHARS, "{}", p.chars().count());
        assert!(p.ends_with('…'));
        assert!(!p.contains("  "));
        let exact = "x".repeat(PREVIEW_CHARS);
        assert_eq!(preview(&exact), exact);
        let over = "é".repeat(PREVIEW_CHARS + 1);
        let p = preview(&over);
        assert_eq!(p.chars().count(), PREVIEW_CHARS);
        assert!(p.ends_with('…'));
    }
}
