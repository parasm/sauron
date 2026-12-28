//! The pure keyword-matching state machine behind the expander.
//!
//! The keyboard hook turns key events into [`Input`]s and feeds them to a [`Matcher`], which keeps
//! the characters of the word being typed and answers with an [`Expansion`] when a keyword is
//! complete. Nothing here touches the operating system, so every rule is unit-tested.

use std::fmt;

use serde::{Deserialize, Serialize};

/// When a typed keyword expands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpansionMode {
    /// As soon as the last character of the keyword is typed.
    #[default]
    Immediately,
    /// When a delimiter (space, Enter, Tab or punctuation) follows the keyword; the delimiter is kept.
    AfterDelimiterKeep,
    /// Like [`AfterDelimiterKeep`](Self::AfterDelimiterKeep), but the delimiter is removed as well.
    AfterDelimiterDiscard,
}

impl ExpansionMode {
    /// True for the two after-delimiter modes.
    pub fn waits_for_delimiter(self) -> bool {
        !matches!(self, Self::Immediately)
    }
}

/// Characters that end a word in the after-delimiter modes (Enter and Tab always do).
pub const DEFAULT_DELIMITERS: &str = " .,;:!?)]}>\"'";

/// Settings of the [`Matcher`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatcherConfig {
    /// When keywords expand.
    pub mode: ExpansionMode,
    /// Also expand a keyword typed directly after a letter, digit or underscore (`xsig` → `x` + snippet).
    /// Keywords starting with punctuation (`;sig`) always expand after a word.
    pub expand_within_words: bool,
    /// Delimiters for the after-delimiter modes. Enter and Tab are delimiters regardless.
    pub delimiters: Vec<char>,
}

impl Default for MatcherConfig {
    fn default() -> Self {
        Self {
            mode: ExpansionMode::Immediately,
            expand_within_words: false,
            delimiters: DEFAULT_DELIMITERS.chars().collect(),
        }
    }
}

/// One thing the user did, as seen by the keyboard hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// A printable character, as resolved by the active keyboard layout.
    Char(char),
    /// The Enter key.
    Enter,
    /// The Tab key.
    Tab,
    /// Backspace: the last typed character is gone.
    Backspace,
    /// Anything that ends the word being typed: Esc, arrows, Home/End/PgUp/PgDn/Delete, a Ctrl/Alt/Win
    /// (on macOS ⌃/⌘) chord, a mouse click or a foreground-window change; on macOS also a character key
    /// that repeats because it is held down.
    Reset,
}

/// The delimiter that triggered an expansion in the after-delimiter modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delimiter {
    /// A typed character (space, punctuation).
    Char(char),
    /// The Enter key.
    Enter,
    /// The Tab key.
    Tab,
}

/// What the hook should do: replace the last `delete_chars` typed characters with the snippet for
/// `keyword`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expansion {
    /// The keyword that was typed.
    pub keyword: String,
    /// Characters to delete (Backspace presses) before inserting: the keyword's length in `char`s,
    /// plus one when a delimiter triggered the match (it was typed and sits after the keyword).
    pub delete_chars: usize,
    /// The delimiter to type again after the snippet ([`ExpansionMode::AfterDelimiterKeep`] only).
    pub restore_delimiter: Option<Delimiter>,
}

struct Keyword {
    text: String,
    chars: Vec<char>,
}

/// Tracks the word being typed and recognises keywords. See the [`expander`](crate::expander) docs.
pub struct Matcher {
    config: MatcherConfig,
    /// Longest first, so the longest keyword wins when several end at the same position.
    keywords: Vec<Keyword>,
    buffer: Vec<char>,
    capacity: usize,
}

impl fmt::Debug for Matcher {
    /// Deliberately omits the buffer contents.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Matcher")
            .field("config", &self.config)
            .field("keywords", &self.keywords.len())
            .field("buffered_chars", &self.buffer.len())
            .finish()
    }
}

impl Default for Matcher {
    fn default() -> Self {
        Self::new(MatcherConfig::default())
    }
}

impl Matcher {
    /// A matcher with no keywords.
    pub fn new(config: MatcherConfig) -> Self {
        let mut m = Self { config, keywords: Vec::new(), buffer: Vec::new(), capacity: 2 };
        m.set_keywords(Vec::<String>::new());
        m
    }

