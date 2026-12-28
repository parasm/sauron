//! Parsing `@raycast.*` / `@sauron.*` metadata comments.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::{
    ArgumentKind, DropdownOption, Interpreter, METADATA_LINES, MIN_REFRESH_TIME, OutputMode, ScriptArgument, ScriptCommand,
    ScriptIcon, script_id,
};
use crate::util::expand_path;

/// What [`parse_script`] made of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseOutcome {
    /// No `@raycast.`/`@sauron.` metadata at all: an ordinary helper script.
    NotAScriptCommand,
    /// Valid metadata, but `platform` excludes this system. Carries the reason.
    Excluded(String),
    /// Metadata present but unusable (missing required key, bad argument, …).
    Invalid(String),
    /// A usable command, plus non-fatal warnings (e.g. a clamped `refreshTime`).
    Command {
        /// The parsed command.
        command: Box<ScriptCommand>,
        /// Problems that were worked around.
        warnings: Vec<String>,
    },
}

/// Raw key/value pairs, keys lower-cased. `@sauron.` values win over `@raycast.`
/// ones; within one prefix the first occurrence wins.
#[derive(Debug, Default)]
struct Metadata {
    sauron: Vec<(String, String)>,
    raycast: Vec<(String, String)>,
}

impl Metadata {
    fn get(&self, key: &str) -> Option<&str> {
        fn find<'a>(list: &'a [(String, String)], key: &str) -> Option<&'a str> {
            list.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
        }
        find(&self.sauron, key).or_else(|| find(&self.raycast, key))
    }

    fn keys(&self) -> impl Iterator<Item = &str> {
        self.sauron.iter().chain(&self.raycast).map(|(k, _)| k.as_str())
    }

    fn is_empty(&self) -> bool {
        self.sauron.is_empty() && self.raycast.is_empty()
    }

    /// Takes in the text of one comment, if it is a metadata entry.
    fn add(&mut self, body: &str) {
        let Some((sauron, key, value)) = metadata_entry(body) else { return };
        let list = if sauron { &mut self.sauron } else { &mut self.raycast };
        if !value.is_empty() && !list.iter().any(|(k, _)| *k == key) {
            list.push((key, value));
        }
    }
}

/// Extracts metadata from the first [`METADATA_LINES`] lines. A metadata line is a
/// comment (`#`, `//`, `::`, `--`, `REM`, `@REM`, or a line inside a `<# #>`, `/* */` or
/// AppleScript `(* *)` block) whose text starts with `@raycast.<key>` or `@sauron.<key>`.
fn extract(source: &str, applescript: bool) -> Metadata {
    let mut meta = Metadata::default();
    let mut in_block = false;
    // AppleScript blocks are kept apart, because only in them does `*)` end the comment. In
    // other languages `(*` is code: `(*)` in a shell's `case` matches everything.
    let mut in_applescript_block = false;
    for line in source.lines().take(METADATA_LINES) {
        let trimmed = line.trim();
        if applescript && !in_block && (in_applescript_block || trimmed.starts_with("(*")) {
            let body = trimmed.strip_prefix("(*").unwrap_or(trimmed);
            in_applescript_block = !body.contains("*)");
            meta.add(body.split("*)").next().unwrap_or(body).trim_start_matches('*'));
            continue;
        }
        if let Some(body) = comment_body(trimmed, in_block) {
            meta.add(body);
        }
        let opens = trimmed.starts_with("<#") || trimmed.starts_with("/*");
        let closes = |s: &str| s.contains("#>") || s.contains("*/");
        if in_block {
            in_block = !closes(trimmed);
        } else if opens {
            in_block = !closes(&trimmed[2..]);
        }
    }
    meta
}

/// Whether this is AppleScript, going by the file's name or its `#!` line.
fn is_applescript(path: &Path, source: &str) -> bool {
    let extensions = Interpreter::AppleScript.extensions();
    path.extension().is_some_and(|ext| extensions.iter().any(|known| ext.eq_ignore_ascii_case(known)))
        || source.lines().next().is_some_and(|line| line.starts_with("#!") && line.contains("osascript"))
}

