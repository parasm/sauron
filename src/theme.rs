//! Colour tokens (see docs/DESIGN.md), presets, and egui styling.

use std::sync::Arc;

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke};
use serde::{Deserialize, Serialize};

use crate::platform::wording::per_os;

/// Declares every theme token once and generates:
/// - `ThemeConfig` (hex strings, deserialised from `config.toml`)
/// - `Palette` (parsed `Color32`s used for drawing)
macro_rules! theme_tokens {
    ($($name:ident = $hex:literal),* $(,)?) => {
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct ThemeConfig { $(pub $name: String,)* }

        impl Default for ThemeConfig {
            fn default() -> Self { Self { $($name: $hex.to_string(),)* } }
        }

        impl ThemeConfig {
            /// (token name, value) pairs, for the settings colour editor.
            pub fn entries_mut(&mut self) -> Vec<(&'static str, &mut String)> {
                vec![$((stringify!($name), &mut self.$name),)*]
            }
        }

        #[derive(Clone, Copy, Debug)]
        pub struct Palette { $(pub $name: Color32,)* }

        impl Palette {
            pub fn from_config(t: &ThemeConfig) -> Self {
                Self { $($name: parse_hex(&t.$name).unwrap_or_else(|| {
                    log::warn!("theme.{} = {:?} is not a valid colour; using {}", stringify!($name), t.$name, $hex);
                    parse_hex($hex).expect("built-in colour")
                }),)* }
            }
        }
    };
}

theme_tokens! {
    // The Eye
    eye_core_hot = "#d6e4f0",
    eye_iris_bright = "#8fb1cf",
    eye_iris_mid = "#4f7594",
    eye_base = "#2c3e50",
    eye_deep = "#1b2733",
    eye_rim = "#101820",
    eye_pupil = "#05080b",
    eye_flame = "#3e5a74",
    eye_flame_tip = "#6f93b3",
    // Surfaces
    bg_void = "#0a0f14",
    surface_bar = "#121b24eb",
    surface_panel = "#0f171ff0",
    surface_selected = "#2c3e50",
    surface_hover = "#18232e",
    border_subtle = "#23313f",
    border_glow = "#4f7594",
    // Text
    text_primary = "#e6edf3",
    text_secondary = "#93a4b5",
    text_muted = "#5e7183",
    // Accents
    accent = "#e3924b",
    accent_soft = "#f3c08f",
    ok = "#5fb88f",
    warn = "#e3c14b",
    danger = "#d9625b",
}

/// Token groups shown in the settings colour editor.
pub const GROUPS: &[(&str, &[&str])] = &[
    ("The Eye", &["eye_core_hot", "eye_iris_bright", "eye_iris_mid", "eye_base", "eye_deep", "eye_rim", "eye_pupil", "eye_flame", "eye_flame_tip"]),
    ("Surfaces", &["bg_void", "surface_bar", "surface_panel", "surface_selected", "surface_hover", "border_subtle", "border_glow"]),
    ("Text", &["text_primary", "text_secondary", "text_muted"]),
    ("Accents", &["accent", "accent_soft", "ok", "warn", "danger"]),
];

pub struct Preset {
    pub name: &'static str,
    pub blurb: &'static str,
    pub theme: ThemeConfig,
}

/// Built-in colour schemes. Midnight Steel is hand-tuned; the rest are derived
/// from three seeds (eye body, hottest glow, accent).
pub fn presets() -> Vec<Preset> {
    let p = |name, blurb, theme| Preset { name, blurb, theme };
    vec![
        p("Midnight Steel", "The Eye in #2c3e50, ember accents", ThemeConfig::default()),
        p("Barad-dûr Ember", "The classic burning Eye", derive("#7a2a0c", "#ffd27a", "#4f9dd9")),
        p("Lórien Silver", "Moonlit silver, elven gold", derive("#36505a", "#eef6f7", "#d4af37")),
        p("Shire Meadow", "Green hills, warm lamplight", derive("#2f5236", "#e6f2c9", "#e8a849")),
        p("Nazgûl Night", "Wraith violet, venom green", derive("#3b2c55", "#e2d4ff", "#b6e34b")),
        p("Palantír Abyss", "Deep sea glass, coral fire", derive("#14405a", "#c8f4ff", "#ff7a59")),
    ]
}

