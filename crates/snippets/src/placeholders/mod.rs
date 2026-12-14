//! Raycast-compatible dynamic placeholders, shared by snippets, quicklinks and AI commands.
//!
//! A [`Template`] is parsed once from text such as
//! `Hi {argument name="who" default="there"}, today is {date format="EEEE"}{cursor}` and
//! rendered any number of times against a [`Context`].
//!
//! # Syntax
//!
//! `{name attr=value attr="quoted value" | modifier | modifier}`
//!
//! | Placeholder | Output |
//! |---|---|
//! | `{clipboard}`, `{clipboard offset=N}` | latest (or N-th most recent, 0 = latest) clipboard text; empty if none |
//! | `{selection}` | [`Context::selection`]; empty if none |
//! | `{cursor}` | nothing; marks [`Rendered::cursor`] (only the first one counts) |
//! | `{date}` `{time}` `{datetime}` `{day}` | `1 Jun 2022`, `3:05 pm`, `1 Jun 2022 at 6:45 pm`, `Wednesday` |
//! | `{uuid}` | random v4 UUID, upper case like Raycast (`E621E1F8-C36C-495A-93FC-0C247A3E6E5F`) |
//! | `{argument}`, `{argument name="x" default="y" options="a, b"}` | value from [`Context::arguments`] |
//! | `{snippet name="…"}` | another snippet via [`Context::snippet_lookup`] |
//! | `{calculator expression="…"}` / `{calculator "…"}` | result of [`Context::calculator`] |
//! | `{browser-tab format="…" selector="…"}` | [`Context::browser_tab`] hook; empty when unset |
//!
//! * **Date attributes:** `offset="+2y +5M -3d +1h +30m"` (units `m h d M y`, case-sensitive, no space after
//!   the sign; month/year arithmetic clamps to the end of the month, e.g. 31 Jan `+1M` = 28/29 Feb; larger
//!   units are applied first), `format="yyyy-MM-dd'T'HH:mm"` (LDML pattern, see [`format_date`]) and
//!   `locale="…"`. Locales are accepted but only English output exists: `en-US*` switches the defaults to
//!   US order (`Jun 1, 2022`, `3:05 PM`), a `-hc-h23`/`-hc-h24` extension forces 24-hour time, anything else
//!   uses the Raycast defaults. `format` wins over `locale`. An unparsable offset leaves the placeholder
//!   literal so the mistake is visible.
//! * **Arguments:** the same `name` always means the same value. Unnamed arguments are positional and are
//!   named `argument1`, `argument2`, … in order of appearance (see [`Template::arguments`]). An argument
//!   whose value is missing or empty renders its `default` (or nothing). Raycast allows at most three
//!   distinct arguments; that limit is the UI's business and is not enforced here.
//! * **Snippets:** the referenced snippet is rendered with the same context, but without nesting: its own
//!   `{snippet}` placeholders render empty and its `{cursor}` is ignored.
//! * **Calculator:** the expression is itself a template (so `{calculator "{argument name=n} * 2"}`
//!   works); it is rendered first and handed to the callback. No callback or no result renders empty.
//! * **Modifiers** (applied left to right): `uppercase`, `lowercase`, `trim`, `percent-encode`,
//!   `json-stringify` (output includes the surrounding quotes, like Raycast), `raw`.
//! * **Default encoding:** with [`Encoding::Percent`] (quicklinks) every placeholder value is
//!   percent-encoded after its modifiers, unless the chain contains `raw` or already `percent-encode`.
//!   Literal template text is never encoded.
//! * **Escapes:** `\{` produces a literal `{`. No other escapes exist outside placeholders. Inside quoted
//!   attribute values, `\"` and `\\` are escapes.
//! * **Unknown or malformed placeholders stay literal**, e.g. `{foo}`, `{ date}` (space after the brace),
//!   `{date offset="+ 2d"}`, `{clipboard | shout}` or a JSON object. Unknown attribute names on known
//!   placeholders are ignored.

mod datetime;