/// The text after a comment marker, if `line` is a comment.
fn comment_body(line: &str, in_block: bool) -> Option<&str> {
    let lower = line.get(..5).unwrap_or(line).to_ascii_lowercase();
    for rem in ["@rem", "rem"] {
        if lower.starts_with(rem) && line[rem.len()..].starts_with(char::is_whitespace) {
            return Some(&line[rem.len()..]);
        }
    }
    for marker in ["//", "::", "--", "<#", "/*"] {
        if let Some(rest) = line.strip_prefix(marker) {
            return Some(rest);
        }
    }
    if let Some(rest) = line.strip_prefix('#') {
        return Some(rest.trim_start_matches('#'));
    }
    if in_block {
        return Some(line.strip_prefix('*').unwrap_or(line));
    }
    None
}

/// Parses `@raycast.key value` → `(is_sauron, lower-cased key, value)`.
fn metadata_entry(body: &str) -> Option<(bool, String, String)> {
    let body = body.trim_start();
    let at = body.strip_prefix('@')?;
    // `get`: the text after the `@` can be anything, also characters of several bytes.
    let has_prefix = |prefix: &str| at.get(..prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(prefix));
    let (sauron, rest) = if has_prefix("sauron.") {
        (true, &at[7..])
    } else if has_prefix("raycast.") {
        (false, &at[8..])
    } else {
        return None;
    };
    let key_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let key = rest[..key_len].to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    let mut value = rest[key_len..].trim();
    for closer in ["#>", "*/"] {
        value = value.strip_suffix(closer).unwrap_or(value).trim_end();
    }
    Some((sauron, key, value.to_owned()))
}

/// Parses a script's metadata. `path` should be absolute; it is used for the id,
/// the interpreter (by extension; on macOS a file without one needs a `#!` line) and to
/// resolve relative icon/directory paths.
pub fn parse_script(path: &Path, source: &str) -> ParseOutcome {
    let meta = extract(source, is_applescript(path, source));
    if meta.is_empty() {
        return ParseOutcome::NotAScriptCommand;
    }
    match build(path, &meta, Interpreter::for_script(path, source)) {
        Ok(outcome) => outcome,
        Err(reason) => ParseOutcome::Invalid(reason),
    }
}