fn derive(base: &str, hot: &str, accent: &str) -> ThemeConfig {
    let base = parse_hex(base).expect("preset colour");
    let hot = parse_hex(hot).expect("preset colour");
    let accent = parse_hex(accent).expect("preset colour");
    let (black, white) = (Color32::BLACK, Color32::WHITE);
    ThemeConfig {
        eye_core_hot: to_hex(hot),
        eye_iris_bright: to_hex(lerp(base, hot, 0.62)),
        eye_iris_mid: to_hex(lerp(base, hot, 0.30)),
        eye_base: to_hex(base),
        eye_deep: to_hex(lerp(base, black, 0.40)),
        eye_rim: to_hex(lerp(base, black, 0.68)),
        eye_pupil: to_hex(lerp(base, black, 0.94)),
        eye_flame: to_hex(lerp(base, hot, 0.12)),
        eye_flame_tip: to_hex(lerp(base, hot, 0.42)),
        bg_void: to_hex(lerp(base, black, 0.84)),
        surface_bar: to_hex(alpha(lerp(base, black, 0.70), 0.92)),
        surface_panel: to_hex(alpha(lerp(base, black, 0.75), 0.94)),
        surface_selected: to_hex(lerp(base, hot, 0.06)),
        surface_hover: to_hex(lerp(base, black, 0.55)),
        border_subtle: to_hex(lerp(base, black, 0.30)),
        border_glow: to_hex(lerp(base, hot, 0.30)),
        text_primary: to_hex(lerp(white, hot, 0.25)),
        text_secondary: to_hex(lerp(lerp(white, base, 0.45), hot, 0.10)),
        text_muted: to_hex(lerp(white, base, 0.70)),
        accent: to_hex(accent),
        accent_soft: to_hex(lerp(accent, white, 0.45)),
        ..ThemeConfig::default()
    }
}

#[derive(Serialize, Deserialize)]
struct ThemeFile {
    theme: ThemeConfig,
}

/// A shareable `[theme]` TOML block.
pub fn export_theme(t: &ThemeConfig) -> Result<String, String> {
    toml::to_string(&ThemeFile { theme: t.clone() }).map_err(|e| e.to_string())
}

/// Accepts a `[theme]` block or bare `token = "#hex"` lines; every colour must parse.
pub fn import_theme(text: &str) -> Result<ThemeConfig, String> {
    let theme = toml::from_str::<ThemeFile>(text)
        .map(|f| f.theme)
        .or_else(|_| toml::from_str::<ThemeConfig>(text))
        .map_err(|_| "The clipboard doesn't contain a Sauron theme".to_owned())?;
    let mut check = theme.clone();
    if let Some((name, value)) = check.entries_mut().into_iter().find(|(_, v)| parse_hex(v).is_none()) {
        return Err(format!("“{value}” isn't a colour (theme.{name})"));
    }
    if theme == ThemeConfig::default() && !text.contains('#') {
        return Err("The clipboard doesn't contain a Sauron theme".to_owned());
    }
    Ok(theme)
}

/// Parses `#rgb`, `#rrggbb` or `#rrggbbaa`.
pub fn parse_hex(s: &str) -> Option<Color32> {
    let h = s.trim().trim_start_matches('#');
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        3 => {
            let n = |i: usize| u8::from_str_radix(h.get(i..i + 1)?, 16).ok().map(|v| v * 17);
            Some(Color32::from_rgb(n(0)?, n(1)?, n(2)?))
        }
        6 => Some(Color32::from_rgb(byte(0)?, byte(2)?, byte(4)?)),
        8 => Some(Color32::from_rgba_unmultiplied(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
        _ => None,
    }
}

/// `#rrggbb`, or `#rrggbbaa` when translucent.
pub fn to_hex(c: Color32) -> String {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    if a == 255 { format!("#{r:02x}{g:02x}{b:02x}") } else { format!("#{r:02x}{g:02x}{b:02x}{a:02x}") }
}

/// Opaque colour with a new alpha (0..=1), returned premultiplied.
pub fn alpha(c: Color32, a: f32) -> Color32 {
    let [r, g, b, _] = c.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied(r, g, b, (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// Linear interpolation of premultiplied colours.
pub fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

pub const SEMIBOLD: &str = "semibold";

/// A system font to load: (key, file, `wght` for variable fonts).
type SystemFont = (&'static str, &'static str, Option<f32>);

/// The platform's UI font, its semibold cut, and symbol fonts to fall back on.
#[cfg(windows)]
const SYSTEM_FONTS: (SystemFont, SystemFont, &[SystemFont]) =
    (("ui", "segoeui.ttf", None), ("ui_semibold", "seguisb.ttf", None), &[("symbols", "seguisym.ttf", None)]);
#[cfg(target_os = "macos")]
const SYSTEM_FONTS: (SystemFont, SystemFont, &[SystemFont]) = (
    ("ui", "SFNS.ttf", Some(400.0)),
    ("ui_semibold", "SFNS.ttf", Some(590.0)),
    &[("symbols", "Apple Symbols.ttf", None), ("dingbats", "ZapfDingbats.ttf", None)],
);

fn system_font_dir() -> std::path::PathBuf {
    per_os!(
        win: std::path::PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())).join("Fonts"),
        mac: std::path::PathBuf::from("/System/Library/Fonts"),
    )
}

/// Uses the system UI font (Segoe UI, or San Francisco on macOS) when available, keeping
/// egui's bundled fonts as fallbacks (on macOS they carry the emoji glyphs).
pub fn install_fonts(ctx: &egui::Context) {
    ctx.set_fonts(font_definitions());
}

fn font_definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let dir = system_font_dir();
    let mut load = |(key, file, weight): SystemFont| -> bool {
        match std::fs::read(dir.join(file)) {
            Ok(bytes) => {
                let mut data = FontData::from_owned(bytes);
                if let Some(w) = weight {
                    data.tweak.coords.push(b"wght", w);
                }
                fonts.font_data.insert(key.to_owned(), Arc::new(data));
                true
            }
            Err(_) => false,
        }
    };
    let (regular, bold, symbols) = SYSTEM_FONTS;
    let has_regular = load(regular);
    let has_semibold = load(bold);
    let symbols: Vec<String> = symbols.iter().filter(|f| load(**f)).map(|f| f.0.to_owned()).collect();

    let mut proportional = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if has_regular {
        proportional.insert(0, regular.0.into());
    }
    proportional.extend(symbols);
    let mut semibold = proportional.clone();
    if has_semibold {
        semibold.insert(0, bold.0.into());
    }
    fonts.families.insert(FontFamily::Proportional, proportional);
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), semibold);
    fonts
}

