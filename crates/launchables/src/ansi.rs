//! ANSI escape sequences in script output: SGR styling to [`Span`]s, and stripping.
//!
//! Supported SGR codes: `0` reset, `1` bold, `2` dim, `3` italic, `4` underline,
//! `22`/`23`/`24` to turn those off, `30–37`/`90–97` foreground, `40–47`/`100–107`
//! background, `39`/`49` default colours, and extended colours `38;5;n` / `48;5;n`
//! (xterm-256 palette) and `38;2;r;g;b` / `48;2;r;g;b` (also the `:`-separated forms).
//! Every other CSI sequence (cursor movement, erase, private modes), OSC sequences
//! (window titles, hyperlinks), DCS/APC/PM/SOS strings and two-byte escapes are removed.

/// A 24-bit colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    /// Red channel.
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
}

impl Rgb {
    /// Creates a colour from its channels.
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// A run of text sharing one style. `None` colours mean "the UI's default".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    /// The text, with all escape sequences removed.
    pub text: String,
    /// Foreground colour.
    pub fg: Option<Rgb>,
    /// Background colour.
    pub bg: Option<Rgb>,
    /// SGR 1.
    pub bold: bool,
    /// SGR 2 (faint).
    pub dim: bool,
    /// SGR 3.
    pub italic: bool,
    /// SGR 4.
    pub underline: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Style {
    fg: Option<Rgb>,
    bg: Option<Rgb>,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
}

impl Style {
    fn of(span: &Span) -> Self {
        Self { fg: span.fg, bg: span.bg, bold: span.bold, dim: span.dim, italic: span.italic, underline: span.underline }
    }
}

/// The 16 base colours as xterm draws them (indices 0–15 of the 256-colour palette).
const BASE16: [Rgb; 16] = [
    Rgb::new(0, 0, 0),
    Rgb::new(205, 0, 0),
    Rgb::new(0, 205, 0),
    Rgb::new(205, 205, 0),
    Rgb::new(0, 0, 238),
    Rgb::new(205, 0, 205),
    Rgb::new(0, 205, 205),
    Rgb::new(229, 229, 229),
    Rgb::new(127, 127, 127),
    Rgb::new(255, 0, 0),
    Rgb::new(0, 255, 0),
    Rgb::new(255, 255, 0),
    Rgb::new(92, 92, 255),
    Rgb::new(255, 0, 255),
    Rgb::new(0, 255, 255),
    Rgb::new(255, 255, 255),
];

/// Colour `n` of the xterm 256-colour palette: 16 base colours, a 6×6×6 cube, 24 greys.
pub fn xterm_256(n: u8) -> Rgb {
    match n {
        0..=15 => BASE16[n as usize],
        16..=231 => {
            let i = n - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Rgb::new(level(i / 36), level((i / 6) % 6), level(i % 6))
        }
        232..=255 => {
            let v = 8 + (n - 232) * 10;
            Rgb::new(v, v, v)
        }
    }
}

/// Parses `input` into styled spans. Adjacent text with the same style is merged and
/// empty spans are dropped, so plain text yields exactly one span.
pub fn parse(input: &str) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    let style = std::cell::Cell::new(Style::default());
    scan(
        input,
        &mut |text| {
            let current = style.get();
            match spans.last_mut() {
                Some(last) if Style::of(last) == current => last.text.push_str(text),
                _ => spans.push(Span {
                    text: text.to_owned(),
                    fg: current.fg,
                    bg: current.bg,
                    bold: current.bold,
                    dim: current.dim,
                    italic: current.italic,
                    underline: current.underline,
                }),
            }
        },
        &mut |params| {
            let mut current = style.get();
            apply_sgr(&mut current, params);
            style.set(current);
        },
    );
    spans
}

/// Removes every escape sequence, keeping only the text.
pub fn strip(input: &str) -> String {
    if !input.contains('\x1b') && !input.contains('\u{9b}') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    scan(input, &mut |text| out.push_str(text), &mut |_| {});
    out
}