fn build(path: &Path, meta: &Metadata, interpreter: Option<Interpreter>) -> Result<ParseOutcome, String> {
    if let Some(platform) = meta.get("platform")
        && !Platform::CURRENT.is_in(platform)
    {
        return Ok(ParseOutcome::Excluded(format!("platform `{platform}` excludes {}", Platform::CURRENT.name())));
    }
    let mut warnings = Vec::new();

    match meta.get("schemaversion").map(str::trim) {
        None => warnings.push("missing `schemaVersion`; assuming 1".to_owned()),
        Some("1") => {}
        Some(v) => return Err(format!("unsupported schemaVersion `{v}` (only 1 is supported)")),
    }
    let title = meta.get("title").map(str::trim).filter(|t| !t.is_empty());
    let mode = meta.get("mode");
    let missing: Vec<&str> = [("title", title.is_none()), ("mode", mode.is_none())]
        .into_iter()
        .filter_map(|(key, absent)| absent.then_some(key))
        .collect();
    if !missing.is_empty() {
        let keys = missing.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(" and ");
        let noun = if missing.len() == 1 { "key" } else { "keys" };
        return Err(format!("missing required {noun} {keys}"));
    }
    let (title, mode) = (title.unwrap_or_default(), mode.unwrap_or_default());
    let mode = OutputMode::parse(mode)
        .ok_or_else(|| format!("unknown mode `{mode}` (expected fullOutput, compact, silent or inline)"))?;
    let interpreter = interpreter.ok_or("unsupported file type")?;
    let dir = path.parent().unwrap_or(Path::new(""));

    let needs_confirmation = match meta.get("needsconfirmation") {
        None => false,
        Some(v) => parse_bool(v).unwrap_or_else(|| {
            warnings.push(format!("needsConfirmation `{v}` is not true/false; using false"));
            false
        }),
    };

    let refresh_time = match meta.get("refreshtime").map(|raw| (raw, parse_refresh_time(raw))) {
        None => None,
        Some((_, Err(e))) => {
            warnings.push(format!("refreshTime: {e}"));
            None
        }
        Some(_) if mode != OutputMode::Inline => {
            warnings.push("refreshTime is only used by inline scripts; ignored".to_owned());
            None
        }
        Some((raw, Ok(d))) if d < MIN_REFRESH_TIME => {
            warnings.push(format!("refreshTime `{raw}` is below the 10s minimum; using 10s"));
            Some(MIN_REFRESH_TIME)
        }
        Some((_, Ok(d))) => Some(d),
    };
    if mode == OutputMode::Inline && refresh_time.is_none() {
        warnings.push("inline script without a valid refreshTime behaves like compact (no automatic refresh)".to_owned());
    }

    let mut arguments = Vec::new();
    for index in 1..=3 {
        match meta.get(&format!("argument{index}")) {
            None => {}
            Some(_) if arguments.len() + 1 != index => {
                return Err(format!("argument{index} is declared but argument{} is missing", arguments.len() + 1));
            }
            Some(json) => arguments.push(parse_argument(json).map_err(|e| format!("argument{index}: {e}"))?),
        }
    }
    for key in meta.keys() {
        if let Some(n) = key.strip_prefix("argument").and_then(|n| n.parse::<u32>().ok())
            && !(1..=3).contains(&n)
        {
            warnings.push(format!("argument{n} ignored: at most 3 arguments are supported"));
        }
    }

    let text = |key: &str| meta.get(key).map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
    let command = ScriptCommand {
        id: script_id(path),
        path: path.to_path_buf(),
        title: title.to_owned(),
        mode,
        package_name: text("packagename"),
        icon: meta.get("icon").and_then(|v| parse_icon(v, dir)),
        icon_dark: meta.get("icondark").and_then(|v| parse_icon(v, dir)),
        description: text("description"),
        author: text("author"),
        author_url: text("authorurl"),
        arguments,
        needs_confirmation,
        refresh_time,
        current_dir: text("currentdirectorypath").map(|v| expand_path(&v, dir)),
        interpreter,
    };
    Ok(ParseOutcome::Command { command: Box::new(command), warnings })
}

/// Parses a `refreshTime` such as `10s`, `5m`, `1h` or `1d` (no minimum applied).
pub fn parse_refresh_time(value: &str) -> Result<Duration, String> {
    let v = value.trim();
    let digits = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
    let (number, unit) = v.split_at(digits);
    let n: u64 = number.parse().map_err(|_| format!("`{value}` is not like 10s, 5m, 1h or 1d"))?;
    let seconds = match unit.trim().to_ascii_lowercase().as_str() {
        "s" => n,
        "m" => n.saturating_mul(60),
        "h" => n.saturating_mul(3600),
        "d" => n.saturating_mul(86_400),
        _ => return Err(format!("`{value}` needs a unit: s, m, h or d")),
    };
    if seconds == 0 {
        return Err("refreshTime must be greater than zero".to_owned());
    }
    Ok(Duration::from_secs(seconds))
}