use std::collections::HashMap;
use std::fmt;

use chrono::{DateTime, FixedOffset, Local};

pub use datetime::format_date;
use datetime::{DateKind, DateOffset};

/// A parsed template. Cheap to clone; parse once, render many times.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Template {
    segments: Vec<Segment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
    Text(String),
    Placeholder(Placeholder),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Placeholder {
    kind: Kind,
    modifiers: Vec<Modifier>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Clipboard { offset: usize },
    Selection,
    Cursor,
    Date { kind: DateKind, offset: DateOffset, format: Option<String>, locale: Option<String> },
    Uuid,
    Argument(ArgumentSpec),
    Snippet { name: String },
    Calculator { expression: Template },
    BrowserTab(BrowserTabRequest),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modifier {
    Uppercase,
    Lowercase,
    Trim,
    PercentEncode,
    JsonStringify,
    Raw,
}

impl Modifier {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "uppercase" => Self::Uppercase,
            "lowercase" => Self::Lowercase,
            "trim" => Self::Trim,
            "percent-encode" => Self::PercentEncode,
            "json-stringify" => Self::JsonStringify,
            "raw" => Self::Raw,
            _ => return None,
        })
    }
}

/// An input the user must provide before the template can be rendered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArgumentSpec {
    /// Key into [`Context::arguments`]. Unnamed arguments are called `argument1`, `argument2`, …
    pub name: String,
    /// Used when the value is missing or empty. `None` means the argument is required (Raycast semantics).
    pub default: Option<String>,
    /// Suggested values for a dropdown (from `options="a, b"`); empty for free text.
    pub options: Vec<String>,
}

/// Parameters of a `{browser-tab}` placeholder, handed to [`Context::browser_tab`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserTabRequest {
    /// `markdown` (Raycast's default), `text` or `html`, if given.
    pub format: Option<String>,
    /// CSS selector, if given.
    pub selector: Option<String>,
}

/// What a template needs from the environment, so callers only gather what is used
/// (capturing the selection, for example, means simulating Ctrl+C).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Requirements {
    /// Number of clipboard history entries needed (`max offset + 1`); 0 if `{clipboard}` is unused.
    pub clipboard_depth: usize,
    /// `{selection}` is used.
    pub selection: bool,
    /// At least one `{argument}` is used.
    pub arguments: bool,
    /// `{cursor}` is used.
    pub cursor: bool,
    /// `{snippet}` is used.
    pub snippets: bool,
    /// `{calculator}` is used.
    pub calculator: bool,
    /// `{browser-tab}` is used.
    pub browser_tab: bool,
    /// A date/time placeholder is used.
    pub date: bool,
}

/// How placeholder values are encoded by default (literal text is never touched).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
    /// Values are inserted as-is (snippets, AI commands).
    #[default]
    None,
    /// Values are percent-encoded unless the `raw` modifier is used (quicklinks).
    Percent,
}

/// Callback resolving `{snippet name="…"}` (by name) or evaluating `{calculator …}` (by expression).
pub type TextFn = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Callback resolving `{browser-tab}`.
pub type BrowserTabFn = Box<dyn Fn(&BrowserTabRequest) -> Option<String> + Send + Sync>;

/// Everything a template can draw values from.
pub struct Context {
    /// "Now" in local time. Injectable for tests via [`Context::at`].
    pub now: DateTime<FixedOffset>,
    /// When true, the UTC offset of a date shifted by `offset=` is re-resolved in the system time zone
    /// (so `Z` patterns stay right across DST changes). [`Context::new`] sets it, [`Context::at`] does not.
    pub local_time_zone: bool,
    /// Clipboard text history, index 0 = latest.
    pub clipboard: Vec<String>,
    /// Currently selected text in the frontmost app, if captured.
    pub selection: Option<String>,
    /// Argument values by [`ArgumentSpec::name`].
    pub arguments: HashMap<String, String>,
    /// Resolves `{snippet name="…"}` to the snippet's text.
    pub snippet_lookup: Option<TextFn>,
    /// Evaluates `{calculator …}` expressions.
    pub calculator: Option<TextFn>,
    /// Resolves `{browser-tab}`; unset in Sauron for now, so it renders empty.
    pub browser_tab: Option<BrowserTabFn>,
    /// Default encoding for placeholder values.
    pub default_encoding: Encoding,
}