/// Walks `input`, calling `on_text` for text runs and `on_sgr` with the parameter
/// string of every SGR (`CSI … m`) sequence. Other sequences are skipped.
fn scan(input: &str, on_text: &mut dyn FnMut(&str), on_sgr: &mut dyn FnMut(&str)) {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut text_start = 0;
    while i < bytes.len() {
        // Where the sequence's body starts, if `i` begins one: ESC, or the C1 CSI
        // (U+009B, encoded as C2 9B).
        let body = match bytes[i] {
            0x1b => Some((i + 1, false)),
            0xc2 if bytes.get(i + 1) == Some(&0x9b) => Some((i + 2, true)),
            _ => None,
        };
        let Some((body, is_csi)) = body else {
            i += 1;
            continue;
        };
        // Flush the text before the sequence with the style in force *before* it.
        if text_start < i {
            on_text(&input[text_start..i]);
        }
        let end = if is_csi { skip_csi(input, body, on_sgr) } else { skip_escape(input, body, on_sgr) };
        i = end;
        text_start = end;
    }
    if text_start < bytes.len() {
        on_text(&input[text_start..]);
    }
}

/// `i` points just past ESC. Returns the index after the sequence.
fn skip_escape(input: &str, i: usize, on_sgr: &mut dyn FnMut(&str)) -> usize {
    let bytes = input.as_bytes();
    match bytes.get(i) {
        None => i,
        Some(b'[') => skip_csi(input, i + 1, on_sgr),
        // OSC, DCS, SOS, PM, APC: strings terminated by BEL or ST.
        Some(b']' | b'P' | b'X' | b'^' | b'_') => skip_string(bytes, i + 1),
        // nF escapes: intermediates then one final byte (e.g. `ESC ( B`).
        Some(0x20..=0x2f) => {
            let mut j = i;
            while matches!(bytes.get(j), Some(0x20..=0x2f)) {
                j += 1;
            }
            match bytes.get(j) {
                Some(0x30..=0x7e) => j + 1,
                _ => j,
            }
        }
        // Two-byte escapes (`ESC 7`, `ESC c`, `ESC =`, …).
        Some(0x30..=0x7e) => i + 1,
        // Malformed: drop the lone ESC.
        Some(_) => i,
    }
}

/// `i` points at the first parameter byte of a CSI sequence.
fn skip_csi(input: &str, i: usize, on_sgr: &mut dyn FnMut(&str)) -> usize {
    let bytes = input.as_bytes();
    let mut j = i;
    while matches!(bytes.get(j), Some(0x30..=0x3f)) {
        j += 1;
    }
    let params_end = j;
    while matches!(bytes.get(j), Some(0x20..=0x2f)) {
        j += 1;
    }
    match bytes.get(j) {
        Some(0x40..=0x7e) => {
            let params = &input[i..params_end];
            let private = params.starts_with(['<', '=', '>', '?']);
            if bytes[j] == b'm' && j == params_end && !private {
                on_sgr(params);
            }
            j + 1
        }
        // Unterminated or malformed: drop what we consumed so far.
        _ => j,
    }
}

/// Skips a control string up to and including BEL, `ESC \` or C1 ST (U+009C).
fn skip_string(bytes: &[u8], mut j: usize) -> usize {
    while j < bytes.len() {
        match bytes[j] {
            0x07 => return j + 1,
            0x1b if bytes.get(j + 1) == Some(&b'\\') => return j + 2,
            0x1b => return j, // a new escape starts; treat the string as ended
            0xc2 if bytes.get(j + 1) == Some(&0x9c) => return j + 2,
            _ => j += 1,
        }
    }
    j
}

fn apply_sgr(style: &mut Style, params: &str) {
    let parts: Vec<&str> = params.split(';').collect();
    let mut k = 0;
    while k < parts.len() {
        let part = parts[k];
        k += 1;
        let mut sub = part.split(':');
        let code: u16 = match sub.next().unwrap_or("") {
            "" => 0,
            s => match s.parse() {
                Ok(c) => c,
                Err(_) => continue,
            },
        };
        match code {
            0 => *style = Style::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            // `4:0` means "no underline"; other sub-params are underline styles.
            4 => style.underline = sub.next() != Some("0"),
            21 => style.underline = true, // ECMA-48 doubly underlined
            22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            24 => style.underline = false,
            30..=37 => style.fg = Some(BASE16[(code - 30) as usize]),
            39 => style.fg = None,
            40..=47 => style.bg = Some(BASE16[(code - 40) as usize]),
            49 => style.bg = None,
            90..=97 => style.fg = Some(BASE16[(code - 90 + 8) as usize]),
            100..=107 => style.bg = Some(BASE16[(code - 100 + 8) as usize]),
            38 | 48 => {
                let colour = if part.contains(':') {
                    extended_colour_colon(&part.split(':').skip(1).collect::<Vec<_>>())
                } else {
                    let (colour, used) = extended_colour(&parts[k..]);
                    k += used;
                    colour
                };
                if let Some(c) = colour {
                    if code == 38 {
                        style.fg = Some(c);
                    } else {
                        style.bg = Some(c);
                    }
                }
            }
            _ => {}
        }
    }
}

