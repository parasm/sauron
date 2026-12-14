//! A deliberately small YAML reader for Espanso match files.
//!
//! Handles what real-world `match/*.yml` files contain: a top-level `matches:` list whose items have
//! `trigger`/`triggers`, `replace` (plain, quoted or block scalar `|`/`>`), `label`, `word`,
//! `propagate_case`, `vars`, `form`, `image_path`, `html`, `markdown`, `regex`. Everything else is
//! ignored. This is not a general YAML parser.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Match {
    pub triggers: Vec<String>,
    pub replace: Option<String>,
    pub label: Option<String>,
    pub has_vars: bool,
    /// Name of an Espanso feature we cannot convert (`form`, `image`, `html`, `markdown`, `regex`).
    pub unsupported: Option<&'static str>,
}

struct Line<'a> {
    indent: usize,
    text: &'a str,
}

fn lines(yaml: &str) -> Vec<Line<'_>> {
    yaml.lines()
        .map(|raw| {
            let raw = raw.trim_end_matches('\r');
            let indent = raw.chars().take_while(|c| *c == ' ').count();
            Line { indent, text: &raw[indent..] }
        })
        .collect()
}

fn is_blank_or_comment(text: &str) -> bool {
    text.is_empty() || text.starts_with('#')
}

/// Parses the `matches:` list. Returns an error only when the document has no `matches:` key at all.
pub(crate) fn parse(yaml: &str) -> Result<Vec<Match>, String> {
    let lines = lines(yaml.trim_start_matches('\u{feff}'));
    let mut i = 0;
    let mut inline = None;
    while i < lines.len() {
        if lines[i].indent == 0
            && let Some(rest) = lines[i].text.strip_prefix("matches:")
            && rest.is_empty() | rest.starts_with([' ', '#', '['])
        {
            inline = Some(rest.trim());
            break;
        }
        i += 1;
    }
    let Some(inline) = inline else {
        return Err("no top-level \"matches:\" key".into());
    };
    if inline.starts_with('[') {
        // Inline flow sequence: only the empty list is meaningful for match files.
        return Ok(Vec::new());
    }
    i += 1;
    let mut out = Vec::new();
    let mut current: Option<(usize, Match)> = None; // (key indent, match)
    while i < lines.len() {
        let line = &lines[i];
        if is_blank_or_comment(line.text.trim()) {
            i += 1;
            continue;
        }
        if line.indent == 0 {
            break; // next top-level key
        }
        if let Some(rest) = line.text.strip_prefix("- ") {
            if let Some((_, m)) = current.take() {
                out.push(m);
            }
            let key_indent = line.indent + 2;
            let mut m = Match::default();
            i = parse_key(&lines, i, key_indent, rest.trim_start(), &mut m);
            current = Some((key_indent, m));
            continue;
        }
        if line.text.trim_end() == "-" {
            if let Some((_, m)) = current.take() {
                out.push(m);
            }
            current = Some((line.indent + 2, Match::default()));
            i += 1;
            continue;
        }
        match &mut current {
            Some((key_indent, m)) if line.indent >= *key_indent => {
                i = parse_key(&lines, i, *key_indent, line.text, m);
            }
            _ => i += 1,
        }
    }
    if let Some((_, m)) = current {
        out.push(m);
    }
    Ok(out)
}

