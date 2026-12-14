//! Valve KeyValues text format (`.vdf`, `.acf`): nested `"key" "value"` /
//! `"key" { … }` pairs. Comments (`//`), `#base`/`#include` directives and
//! `[$CONDITION]` tags are skipped. Keys are matched case-insensitively.

/// A KeyValues node: a string, or an ordered list of child pairs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// A leaf string.
    Str(String),
    /// A block; duplicate keys are kept in order.
    Obj(Vec<(String, Value)>),
}

/// A parse failure with a 1-based line number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VdfError {
    /// Line where the problem was noticed.
    pub line: usize,
    /// What went wrong.
    pub message: String,
}

impl std::fmt::Display for VdfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for VdfError {}

impl Value {
    /// The first child with this key (case-insensitive).
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries().iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v)
    }

    /// Follows a path of keys.
    pub fn get_path(&self, path: &[&str]) -> Option<&Value> {
        path.iter().try_fold(self, |node, key| node.get(key))
    }

    /// The string value of a child, if it is a leaf.
    pub fn str_of(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    /// The string, if this is a leaf.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            Self::Obj(_) => None,
        }
    }

    /// The child pairs (empty for a leaf).
    pub fn entries(&self) -> &[(String, Value)] {
        match self {
            Self::Obj(entries) => entries,
            Self::Str(_) => &[],
        }
    }

    /// `true` for a block.
    pub fn is_obj(&self) -> bool {
        matches!(self, Self::Obj(_))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Str(String),
    Open,
    Close,
}

struct Lexer<'a> {
    rest: &'a str,
    line: usize,
}

impl Lexer<'_> {
    fn error(&self, message: impl Into<String>) -> VdfError {
        VdfError { line: self.line, message: message.into() }
    }

    fn bump(&mut self, n: usize) {
        self.line += self.rest[..n].matches('\n').count();
        self.rest = &self.rest[n..];
    }

    fn skip_trivia(&mut self) {
        loop {
            let trimmed = self.rest.trim_start();
            self.bump(self.rest.len() - trimmed.len());
            if self.rest.starts_with("//") || self.rest.starts_with('#') || self.rest.starts_with('[') {
                // Comments, `#base "x"` directives and `[$WIN32]` conditionals run to
                // the end of the line (conditionals may be followed by nothing useful).
                let end = self.rest.find('\n').unwrap_or(self.rest.len());
                self.bump(end);
            } else {
                return;
            }
        }
    }

    fn next(&mut self) -> Result<Option<Token>, VdfError> {
        self.skip_trivia();
        let mut chars = self.rest.chars();
        let Some(first) = chars.next() else { return Ok(None) };
        match first {
            '{' => {
                self.bump(1);
                Ok(Some(Token::Open))
            }
            '}' => {
                self.bump(1);
                Ok(Some(Token::Close))
            }
            '"' => {
                let mut out = String::new();
                let mut idx = 1;
                let bytes = self.rest.as_bytes();
                loop {
                    match bytes.get(idx) {
                        None => return Err(self.error("unterminated string")),
                        Some(b'"') => {
                            idx += 1;
                            break;
                        }
                        Some(b'\\') => {
                            let escaped = match bytes.get(idx + 1) {
                                Some(b'n') => '\n',
                                Some(b't') => '\t',
                                Some(b'"') => '"',
                                Some(b'\\') => '\\',
                                Some(&other) => {
                                    // Unknown escape: keep both characters (Valve does).
                                    out.push('\\');
                                    out.push(other as char);
                                    idx += 2;
                                    continue;
                                }
                                None => return Err(self.error("unterminated string")),
                            };
                            out.push(escaped);
                            idx += 2;
                        }
                        Some(_) => {
                            // Copy one UTF-8 character.
                            let ch = self.rest[idx..].chars().next().unwrap_or('\u{FFFD}');
                            out.push(ch);
                            idx += ch.len_utf8();
                        }
                    }
                }
                self.bump(idx);
                Ok(Some(Token::Str(out)))
            }
            _ => {
                let end = self.rest.find(|c: char| c.is_whitespace() || matches!(c, '{' | '}' | '"')).unwrap_or(self.rest.len());
                let word = self.rest[..end].to_owned();
                self.bump(end);
                Ok(Some(Token::Str(word)))
            }
        }
    }
}

/// Parses a KeyValues document. The result is an [`Value::Obj`] holding the root
/// pair(s), so `parse(text)?.get("AppState")` reaches an `.acf` file's content.
pub fn parse(text: &str) -> Result<Value, VdfError> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut lexer = Lexer { rest: text, line: 1 };
    let mut root = Vec::new();
    parse_pairs(&mut lexer, &mut root, 0)?;
    Ok(Value::Obj(root))
}