impl Default for Context {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Context {
    /// Deliberately omits clipboard, selection and argument *contents*.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("now", &self.now)
            .field("local_time_zone", &self.local_time_zone)
            .field("clipboard_entries", &self.clipboard.len())
            .field("has_selection", &self.selection.is_some())
            .field("arguments", &self.arguments.keys().collect::<Vec<_>>())
            .field("snippet_lookup", &self.snippet_lookup.is_some())
            .field("calculator", &self.calculator.is_some())
            .field("browser_tab", &self.browser_tab.is_some())
            .field("default_encoding", &self.default_encoding)
            .finish()
    }
}

impl Context {
    /// A context at the current local time with no clipboard, selection, arguments or callbacks.
    pub fn new() -> Self {
        let mut ctx = Self::at(Local::now().fixed_offset());
        ctx.local_time_zone = true;
        ctx
    }

    /// A context frozen at `now` (offsets keep `now`'s UTC offset). Mainly for tests.
    pub fn at(now: DateTime<FixedOffset>) -> Self {
        Self {
            now,
            local_time_zone: false,
            clipboard: Vec::new(),
            selection: None,
            arguments: HashMap::new(),
            snippet_lookup: None,
            calculator: None,
            browser_tab: None,
            default_encoding: Encoding::None,
        }
    }

    /// Sets the clipboard history (index 0 = latest).
    pub fn with_clipboard<I, S>(mut self, history: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.clipboard = history.into_iter().map(Into::into).collect();
        self
    }

    /// Sets the selected text.
    pub fn with_selection(mut self, selection: impl Into<String>) -> Self {
        self.selection = Some(selection.into());
        self
    }

    /// Sets one argument value.
    pub fn with_argument(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.arguments.insert(name.into(), value.into());
        self
    }

    /// Sets the `{snippet}` resolver.
    pub fn with_snippet_lookup(mut self, f: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        self.snippet_lookup = Some(Box::new(f));
        self
    }

    /// Sets the `{calculator}` evaluator.
    pub fn with_calculator(mut self, f: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        self.calculator = Some(Box::new(f));
        self
    }

    /// Sets the `{browser-tab}` resolver.
    pub fn with_browser_tab(
        mut self,
        f: impl Fn(&BrowserTabRequest) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.browser_tab = Some(Box::new(f));
        self
    }

    /// Sets the default encoding ([`Encoding::Percent`] for quicklinks).
    pub fn with_encoding(mut self, encoding: Encoding) -> Self {
        self.default_encoding = encoding;
        self
    }
}

/// The result of [`Template::render`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rendered {
    /// The rendered text.
    pub text: String,
    /// Position of the first `{cursor}`, in `char`s (Unicode scalar values) from the start of `text`.
    pub cursor: Option<usize>,
}

impl Template {
    /// Parses `source`. Never fails: anything that is not a valid placeholder stays literal text.
    pub fn parse(source: &str) -> Template {
        let mut t = Parser { positional: 0 }.template(source);
        // Same name ⇒ same value: give every occurrence the merged default/options.
        let merged = t.arguments();
        if !merged.is_empty() {
            t.unify_arguments(&merged);
        }
        t
    }

    fn unify_arguments(&mut self, merged: &[ArgumentSpec]) {
        for seg in &mut self.segments {
            let Segment::Placeholder(p) = seg else { continue };
            match &mut p.kind {
                Kind::Argument(spec) => {
                    if let Some(m) = merged.iter().find(|m| m.name == spec.name) {
                        spec.clone_from(m);
                    }
                }
                Kind::Calculator { expression } => expression.unify_arguments(merged),
                _ => {}
            }
        }
    }