pub fn apply_visuals(ctx: &egui::Context, p: &Palette) {
    ctx.set_theme(egui::Theme::Dark);
    let mut v = egui::Visuals::dark();
    v.override_text_color = Some(p.text_primary);
    v.weak_text_color = Some(p.text_muted);
    v.selection.bg_fill = alpha(p.accent, 0.35);
    v.selection.stroke = Stroke::new(1.0, p.accent_soft);
    v.text_cursor.stroke = Stroke::new(2.0, p.accent);
    v.extreme_bg_color = lerp(p.surface_hover, Color32::BLACK, 0.35);
    v.faint_bg_color = p.surface_hover;
    v.panel_fill = Color32::TRANSPARENT;
    v.window_fill = p.surface_bar;
    v.window_stroke = Stroke::new(1.0, p.border_glow);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(10);
    v.hyperlink_color = p.accent_soft;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.danger;
    v.slider_trailing_fill = true;

    let radius = CornerRadius::same(7);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surface_panel;
    w.noninteractive.weak_bg_fill = p.surface_panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border_subtle);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text_secondary);
    w.noninteractive.corner_radius = radius;
    w.inactive.bg_fill = p.surface_hover;
    w.inactive.weak_bg_fill = p.surface_hover;
    w.inactive.bg_stroke = Stroke::new(1.0, p.border_subtle);
    w.inactive.fg_stroke = Stroke::new(1.0, p.text_primary);
    w.inactive.corner_radius = radius;
    let hover_fill = lerp(p.surface_hover, p.surface_selected, 0.6);
    w.hovered.bg_fill = hover_fill;
    w.hovered.weak_bg_fill = hover_fill;
    w.hovered.bg_stroke = Stroke::new(1.0, p.border_glow);
    w.hovered.fg_stroke = Stroke::new(1.5, p.text_primary);
    w.hovered.corner_radius = radius;
    w.active.bg_fill = p.surface_selected;
    w.active.weak_bg_fill = p.surface_selected;
    w.active.bg_stroke = Stroke::new(1.0, p.accent);
    w.active.fg_stroke = Stroke::new(2.0, p.accent_soft);
    w.active.corner_radius = radius;
    w.open = w.active;
    ctx.set_visuals_of(egui::Theme::Dark, v);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        for s in ["#2c3e50", "#121b24eb", "#ffffff"] {
            assert_eq!(to_hex(parse_hex(s).unwrap()), s);
        }
    }

    #[test]
    fn theme_export_import_round_trip() {
        let ember = presets().into_iter().find(|p| p.name.starts_with("Barad")).unwrap().theme;
        let text = export_theme(&ember).unwrap();
        assert!(text.starts_with("[theme]"));
        assert_eq!(import_theme(&text).unwrap(), ember);
        assert!(import_theme("hello world").is_err());
        assert!(import_theme("[theme]\naccent = \"not a colour\"\n").is_err());
        // Partial themes fill the rest from the default.
        assert_eq!(import_theme("[theme]\naccent = \"#ff0000\"\n").unwrap().accent, "#ff0000");
    }

    /// A symbol no font has would show as a striped box.
    #[cfg(target_os = "macos")]
    #[test]
    fn every_symbol_has_a_glyph() {
        let symbols = "›⅓⅔←↑→↓⇧⋮⌃⌘⌥⌨⏎⏳█▍░▣▪▲▶▼★♪⚙⚠⚡✂✉✓✕✨❄⧉🌐🌓🌙🎨🎮🐛👁💡💬💼📁📄📈📊📋📌📝🔄🔅🔆🔌🔎🔒🔗🔥🖱🖼🗑😊🚪🔧💨“”‘’…–—•·×½°";
        let mut fonts = egui::epaint::text::Fonts::new(Default::default(), font_definitions());
        for family in [FontFamily::Proportional, FontFamily::Name(SEMIBOLD.into())] {
            let id = egui::FontId::new(14.0, family);
            let missing: String = symbols.chars().filter(|&c| !fonts.has_glyph(&id, c)).collect();
            assert_eq!(missing, "", "in {:?}", id.family);
        }
    }

    #[test]
    fn presets_are_complete_and_valid() {
        for preset in presets() {
            let mut t = preset.theme.clone();
            for (name, value) in t.entries_mut() {
                assert!(parse_hex(value).is_some(), "{} / {name} = {value}", preset.name);
            }
        }
    }
}