/// Parses the `key: value` at `lines[i]` (`text` is its content without indentation) into `m`,
/// consuming continuation lines of block scalars / lists. Returns the next line index.
fn parse_key(lines: &[Line<'_>], i: usize, key_indent: usize, text: &str, m: &mut Match) -> usize {
    let Some((key, value)) = text.split_once(':') else { return i + 1 };
    let key = key.trim();
    let value = value.trim();
    match key {
        "trigger" => {
            if let Some(v) = scalar(value) {
                m.triggers.push(v);
            }
            i + 1
        }
        "triggers" => {
            if value.starts_with('[') {
                m.triggers.extend(inline_list(value));
                return i + 1;
            }
            let mut j = i + 1;
            while j < lines.len() {
                let l = &lines[j];
                if is_blank_or_comment(l.text.trim()) {
                    j += 1;
                    continue;
                }
                if l.indent < key_indent {
                    break;
                }
                if let Some(item) = l.text.strip_prefix("- ") {
                    if let Some(v) = scalar(item.trim()) {
                        m.triggers.push(v);
                    }
                    j += 1;
                } else {
                    break;
                }
            }
            j
        }
        "replace" => {
            let (v, next) = scalar_or_block(lines, i, key_indent, value);
            m.replace = Some(v);
            next
        }
        "label" => {
            m.label = scalar(value);
            i + 1
        }
        "vars" => {
            m.has_vars = true;
            skip_nested(lines, i, key_indent)
        }
        "form" => {
            m.unsupported = Some("forms");
            skip_nested(lines, i, key_indent)
        }
        "image_path" => {
            m.unsupported = Some("images");
            i + 1
        }
        "html" => {
            m.unsupported = Some("HTML");
            skip_nested(lines, i, key_indent)
        }
        "markdown" => {
            m.unsupported = Some("Markdown");
            skip_nested(lines, i, key_indent)
        }
        "regex" => {
            m.unsupported = Some("regex triggers");
            i + 1
        }
        _ => skip_nested(lines, i, key_indent),
    }
}

/// Skips `lines[i]` and anything indented deeper than `key_indent` after it.
fn skip_nested(lines: &[Line<'_>], i: usize, key_indent: usize) -> usize {
    let mut j = i + 1;
    while j < lines.len() {
        let l = &lines[j];
        if is_blank_or_comment(l.text.trim()) || l.indent > key_indent {
            j += 1;
        } else {
            break;
        }
    }
    j
}

fn scalar_or_block(lines: &[Line<'_>], i: usize, key_indent: usize, value: &str) -> (String, usize) {
    let style = value.trim_end_matches(['-', '+']);
    if matches!(style, "|" | ">") || (value.starts_with(['|', '>']) && value.len() <= 2) {
        let folded = value.starts_with('>');
        let chomp_strip = value.ends_with('-');
        let chomp_keep = value.ends_with('+');
        let mut body: Vec<String> = Vec::new();
        let mut block_indent = None;
        let mut j = i + 1;
        while j < lines.len() {
            let l = &lines[j];
            if l.text.is_empty() {
                body.push(String::new());
                j += 1;
                continue;
            }
            if l.indent <= key_indent {
                break;
            }
            let ind = *block_indent.get_or_insert(l.indent);
            // Lines indented deeper than the block keep their extra indentation.
            let extra = l.indent.saturating_sub(ind);
            let mut s = " ".repeat(extra);
            s.push_str(l.text);
            body.push(s);
            j += 1;
        }
        // Trailing blank lines belong to chomping.
        let mut trailing = 0;
        while body.last().is_some_and(String::is_empty) {
            body.pop();
            trailing += 1;
        }
        let mut out = if folded { fold(&body) } else { body.join("\n") };
        if !chomp_strip && !out.is_empty() {
            out.push('\n');
            if chomp_keep {
                for _ in 0..trailing {
                    out.push('\n');
                }
            }
        }
        return (out, j);
    }
    (scalar(value).unwrap_or_default(), i + 1)
}

fn fold(body: &[String]) -> String {
    let mut out = String::new();
    let mut prev_blank = true;
    for line in body {
        if line.is_empty() {
            out.push('\n');
            prev_blank = true;
            continue;
        }
        if !prev_blank {
            out.push(' ');
        }
        out.push_str(line);
        prev_blank = false;
    }
    out
}

fn inline_list(value: &str) -> Vec<String> {
    let inner = value.trim().trim_start_matches('[').trim_end_matches(']');
    inner.split(',').filter_map(|s| scalar(s.trim())).filter(|s| !s.is_empty()).collect()
}

/// A plain or quoted YAML scalar (one line). Comments after plain scalars are stripped.
fn scalar(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value == "~" || value == "null" {
        return None;
    }
    if let Some(rest) = value.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('0') => out.push('\0'),
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('/') => out.push('/'),
                    Some('x') => {
                        let hex: String = chars.by_ref().take(2).collect();
                        push_code(&mut out, &hex);
                    }
                    Some('u') => {
                        let hex: String = chars.by_ref().take(4).collect();
                        push_code(&mut out, &hex);
                    }
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                },
                c => out.push(c),
            }
        }
        return Some(out);
    }
    if let Some(rest) = value.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    break;
                }
            } else {
                out.push(c);
            }
        }
        return Some(out);
    }
    // Plain scalar: strip a trailing " # comment".
    let plain = match value.find(" #") {
        Some(pos) => value[..pos].trim_end(),
        None => value,
    };
    Some(plain.to_owned())
}