    /// True if at least one placeholder was recognised (otherwise rendering returns the text unchanged,
    /// minus `\{` escapes).
    pub fn has_placeholders(&self) -> bool {
        self.segments.iter().any(|s| matches!(s, Segment::Placeholder(_)))
    }

    /// The distinct arguments in order of first appearance (including those inside `{calculator}`
    /// expressions). Repeated names are merged: the first `default` / non-empty `options` win.
    pub fn arguments(&self) -> Vec<ArgumentSpec> {
        let mut out: Vec<ArgumentSpec> = Vec::new();
        self.collect_arguments(&mut out);
        out
    }

    fn collect_arguments(&self, out: &mut Vec<ArgumentSpec>) {
        for seg in &self.segments {
            let Segment::Placeholder(p) = seg else { continue };
            match &p.kind {
                Kind::Argument(spec) => match out.iter_mut().find(|a| a.name == spec.name) {
                    Some(existing) => {
                        if existing.default.is_none() {
                            existing.default.clone_from(&spec.default);
                        }
                        if existing.options.is_empty() {
                            existing.options.clone_from(&spec.options);
                        }
                    }
                    None => out.push(spec.clone()),
                },
                Kind::Calculator { expression } => expression.collect_arguments(out),
                _ => {}
            }
        }
    }

    /// What the template needs from the environment.
    pub fn requirements(&self) -> Requirements {
        let mut r = Requirements::default();
        self.collect_requirements(&mut r);
        r
    }

    fn collect_requirements(&self, r: &mut Requirements) {
        for seg in &self.segments {
            let Segment::Placeholder(p) = seg else { continue };
            match &p.kind {
                Kind::Clipboard { offset } => r.clipboard_depth = r.clipboard_depth.max(offset.saturating_add(1)),
                Kind::Selection => r.selection = true,
                Kind::Cursor => r.cursor = true,
                Kind::Date { .. } => r.date = true,
                Kind::Uuid => {}
                Kind::Argument(_) => r.arguments = true,
                Kind::Snippet { .. } => r.snippets = true,
                Kind::Calculator { expression } => {
                    r.calculator = true;
                    expression.collect_requirements(r);
                }
                Kind::BrowserTab(_) => r.browser_tab = true,
            }
        }
    }

    /// Renders the template. Never fails; missing values render empty.
    pub fn render(&self, ctx: &Context) -> Rendered {
        let mut r = Renderer { ctx, out: String::new(), chars: 0, cursor: None, nested: false };
        r.template(self, ctx.default_encoding);
        Rendered { text: r.out, cursor: r.cursor }
    }
}

/// Returns template source that renders exactly as `text` (every `{` is escaped as `\{`).
/// Useful when importing plain text from other tools.
pub fn escape(text: &str) -> String {
    text.replace('{', "\\{")
}

/// Percent-encodes everything except RFC 3986 unreserved characters (`A-Z a-z 0-9 - . _ ~`), as UTF-8.
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(char::from(b"0123456789ABCDEF"[usize::from(b >> 4)]));
            out.push(char::from(b"0123456789ABCDEF"[usize::from(b & 0xF)]));
        }
    }
    out
}

fn json_stringify(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| String::from("\"\""))
}

// ---------------------------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------------------------

struct Parser {
    /// Unnamed arguments seen so far.
    positional: usize,
}

impl Parser {
    fn template(&mut self, src: &str) -> Template {
        let mut segments = Vec::new();
        let mut text = String::new();
        let mut rest = src;
        while let Some(c) = rest.chars().next() {
            if c == '\\' && rest[1..].starts_with('{') {
                text.push('{');
                rest = &rest[2..];
                continue;
            }
            if c == '{' {
                let saved = self.positional;
                if let Some((placeholder, used)) = self.placeholder(rest) {
                    if !text.is_empty() {
                        segments.push(Segment::Text(std::mem::take(&mut text)));
                    }
                    segments.push(Segment::Placeholder(placeholder));
                    rest = &rest[used..];
                    continue;
                }
                self.positional = saved;
            }
            text.push(c);
            rest = &rest[c.len_utf8()..];
        }
        if !text.is_empty() {
            segments.push(Segment::Text(text));
        }
        Template { segments }
    }