    /// Replaces the keyword set (case-sensitive; empty strings and duplicates are dropped). The
    /// current word is kept.
    pub fn set_keywords<I, S>(&mut self, keywords: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut kws: Vec<Keyword> = Vec::new();
        for k in keywords {
            let text: String = k.into();
            if text.is_empty() || kws.iter().any(|existing| existing.text == text) {
                continue;
            }
            let chars = text.chars().collect();
            kws.push(Keyword { text, chars });
        }
        kws.sort_by(|a, b| b.chars.len().cmp(&a.chars.len()).then_with(|| a.text.cmp(&b.text)));
        // Keep one character before the longest keyword for the within-word rule.
        self.capacity = kws.first().map_or(1, |k| k.chars.len()) + 1;
        self.keywords = kws;
        self.trim();
    }

    /// Replaces the settings and forgets the current word.
    pub fn set_config(&mut self, config: MatcherConfig) {
        self.config = config;
        self.reset();
    }

    /// The current settings.
    pub fn config(&self) -> &MatcherConfig {
        &self.config
    }

    /// Number of keywords.
    pub fn keyword_count(&self) -> usize {
        self.keywords.len()
    }

    /// Forgets the current word.
    pub fn reset(&mut self) {
        self.buffer.clear();
    }

    /// Number of characters currently remembered.
    pub fn buffered_chars(&self) -> usize {
        self.buffer.len()
    }

    /// Processes one input and says whether a keyword should expand. After an expansion the word is
    /// forgotten, so the keyword must be typed again to expand again.
    pub fn feed(&mut self, input: Input) -> Option<Expansion> {
        match input {
            Input::Reset => {
                self.reset();
                None
            }
            Input::Backspace => {
                self.buffer.pop();
                None
            }
            Input::Enter => {
                let r = self.delimiter_match(Delimiter::Enter);
                self.reset();
                r
            }
            Input::Tab => {
                let r = self.delimiter_match(Delimiter::Tab);
                self.reset();
                r
            }
            Input::Char(c) if c.is_control() => {
                self.reset();
                None
            }
            Input::Char(c) => {
                if self.config.mode.waits_for_delimiter() && self.config.delimiters.contains(&c) {
                    if let Some(exp) = self.delimiter_match(Delimiter::Char(c)) {
                        self.reset();
                        return Some(exp);
                    }
                    self.push(c);
                    return None;
                }
                self.push(c);
                if self.config.mode.waits_for_delimiter() {
                    return None;
                }
                let kw = self.ending_keyword()?;
                let exp = Expansion { delete_chars: kw.chars.len(), restore_delimiter: None, keyword: kw.text.clone() };
                self.reset();
                Some(exp)
            }
        }
    }

    fn push(&mut self, c: char) {
        self.buffer.push(c);
        self.trim();
    }

    fn trim(&mut self) {
        if self.buffer.len() > self.capacity {
            let excess = self.buffer.len() - self.capacity;
            self.buffer.drain(..excess);
        }
    }

    fn delimiter_match(&self, delimiter: Delimiter) -> Option<Expansion> {
        if !self.config.mode.waits_for_delimiter() {
            return None;
        }
        let kw = self.ending_keyword()?;
        Some(Expansion {
            keyword: kw.text.clone(),
            delete_chars: kw.chars.len() + 1,
            restore_delimiter: matches!(self.config.mode, ExpansionMode::AfterDelimiterKeep).then_some(delimiter),
        })
    }

    /// The longest keyword the buffer ends with, honouring the within-word rule.
    fn ending_keyword(&self) -> Option<&Keyword> {
        let len = self.buffer.len();
        self.keywords.iter().find(|kw| {
            let n = kw.chars.len();
            if n == 0 || n > len || self.buffer[len - n..] != kw.chars[..] {
                return false;
            }
            self.config.expand_within_words || self.boundary_before(len - n, kw)
        })
    }