fn parse_pairs(lexer: &mut Lexer<'_>, out: &mut Vec<(String, Value)>, depth: usize) -> Result<(), VdfError> {
    if depth > 64 {
        return Err(lexer.error("nesting too deep"));
    }
    loop {
        let key = match lexer.next()? {
            None if depth == 0 => return Ok(()),
            None => return Err(lexer.error("unexpected end of file: missing `}`")),
            Some(Token::Close) if depth > 0 => return Ok(()),
            Some(Token::Close) => return Err(lexer.error("unexpected `}`")),
            Some(Token::Open) => return Err(lexer.error("expected a key before `{`")),
            Some(Token::Str(key)) => key,
        };
        let value = match lexer.next()? {
            Some(Token::Str(s)) => Value::Str(s),
            Some(Token::Open) => {
                let mut children = Vec::new();
                parse_pairs(lexer, &mut children, depth + 1)?;
                Value::Obj(children)
            }
            Some(Token::Close) => return Err(lexer.error(format!("key `{key}` has no value"))),
            None => return Err(lexer.error(format!("key `{key}` has no value"))),
        };
        out.push((key, value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_pairs() {
        let v = parse("\"AppState\"\n{\n\t\"appid\"\t\t\"570\"\n\t\"name\"\t\t\"Dota 2\"\n\t\"InstalledDepots\"\n\t{\n\t\t\"373301\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"1\"\n\t\t}\n\t}\n}\n").unwrap();
        let app = v.get("appstate").unwrap();
        assert_eq!(app.str_of("appid"), Some("570"));
        assert_eq!(app.str_of("NAME"), Some("Dota 2"));
        assert_eq!(v.get_path(&["AppState", "InstalledDepots", "373301", "manifest"]).and_then(Value::as_str), Some("1"));
        assert_eq!(v.get_path(&["AppState", "missing"]), None);
        assert!(app.get("InstalledDepots").unwrap().is_obj());
        assert_eq!(app.get("appid").unwrap().entries(), &[]);
    }

    #[test]
    fn escapes_comments_directives_and_unquoted_tokens() {
        let src = "#base \"other.vdf\"\n// comment { not parsed }\n\"root\"\n{\n\tkey value // trailing\n\t\"quoted\" \"a \\\"b\\\" \\\\ c\\n\"\n\t\"cond\" \"x\" [$WIN32]\n\t\"path\" \"C:\\\\Steam\"\n\t\"weird\" \"\\q\"\n}\n";
        let v = parse(src).unwrap();
        let root = v.get("root").unwrap();
        assert_eq!(root.str_of("key"), Some("value"));
        assert_eq!(root.str_of("quoted"), Some("a \"b\" \\ c\n"));
        assert_eq!(root.str_of("cond"), Some("x"));
        assert_eq!(root.str_of("path"), Some("C:\\Steam"));
        assert_eq!(root.str_of("weird"), Some("\\q"));
        assert_eq!(root.entries().len(), 5);
    }

    #[test]
    fn duplicate_keys_and_multiple_roots() {
        let v = parse("\"a\" \"1\"\n\"a\" \"2\"\n\"b\" { }\n").unwrap();
        assert_eq!(v.entries().len(), 3);
        assert_eq!(v.str_of("a"), Some("1"));
        assert_eq!(v.get("b"), Some(&Value::Obj(vec![])));
        assert_eq!(parse("").unwrap(), Value::Obj(vec![]));
        assert_eq!(parse("\u{FEFF}\"k\" \"v\"").unwrap().str_of("k"), Some("v"));
        assert_eq!(parse("\"ünï\" \"cødé\"").unwrap().str_of("ünï"), Some("cødé"));
    }

    #[test]
    fn errors_carry_line_numbers() {
        let e = parse("\"a\"\n{\n\"b\" \"1\"\n").unwrap_err();
        assert_eq!(e.line, 4);
        assert!(e.message.contains("missing `}`"), "{e}");
        let e = parse("\"a\" \"unterminated\n").unwrap_err();
        assert_eq!(e.line, 1);
        assert_eq!(parse("}").unwrap_err().message, "unexpected `}`");
        assert_eq!(parse("{").unwrap_err().message, "expected a key before `{`");
        assert_eq!(parse("\"k\"").unwrap_err().message, "key `k` has no value");
        assert_eq!(parse("\"a\" { \"k\" }").unwrap_err().message, "key `k` has no value");
        let deep = format!("{}\"k\" \"v\"{}", "\"n\" {".repeat(70), "}".repeat(70));
        assert_eq!(parse(&deep).unwrap_err().message, "nesting too deep");
    }
}