    /// Parses a placeholder at the start of `s` (which begins with `{`). Returns it and the bytes used.
    fn placeholder(&mut self, s: &str) -> Option<(Placeholder, usize)> {
        let mut lx = Lexer { s, pos: 1 };
        let name = lx.ident()?;
        let mut attrs: Vec<(&str, String)> = Vec::new();
        let mut positional: Vec<String> = Vec::new();
        let mut modifiers = Vec::new();
        loop {
            let spaced = lx.skip_ws();
            match lx.peek()? {
                '}' => {
                    lx.bump();
                    break;
                }
                '|' => {
                    lx.bump();
                    lx.skip_ws();
                    modifiers.push(Modifier::from_name(lx.ident()?)?);
                }
                _ if !modifiers.is_empty() || !spaced => return None,
                '"' => positional.push(lx.quoted()?),
                _ => {
                    let key = lx.ident()?;
                    lx.skip_ws();
                    if !lx.eat('=') {
                        return None;
                    }
                    lx.skip_ws();
                    let value = if lx.peek()? == '"' { lx.quoted()? } else { lx.bare()? };
                    attrs.push((key, value));
                }
            }
        }
        let attr = |key: &str| attrs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone());
        let kind = match name {
            "clipboard" => Kind::Clipboard {
                offset: match attr("offset") {
                    None => 0,
                    Some(v) => v.trim().strip_prefix('+').unwrap_or(v.trim()).parse().ok()?,
                },
            },
            "selection" => Kind::Selection,
            "cursor" => Kind::Cursor,
            "uuid" => Kind::Uuid,
            "date" | "time" | "datetime" | "day" => Kind::Date {
                kind: match name {
                    "date" => DateKind::Date,
                    "time" => DateKind::Time,
                    "datetime" => DateKind::DateTime,
                    _ => DateKind::Day,
                },
                offset: match attr("offset") {
                    None => DateOffset::default(),
                    Some(v) => DateOffset::parse(&v)?,
                },
                format: attr("format"),
                locale: attr("locale"),
            },
            "argument" => {
                let name = match attr("name").map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()) {
                    Some(n) => n,
                    None => {
                        self.positional += 1;
                        format!("argument{}", self.positional)
                    }
                };
                let options = attr("options")
                    .map(|o| o.split(',').map(str::trim).filter(|o| !o.is_empty()).map(str::to_owned).collect())
                    .unwrap_or_default();
                Kind::Argument(ArgumentSpec { name, default: attr("default"), options })
            }
            "snippet" => Kind::Snippet { name: attr("name").or_else(|| positional.first().cloned())? },
            "calculator" => {
                let expr = attr("expression")
                    .or_else(|| attr("expr"))
                    .or_else(|| positional.first().cloned())
                    .unwrap_or_default();
                Kind::Calculator { expression: self.template(&expr) }
            }
            "browser-tab" => Kind::BrowserTab(BrowserTabRequest { format: attr("format"), selector: attr("selector") }),
            _ => return None,
        };
        Some((Placeholder { kind, modifiers }, lx.pos))
    }
}

struct Lexer<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<char> {
        self.s[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += c.len_utf8();
            true
        } else {
            false
        }
    }

    /// Skips whitespace; returns whether any was skipped.
    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
        self.pos > start
    }

    /// `[A-Za-z][A-Za-z0-9_-]*`
    fn ident(&mut self) -> Option<&'a str> {
        let start = self.pos;
        if !self.peek()?.is_ascii_alphabetic() {
            return None;
        }
        while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            self.bump();
        }
        Some(&self.s[start..self.pos])
    }

    /// A double-quoted string; `\"` and `\\` are escapes, other backslashes are literal.
    fn quoted(&mut self) -> Option<String> {
        if !self.eat('"') {
            return None;
        }
        let mut out = String::new();
        loop {
            match self.bump()? {
                '"' => return Some(out),
                '\\' if matches!(self.peek(), Some('"' | '\\')) => out.push(self.bump()?),
                c => out.push(c),
            }
        }
    }

    /// An unquoted value: everything up to whitespace, `|` or `}`.
    fn bare(&mut self) -> Option<String> {
        let start = self.pos;
        while self.peek().is_some_and(|c| !c.is_whitespace() && c != '|' && c != '}' && c != '"') {
            self.bump();
        }
        (self.pos > start).then(|| self.s[start..self.pos].to_owned())
    }
}