    /// True when a keyword starting at `start` is not glued to the word before it.
    fn boundary_before(&self, start: usize, kw: &Keyword) -> bool {
        if start == 0 {
            return true;
        }
        !is_word_char(self.buffer[start - 1]) || !kw.chars.first().copied().is_some_and(is_word_char)
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matcher(mode: ExpansionMode, within_words: bool, keywords: &[&str]) -> Matcher {
        let mut m = Matcher::new(MatcherConfig { mode, expand_within_words: within_words, ..MatcherConfig::default() });
        m.set_keywords(keywords.iter().copied());
        m
    }

    /// Feeds every char of `s`; returns the expansions in order.
    fn type_str(m: &mut Matcher, s: &str) -> Vec<Expansion> {
        s.chars().filter_map(|c| m.feed(Input::Char(c))).collect()
    }

    fn exp(keyword: &str, delete_chars: usize, restore: Option<Delimiter>) -> Expansion {
        Expansion { keyword: keyword.into(), delete_chars, restore_delimiter: restore }
    }

    use ExpansionMode::{AfterDelimiterDiscard as Discard, AfterDelimiterKeep as Keep, Immediately};

    // ---------------------------------------------------------------------------- immediately

    #[test]
    fn immediately_expands_on_last_char() {
        let mut m = matcher(Immediately, false, &[";sig"]);
        assert_eq!(m.feed(Input::Char(';')), None);
        assert_eq!(m.feed(Input::Char('s')), None);
        assert_eq!(m.feed(Input::Char('i')), None);
        assert_eq!(m.feed(Input::Char('g')), Some(exp(";sig", 4, None)));
        assert_eq!(m.buffered_chars(), 0, "word forgotten after expansion");
        // Typing on does not re-trigger until the keyword is typed again.
        assert_eq!(type_str(&mut m, "sig"), vec![]);
        assert_eq!(type_str(&mut m, " ;sig"), vec![exp(";sig", 4, None)]);
    }

    #[test]
    fn immediately_longest_keyword_wins() {
        let mut m = matcher(Immediately, true, &["sig", ";sig", "ig"]);
        assert_eq!(type_str(&mut m, ";sig"), vec![exp(";sig", 4, None)]);
        let mut m = matcher(Immediately, true, &["ig", "sig", ";sig"]);
        assert_eq!(type_str(&mut m, "xsig"), vec![exp("sig", 3, None)]);
    }

    #[test]
    fn immediately_shorter_prefix_keyword_fires_first() {
        // Inherent to the mode: "abc" can never be typed once "ab" expands.
        let mut m = matcher(Immediately, true, &["ab", "abc"]);
        assert_eq!(type_str(&mut m, "abc"), vec![exp("ab", 2, None)]);
    }

    #[test]
    fn immediately_treats_delimiters_as_plain_chars() {
        let mut m = matcher(Immediately, false, &["a b"]);
        assert_eq!(type_str(&mut m, "a b"), vec![exp("a b", 3, None)]);
        let mut m = matcher(Immediately, false, &["sig"]);
        assert_eq!(type_str(&mut m, "sig."), vec![exp("sig", 3, None)]);
    }

    #[test]
    fn enter_and_tab_reset_in_immediately_mode() {
        for key in [Input::Enter, Input::Tab] {
            let mut m = matcher(Immediately, false, &["sig"]);
            assert_eq!(type_str(&mut m, "si"), vec![]);
            assert_eq!(m.feed(key), None);
            assert_eq!(type_str(&mut m, "g"), vec![]);
            // (" " because the stray "g" would otherwise glue to the keyword.)
            assert_eq!(type_str(&mut m, " sig"), vec![exp("sig", 3, None)]);
        }
    }

    // ---------------------------------------------------------------------------- within words

    #[test]
    fn within_words_off_blocks_keywords_glued_to_a_word() {
        let mut m = matcher(Immediately, false, &["sig"]);
        assert_eq!(type_str(&mut m, "xsig"), vec![]);
        assert_eq!(type_str(&mut m, "1sig"), vec![]);
        assert_eq!(type_str(&mut m, "_sig"), vec![]);
        assert_eq!(type_str(&mut m, "ésig"), vec![]);
        assert_eq!(type_str(&mut m, " sig"), vec![exp("sig", 3, None)]);
        assert_eq!(type_str(&mut m, ".sig"), vec![exp("sig", 3, None)]);
        assert_eq!(type_str(&mut m, "(sig"), vec![exp("sig", 3, None)]);
    }

    #[test]
    fn within_words_off_still_allows_punctuation_keywords_after_a_word() {
        let mut m = matcher(Immediately, false, &[";sig", "!email", "/cmd", "$price"]);
        assert_eq!(type_str(&mut m, "hello;sig"), vec![exp(";sig", 4, None)]);
        assert_eq!(type_str(&mut m, "x!email"), vec![exp("!email", 6, None)]);
        assert_eq!(type_str(&mut m, "9/cmd"), vec![exp("/cmd", 4, None)]);
        assert_eq!(type_str(&mut m, "a$price"), vec![exp("$price", 6, None)]);
    }

    #[test]
    fn within_words_on_expands_anywhere() {
        let mut m = matcher(Immediately, true, &["sig"]);
        assert_eq!(type_str(&mut m, "xsig"), vec![exp("sig", 3, None)]);
        assert_eq!(type_str(&mut m, "1_sig"), vec![exp("sig", 3, None)]);
    }

    #[test]
    fn within_words_rule_applies_after_delimiters_too() {
        let mut m = matcher(Keep, false, &["sig"]);
        assert_eq!(type_str(&mut m, "xsig "), vec![]);
        assert_eq!(type_str(&mut m, "x sig "), vec![exp("sig", 4, Some(Delimiter::Char(' ')))]);
        let mut m = matcher(Discard, true, &["sig"]);
        assert_eq!(type_str(&mut m, "xsig "), vec![exp("sig", 4, None)]);
    }

    // ------------------------------------------------------------------------ after delimiter

    #[test]
    fn after_delimiter_keep_waits_for_a_delimiter() {
        let mut m = matcher(Keep, false, &[";sig"]);
        assert_eq!(type_str(&mut m, ";sig"), vec![]);
        assert_eq!(m.feed(Input::Char(' ')), Some(exp(";sig", 5, Some(Delimiter::Char(' ')))));
        assert_eq!(m.buffered_chars(), 0);
    }

    #[test]
    fn after_delimiter_discard_drops_the_delimiter() {
        let mut m = matcher(Discard, false, &[";sig"]);
        assert_eq!(type_str(&mut m, ";sig "), vec![exp(";sig", 5, None)]);
    }

    #[test]
    fn after_delimiter_enter_and_tab() {
        let mut m = matcher(Keep, false, &[";sig"]);
        assert_eq!(type_str(&mut m, ";sig"), vec![]);
        assert_eq!(m.feed(Input::Enter), Some(exp(";sig", 5, Some(Delimiter::Enter))));
        assert_eq!(type_str(&mut m, ";sig"), vec![]);
        assert_eq!(m.feed(Input::Tab), Some(exp(";sig", 5, Some(Delimiter::Tab))));
        let mut m = matcher(Discard, false, &[";sig"]);
        type_str(&mut m, ";sig");
        assert_eq!(m.feed(Input::Enter), Some(exp(";sig", 5, None)));
        type_str(&mut m, ";sig");
        assert_eq!(m.feed(Input::Tab), Some(exp(";sig", 5, None)));
    }

    #[test]
    fn after_delimiter_enter_without_match_forgets_the_word() {
        let mut m = matcher(Keep, false, &[";sig"]);
        assert_eq!(type_str(&mut m, ";si"), vec![]);
        assert_eq!(m.feed(Input::Enter), None);
        assert_eq!(m.buffered_chars(), 0);
        assert_eq!(type_str(&mut m, "g "), vec![]);
    }

    #[test]
    fn after_delimiter_every_default_delimiter_triggers() {
        for d in DEFAULT_DELIMITERS.chars() {
            let mut m = matcher(Keep, false, &["sig"]);
            assert_eq!(type_str(&mut m, "sig"), vec![]);
            assert_eq!(m.feed(Input::Char(d)), Some(exp("sig", 4, Some(Delimiter::Char(d)))), "{d:?}");
        }
    }

    #[test]
    fn after_delimiter_non_delimiter_continues_the_word() {
        let mut m = matcher(Keep, false, &[";sig"]);
        assert_eq!(type_str(&mut m, ";sigx "), vec![]);
        assert_eq!(type_str(&mut m, ";sig-"), vec![]);
        assert_eq!(type_str(&mut m, " "), vec![]);
    }

    #[test]
    fn after_delimiter_unmatched_delimiter_is_kept_as_boundary() {
        let mut m = matcher(Keep, false, &["sig"]);
        assert_eq!(type_str(&mut m, "a "), vec![]);
        assert_eq!(m.buffered_chars(), 2);
        assert_eq!(type_str(&mut m, "sig "), vec![exp("sig", 4, Some(Delimiter::Char(' ')))]);
    }

    #[test]
    fn after_delimiter_keyword_may_contain_delimiter_chars() {
        let mut m = matcher(Keep, false, &[";;addr"]);
        assert_eq!(type_str(&mut m, ";;addr;"), vec![exp(";;addr", 7, Some(Delimiter::Char(';')))]);
        let mut m = matcher(Discard, false, &["a.b"]);
        assert_eq!(type_str(&mut m, "a.b."), vec![exp("a.b", 4, None)]);
    }

    #[test]
    fn after_delimiter_longest_keyword_wins() {
        let mut m = matcher(Discard, true, &["sig", ";sig"]);
        assert_eq!(type_str(&mut m, ";sig "), vec![exp(";sig", 5, None)]);
        let mut m = matcher(Discard, true, &["ab", "abc"]);
        assert_eq!(type_str(&mut m, "abc "), vec![exp("abc", 4, None)]);
        assert_eq!(type_str(&mut m, "ab "), vec![exp("ab", 3, None)]);
    }

    #[test]
    fn custom_delimiters() {
        let mut m = Matcher::new(MatcherConfig { mode: Keep, expand_within_words: false, delimiters: vec!['/'] });
        m.set_keywords(["sig"]);
        assert_eq!(type_str(&mut m, "sig "), vec![]);
        assert_eq!(type_str(&mut m, "sig/"), vec![exp("sig", 4, Some(Delimiter::Char('/')))]);
        // Enter and Tab always count.
        type_str(&mut m, "sig");
        assert_eq!(m.feed(Input::Enter), Some(exp("sig", 4, Some(Delimiter::Enter))));
    }

    // ------------------------------------------------------------------- backspace and reset

    #[test]
    fn backspace_pops_one_char() {
        let mut m = matcher(Immediately, false, &["sig"]);
        assert_eq!(type_str(&mut m, "six"), vec![]);
        assert_eq!(m.feed(Input::Backspace), None);
        assert_eq!(m.buffered_chars(), 2);
        assert_eq!(type_str(&mut m, "g"), vec![exp("sig", 3, None)]);
        // Backspace on an empty buffer is harmless.
        assert_eq!(m.feed(Input::Backspace), None);
        assert_eq!(m.feed(Input::Backspace), None);
        assert_eq!(type_str(&mut m, "sig"), vec![exp("sig", 3, None)]);
    }

    #[test]
    fn backspace_then_delimiter() {
        let mut m = matcher(Keep, false, &[";sig"]);
        assert_eq!(type_str(&mut m, ";sigx"), vec![]);
        assert_eq!(m.feed(Input::Backspace), None);
        assert_eq!(m.feed(Input::Char(' ')), Some(exp(";sig", 5, Some(Delimiter::Char(' ')))));
    }

    #[test]
    fn reset_forgets_the_word() {
        let mut m = matcher(Immediately, false, &["sig"]);
        assert_eq!(type_str(&mut m, "si"), vec![]);
        assert_eq!(m.feed(Input::Reset), None);
        assert_eq!(m.buffered_chars(), 0);
        assert_eq!(type_str(&mut m, "g"), vec![]);
        m.reset();
        assert_eq!(type_str(&mut m, "sig"), vec![exp("sig", 3, None)]);
    }

    #[test]
    fn control_chars_reset() {
        let mut m = matcher(Immediately, false, &["sig"]);
        assert_eq!(type_str(&mut m, "si"), vec![]);
        assert_eq!(m.feed(Input::Char('\u{1}')), None);
        assert_eq!(type_str(&mut m, "g"), vec![]);
        assert_eq!(type_str(&mut m, "si\u{1b}g"), vec![]);
    }

    // ------------------------------------------------------------------------------ keywords

    #[test]
    fn no_keywords_never_match() {
        let mut m = Matcher::default();
        assert_eq!(m.keyword_count(), 0);
        assert_eq!(type_str(&mut m, "anything at all "), vec![]);
        assert_eq!(m.feed(Input::Enter), None);
    }

    #[test]
    fn set_keywords_drops_empty_and_duplicates() {
        let mut m = Matcher::default();
        m.set_keywords(["", "a", "a", "bb"]);
        assert_eq!(m.keyword_count(), 2);
    }

    #[test]
    fn keywords_can_change_mid_word() {
        let mut m = matcher(Immediately, false, &["other"]);
        assert_eq!(type_str(&mut m, ";si"), vec![]);
        m.set_keywords([";sig"]);
        assert_eq!(m.buffered_chars(), 3, "the word is kept");
        assert_eq!(type_str(&mut m, "g"), vec![exp(";sig", 4, None)]);
        m.set_keywords(Vec::<String>::new());
        assert_eq!(type_str(&mut m, ";sig"), vec![]);
    }

    #[test]
    fn set_config_forgets_the_word() {
        let mut m = matcher(Immediately, false, &["sig"]);
        type_str(&mut m, "si");
        m.set_config(MatcherConfig { mode: Keep, ..MatcherConfig::default() });
        assert_eq!(m.buffered_chars(), 0);
        assert_eq!(m.config().mode, Keep);
        assert_eq!(type_str(&mut m, "g "), vec![]);
        assert_eq!(type_str(&mut m, "sig "), vec![exp("sig", 4, Some(Delimiter::Char(' ')))]);
    }

    #[test]
    fn keywords_are_case_sensitive() {
        let mut m = matcher(Immediately, false, &["Sig"]);
        assert_eq!(type_str(&mut m, "sig"), vec![]);
        assert_eq!(type_str(&mut m, " Sig"), vec![exp("Sig", 3, None)]);
    }

    #[test]
    fn unicode_keywords_count_chars_not_bytes() {
        let mut m = matcher(Immediately, false, &["日本", "é;", "👋x"]);
        assert_eq!(type_str(&mut m, "日本"), vec![exp("日本", 2, None)]);
        assert_eq!(type_str(&mut m, "é;"), vec![exp("é;", 2, None)]);
        assert_eq!(type_str(&mut m, "👋x"), vec![exp("👋x", 2, None)]);
        let mut m = matcher(Discard, false, &["日本"]);
        assert_eq!(type_str(&mut m, "日本 "), vec![exp("日本", 3, None)]);
    }

    // --------------------------------------------------------------------------------- buffer

    #[test]
    fn buffer_is_bounded_but_keeps_enough_for_the_rule() {
        let mut m = matcher(Immediately, false, &["sig"]);
        let long = "x".repeat(500);
        assert_eq!(type_str(&mut m, &long), vec![]);
        assert_eq!(m.buffered_chars(), 4);
        // Glued to the preceding x: no expansion even though the buffer was trimmed.
        assert_eq!(type_str(&mut m, "sig"), vec![]);
        assert_eq!(type_str(&mut m, " sig"), vec![exp("sig", 3, None)]);
        let mut m = matcher(Immediately, true, &["sig"]);
        type_str(&mut m, &long);
        assert_eq!(type_str(&mut m, "sig"), vec![exp("sig", 3, None)]);
    }

    #[test]
    fn capacity_follows_the_longest_keyword() {
        let mut m = matcher(Immediately, false, &["a", "abcdefgh"]);
        type_str(&mut m, &"z".repeat(50));
        assert_eq!(m.buffered_chars(), 9);
        m.set_keywords(["ab"]);
        assert_eq!(m.buffered_chars(), 3);
    }

    // ------------------------------------------------------------------------------ hygiene

    #[test]
    fn debug_output_hides_typed_text() {
        let mut m = matcher(Immediately, false, &["zzz"]);
        type_str(&mut m, "secret");
        let dbg = format!("{m:?}");
        assert!(!dbg.contains("secret") && !dbg.contains("cret"), "{dbg}");
        assert!(dbg.contains("buffered_chars"));
    }

    #[test]
    fn mode_helpers_and_serde() {
        assert!(!Immediately.waits_for_delimiter());
        assert!(Keep.waits_for_delimiter());
        assert!(Discard.waits_for_delimiter());
        assert_eq!(serde_json::to_string(&Keep).unwrap(), "\"after_delimiter_keep\"");
        assert_eq!(serde_json::from_str::<ExpansionMode>("\"immediately\"").unwrap(), Immediately);
        assert_eq!(ExpansionMode::default(), Immediately);
        assert_eq!(MatcherConfig::default().delimiters, DEFAULT_DELIMITERS.chars().collect::<Vec<_>>());
    }
}