/// Parses an `argumentN` JSON object:
/// `{ "type": "text" | "password" | "dropdown", "placeholder": "…", "optional": bool,
///    "percentEncoded": bool, "data": [{ "title": "…", "value": "…" }] }`.
/// The legacy `"secure": true` means a password field.
pub fn parse_argument(json: &str) -> Result<ScriptArgument, String> {
    let value: Value = serde_json::from_str(json).map_err(|e| format!("invalid JSON ({e})"))?;
    let obj = value.as_object().ok_or("expected a JSON object")?;
    let flag = |key: &str| -> Result<bool, String> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(Value::String(s)) => parse_bool(s).ok_or_else(|| format!("`{key}` must be true or false")),
            Some(_) => Err(format!("`{key}` must be true or false")),
        }
    };
    let mut kind = match obj.get("type").map(|t| t.as_str().map(str::to_ascii_lowercase)) {
        None | Some(Some(_)) if obj.get("type").is_none() => ArgumentKind::Text,
        Some(Some(t)) if t == "text" => ArgumentKind::Text,
        Some(Some(t)) if t == "password" => ArgumentKind::Password,
        Some(Some(t)) if t == "dropdown" => ArgumentKind::Dropdown,
        Some(Some(t)) => return Err(format!("unknown type `{t}` (expected text, password or dropdown)")),
        _ => return Err("`type` must be a string".to_owned()),
    };
    if kind == ArgumentKind::Text && flag("secure")? {
        kind = ArgumentKind::Password;
    }
    let placeholder = match obj.get("placeholder") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("`placeholder` must be a string".to_owned()),
    };
    let data = match (kind, obj.get("data")) {
        (ArgumentKind::Dropdown, Some(Value::Array(items))) if !items.is_empty() => {
            items.iter().map(parse_option).collect::<Result<Vec<_>, _>>()?
        }
        (ArgumentKind::Dropdown, _) => return Err("dropdown needs a non-empty `data` array".to_owned()),
        _ => Vec::new(),
    };
    Ok(ScriptArgument {
        kind,
        placeholder,
        optional: flag("optional")?,
        percent_encoded: flag("percentEncoded")?,
        data,
    })
}

fn parse_option(item: &Value) -> Result<DropdownOption, String> {
    let scalar = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    };
    match item {
        Value::Object(o) => {
            let title = o.get("title").and_then(scalar);
            let value = o.get("value").and_then(scalar);
            match (title, value) {
                (Some(title), Some(value)) => Ok(DropdownOption { title, value }),
                (Some(t), None) | (None, Some(t)) => Ok(DropdownOption { title: t.clone(), value: t }),
                (None, None) => Err("dropdown items need a `title` and `value`".to_owned()),
            }
        }
        other => scalar(other)
            .map(|s| DropdownOption { title: s.clone(), value: s })
            .ok_or_else(|| "dropdown items must be objects or strings".to_owned()),
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" => Some(true),
        "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

/// The systems a script's `platform` can name and Sauron runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    Windows,
    MacOs,
}

impl Platform {
    pub(crate) const CURRENT: Self = if cfg!(windows) { Self::Windows } else { Self::MacOs };

    fn name(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::MacOs => "macOS",
        }
    }

    /// Whether a `platform` value names this system. Values look like `windows`, `macOS`,
    /// `macos, windows` or a JSON list.
    pub(crate) fn is_in(self, value: &str) -> bool {
        let names: &[&str] = match self {
            Self::Windows => &["windows", "win", "win32", "win64"],
            Self::MacOs => &["macos", "mac", "osx", "darwin"],
        };
        value.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| names.contains(&word.to_ascii_lowercase().as_str()))
    }
}

/// Emoji/text, `http(s)` URL, or a file path (relative to the script's folder).
fn parse_icon(value: &str, dir: &Path) -> Option<ScriptIcon> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    let lower = v.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(ScriptIcon::Url(v.to_owned()));
    }
    const IMAGE_EXTS: [&str; 10] = [".png", ".jpg", ".jpeg", ".gif", ".ico", ".svg", ".bmp", ".webp", ".tif", ".tiff"];
    let looks_like_path = v.contains(['/', '\\'])
        || v.starts_with('~')
        || v.starts_with('.')
        || IMAGE_EXTS.iter().any(|e| lower.ends_with(e))
        || (v.len() > 2 && v.as_bytes()[1] == b':');
    if looks_like_path {
        Some(ScriptIcon::File(expand_path(v, dir)))
    } else {
        Some(ScriptIcon::Emoji(v.to_owned()))
    }
}

/// Exposed for tests in the parent module.
#[cfg(test)]
pub(crate) fn icon_for_tests(value: &str, dir: &Path) -> Option<ScriptIcon> {
    parse_icon(value, dir)
}

#[cfg(test)]
pub(crate) fn keys_for_tests(name: &str, source: &str) -> Vec<(bool, String, String)> {
    let meta = extract(source, is_applescript(Path::new(name), source));
    meta.sauron
        .into_iter()
        .map(|(k, v)| (true, k, v))
        .chain(meta.raycast.into_iter().map(|(k, v)| (false, k, v)))
        .collect()
}