// ---------------------------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------------------------

struct Renderer<'c> {
    ctx: &'c Context,
    out: String,
    chars: usize,
    cursor: Option<usize>,
    /// Rendering a referenced snippet or a calculator expression: no `{snippet}`, no `{cursor}`.
    nested: bool,
}

impl Renderer<'_> {
    fn push(&mut self, s: &str) {
        self.out.push_str(s);
        self.chars += s.chars().count();
    }

    fn template(&mut self, t: &Template, encoding: Encoding) {
        for seg in &t.segments {
            match seg {
                Segment::Text(s) => self.push(s),
                Segment::Placeholder(p) => {
                    if p.kind == Kind::Cursor {
                        if !self.nested && self.cursor.is_none() {
                            self.cursor = Some(self.chars);
                        }
                        continue;
                    }
                    let value = self.value(&p.kind);
                    let value = apply_modifiers(value, &p.modifiers, encoding);
                    self.push(&value);
                }
            }
        }
    }

    fn sub_render(&self, t: &Template) -> String {
        let mut sub = Renderer { ctx: self.ctx, out: String::new(), chars: 0, cursor: None, nested: true };
        sub.template(t, Encoding::None);
        sub.out
    }

    fn value(&self, kind: &Kind) -> String {
        let ctx = self.ctx;
        match kind {
            Kind::Clipboard { offset } => ctx.clipboard.get(*offset).cloned().unwrap_or_default(),
            Kind::Selection => ctx.selection.clone().unwrap_or_default(),
            Kind::Cursor => String::new(),
            Kind::Date { kind, offset, format, locale } => {
                datetime::render(ctx.now, ctx.local_time_zone, *kind, *offset, format.as_deref(), locale.as_deref())
            }
            Kind::Uuid => uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase(),
            Kind::Argument(spec) => ctx
                .arguments
                .get(&spec.name)
                .filter(|v| !v.is_empty())
                .or(spec.default.as_ref())
                .cloned()
                .unwrap_or_default(),
            Kind::Snippet { name } => {
                if self.nested {
                    return String::new();
                }
                match ctx.snippet_lookup.as_ref().and_then(|f| f(name)) {
                    Some(text) => self.sub_render(&Template::parse(&text)),
                    None => String::new(),
                }
            }
            Kind::Calculator { expression } => {
                let expr = self.sub_render(expression);
                let expr = expr.trim();
                if expr.is_empty() {
                    return String::new();
                }
                ctx.calculator.as_ref().and_then(|f| f(expr)).unwrap_or_default()
            }
            Kind::BrowserTab(req) => ctx.browser_tab.as_ref().and_then(|f| f(req)).unwrap_or_default(),
        }
    }
}

fn apply_modifiers(mut v: String, modifiers: &[Modifier], encoding: Encoding) -> String {
    let mut raw = false;
    let mut encoded = false;
    for m in modifiers {
        match m {
            Modifier::Uppercase => v = v.to_uppercase(),
            Modifier::Lowercase => v = v.to_lowercase(),
            Modifier::Trim => v = v.trim().to_owned(),
            Modifier::PercentEncode => {
                v = percent_encode(&v);
                encoded = true;
            }
            Modifier::JsonStringify => v = json_stringify(&v),
            Modifier::Raw => raw = true,
        }
    }
    if encoding == Encoding::Percent && !raw && !encoded {
        v = percent_encode(&v);
    }
    v
}

#[cfg(test)]
mod tests;