/// `38;5;n` / `38;2;r;g;b` with `rest` starting after the 38/48. Returns the colour
/// and how many parameters were consumed.
fn extended_colour(rest: &[&str]) -> (Option<Rgb>, usize) {
    let num = |i: usize| rest.get(i).and_then(|s| s.parse::<u8>().ok());
    match rest.first().copied() {
        Some("5") => (num(1).map(xterm_256), 2.min(rest.len())),
        Some("2") => {
            let colour = match (num(1), num(2), num(3)) {
                (Some(r), Some(g), Some(b)) => Some(Rgb::new(r, g, b)),
                _ => None,
            };
            (colour, 4.min(rest.len()))
        }
        _ => (None, 0),
    }
}

/// `38:5:n`, `38:2:r:g:b` or `38:2:<colourspace>:r:g:b` with `sub` starting after 38/48.
fn extended_colour_colon(sub: &[&str]) -> Option<Rgb> {
    let num = |s: &str| s.parse::<u8>().ok();
    match sub.first().copied() {
        Some("5") => sub.get(1).and_then(|s| num(s)).map(xterm_256),
        Some("2") => {
            let channels = &sub[1..];
            let rgb = if channels.len() >= 4 { &channels[channels.len() - 3..] } else { channels };
            match rgb {
                [r, g, b] => Some(Rgb::new(num(r)?, num(g)?, num(b)?)),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str) -> Span {
        Span { text: text.into(), ..Default::default() }
    }

    #[test]
    fn plain_text_is_one_span() {
        assert_eq!(parse("hello world"), vec![span("hello world")]);
        assert_eq!(parse(""), vec![]);
        assert_eq!(strip("hello"), "hello");
    }

    #[test]
    fn basic_colours_and_reset() {
        let spans = parse("\x1b[31mred\x1b[0m plain \x1b[1;94mbold-bright\x1b[m");
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0], Span { fg: Some(Rgb::new(205, 0, 0)), ..span("red") });
        assert_eq!(spans[1], span(" plain "));
        assert_eq!(spans[2], Span { fg: Some(Rgb::new(92, 92, 255)), bold: true, ..span("bold-bright") });
    }

    #[test]
    fn backgrounds_and_defaults() {
        let spans = parse("\x1b[42;30mA\x1b[39mB\x1b[49mC\x1b[103mD");
        assert_eq!(spans[0].bg, Some(Rgb::new(0, 205, 0)));
        assert_eq!(spans[0].fg, Some(Rgb::new(0, 0, 0)));
        assert_eq!((spans[1].fg, spans[1].bg), (None, Some(Rgb::new(0, 205, 0))));
        assert_eq!((spans[2].fg, spans[2].bg), (None, None));
        assert_eq!(spans[3].bg, Some(Rgb::new(255, 255, 0)));
    }

    #[test]
    fn attributes_toggle() {
        let spans = parse("\x1b[1;2;3;4mall\x1b[22mx\x1b[23my\x1b[24mz");
        assert!(spans[0].bold && spans[0].dim && spans[0].italic && spans[0].underline);
        assert!(!spans[1].bold && !spans[1].dim && spans[1].italic && spans[1].underline);
        assert!(!spans[2].italic && spans[2].underline);
        assert!(!spans[3].underline);
        assert_eq!(spans.iter().map(|s| s.text.as_str()).collect::<String>(), "allxyz");
    }

    #[test]
    fn extended_colours() {
        let spans = parse("\x1b[38;5;196ma\x1b[48;5;21mb\x1b[38;2;10;20;30mc\x1b[48;2;1;2;3md\x1b[38;5;244me\x1b[38;5;9mf");
        assert_eq!(spans[0].fg, Some(Rgb::new(255, 0, 0)));
        assert_eq!(spans[1].bg, Some(Rgb::new(0, 0, 255)));
        assert_eq!(spans[2].fg, Some(Rgb::new(10, 20, 30)));
        assert_eq!(spans[3].bg, Some(Rgb::new(1, 2, 3)));
        assert_eq!(spans[4].fg, Some(Rgb::new(128, 128, 128)));
        assert_eq!(spans[5].fg, Some(Rgb::new(255, 0, 0)));
    }

    #[test]
    fn colon_forms_and_params_after_extended_colour() {
        let spans = parse("\x1b[38:2:1:2:3ma\x1b[38:2::4:5:6mb\x1b[38:5:16mc\x1b[38;2;7;8;9;1md\x1b[4me\x1b[4:0;22mf");
        assert_eq!(spans.len(), 6, "{spans:?}");
        assert_eq!(spans[0].fg, Some(Rgb::new(1, 2, 3)));
        assert_eq!(spans[1].fg, Some(Rgb::new(4, 5, 6)));
        assert_eq!(spans[2].fg, Some(Rgb::new(0, 0, 0)));
        assert_eq!(spans[3].fg, Some(Rgb::new(7, 8, 9)));
        assert!(spans[3].bold, "params after an extended colour still apply");
        assert!(spans[4].underline && spans[4].bold);
        assert!(!spans[5].underline && !spans[5].bold, "`4:0` turns underline off");
        assert_eq!(spans[5].fg, Some(Rgb::new(7, 8, 9)));
    }

    #[test]
    fn invalid_sgr_values_are_ignored() {
        let spans = parse("\x1b[38;5;300mx\x1b[38;2;1mY\x1b[999mz\x1b[38mw");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0], span("xYzw"));
    }

    #[test]
    fn xterm_palette() {
        assert_eq!(xterm_256(16), Rgb::new(0, 0, 0));
        assert_eq!(xterm_256(21), Rgb::new(0, 0, 255));
        assert_eq!(xterm_256(196), Rgb::new(255, 0, 0));
        assert_eq!(xterm_256(231), Rgb::new(255, 255, 255));
        assert_eq!(xterm_256(232), Rgb::new(8, 8, 8));
        assert_eq!(xterm_256(255), Rgb::new(238, 238, 238));
        assert_eq!(xterm_256(67), Rgb::new(95, 135, 175));
    }

    #[test]
    fn other_sequences_are_removed() {
        let input = "a\x1b[2Kb\x1b[?25lc\x1b]0;title\x07d\x1b]8;;https://x.y\x1b\\link\x1b]8;;\x1b\\e\x1b(Bf\x1b7g\x1b[1;1Hh";
        assert_eq!(strip(input), "abcdlinkefgh");
        assert_eq!(parse(input), vec![span("abcdlinkefgh")]);
    }

    #[test]
    fn c1_csi_and_unicode() {
        assert_eq!(strip("é\u{9b}31mrouge\u{9b}0m✓"), "érouge✓");
        let spans = parse("\u{9b}32mvert");
        assert_eq!(spans[0].fg, Some(Rgb::new(0, 205, 0)));
    }

    #[test]
    fn truncated_sequences_do_not_panic() {
        for input in ["\x1b", "abc\x1b[", "abc\x1b[31", "x\x1b]title", "\x1b[3é1m", "\x1b(", "\u{9b}"] {
            let _ = parse(input);
            let s = strip(input);
            assert!(!s.contains('\x1b'), "{input:?} -> {s:?}");
        }
        assert_eq!(strip("abc\x1b[31"), "abc");
        assert_eq!(strip("\x1b[3é1m"), "é1m");
    }

    #[test]
    fn style_persists_across_text_and_merges() {
        let spans = parse("\x1b[31ma\x1b[31mb\x1b[1mc");
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].text, "ab");
        assert_eq!(spans[1].text, "c");
        assert!(spans[1].bold && spans[1].fg.is_some());
    }
}