fn push_code(out: &mut String, hex: &str) {
    if let Some(c) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) {
        out.push(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_matches() {
        let yaml = r#"
# Espanso sample
matches:
  - trigger: ":espanso"
    replace: "Hi there!"
  - trigger: :date
    replace: "{{mydate}}"
    vars:
      - name: mydate
        type: date
        params:
          format: "%m/%d/%Y"
  - triggers: [":hi", ":hello"]
    label: Greeting
    replace: Hello "friend"   # comment
"#;
        let ms = parse(yaml).unwrap();
        assert_eq!(ms.len(), 3);
        assert_eq!(ms[0].triggers, [":espanso"]);
        assert_eq!(ms[0].replace.as_deref(), Some("Hi there!"));
        assert_eq!(ms[1].triggers, [":date"]);
        assert!(ms[1].has_vars);
        assert_eq!(ms[2].triggers, [":hi", ":hello"]);
        assert_eq!(ms[2].label.as_deref(), Some("Greeting"));
        assert_eq!(ms[2].replace.as_deref(), Some("Hello \"friend\""));
    }

    #[test]
    fn block_scalars() {
        let yaml = "matches:\n  - trigger: :sig\n    replace: |\n      Best,\n        indented\n      Paras\n\n  - trigger: :fold\n    replace: >-\n      a\n      b\n\n      c\n  - trigger: :keep\n    replace: |+\n      x\n\n\n  - trigger: :last\n    replace: 'it''s'\n";
        let ms = parse(yaml).unwrap();
        assert_eq!(ms[0].replace.as_deref(), Some("Best,\n  indented\nParas\n"));
        assert_eq!(ms[1].replace.as_deref(), Some("a b\nc"));
        assert_eq!(ms[2].replace.as_deref(), Some("x\n\n\n"));
        assert_eq!(ms[3].replace.as_deref(), Some("it's"));
    }

    #[test]
    fn triggers_list_and_unsupported() {
        let yaml = r#"
matches:
  - triggers:
      - ":a"
      - ":b"
    replace: ab
  - trigger: ":img"
    image_path: "$CONFIG/images/x.png"
  - trigger: ":form"
    form: "Hi [[name]]"
  - regex: ":g(?P<n>.*)\\."
    replace: "got {{n}}"
  - trigger: ":html"
    html: "<b>x</b>"
  -
    trigger: ":dash"
    replace: dash
"#;
        let ms = parse(yaml).unwrap();
        assert_eq!(ms[0].triggers, [":a", ":b"]);
        assert_eq!(ms[0].replace.as_deref(), Some("ab"));
        assert_eq!(ms[1].unsupported, Some("images"));
        assert_eq!(ms[2].unsupported, Some("forms"));
        assert_eq!(ms[3].unsupported, Some("regex triggers"));
        assert_eq!(ms[4].unsupported, Some("HTML"));
        assert_eq!(ms[5].triggers, [":dash"]);
        assert_eq!(ms[5].replace.as_deref(), Some("dash"));
    }

    #[test]
    fn escapes_in_double_quotes() {
        assert_eq!(scalar(r#""a\nb\t\"c\" é \x41""#).unwrap(), "a\nb\t\"c\" é A");
        assert_eq!(scalar("plain # c").unwrap(), "plain");
        assert_eq!(scalar("a#b").unwrap(), "a#b");
        assert_eq!(scalar("~"), None);
    }

    #[test]
    fn other_top_level_keys_are_ignored() {
        let yaml =
            "global_vars:\n  - name: x\n    type: date\nmatches:\n  - trigger: :a\n    replace: b\nbackend: Inject\n";
        let ms = parse(yaml).unwrap();
        assert_eq!(ms.len(), 1);
        assert!(parse("foo: bar\n").is_err());
        assert_eq!(parse("matches: []\n").unwrap().len(), 0);
    }
}
