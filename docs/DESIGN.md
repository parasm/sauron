# Sauron — Visual & Interaction Design

> "The Eye sees all your apps."
> Sauron is a keyboard-first launcher for Windows. Summoning it opens a great Eye in the centre of the
> screen; the search bar sits across the Eye's gaze line, and results unfurl beneath it.

## 1. Brand palette

The Eye is rendered in **#2c3e50** ("midnight steel") instead of the classic fire-orange. Everything
else is derived from that hue (≈210°). The **complement** of #2c3e50 is a warm ember orange (≈30°);
we use it sparingly as the accent: a nod to the original Eye, and the only warm colour in the UI.

### 1.1 Eye ramp (hot core → cold edge)
| Token | Hex | Use |
|---|---|---|
| `eye.core_hot` | `#d6e4f0` | White-hot ring right around the pupil |
| `eye.iris_bright` | `#8fb1cf` | Inner iris |
| `eye.iris_mid` | `#4f7594` | Mid iris |
| `eye.base` | **`#2c3e50`** | Brand colour: outer iris / body of the eye |
| `eye.deep` | `#1b2733` | Outer edge of the eye |
| `eye.rim` | `#101820` | Lid edge |
| `eye.pupil` | `#05080b` | Slit pupil |
| `eye.flame` | `#3e5a74` | Aura / flame tendrils |
| `eye.flame_tip` | `#6f93b3` | Flame tips (low alpha) |

### 1.2 UI tokens
| Token | Hex | Use |
|---|---|---|
| `bg.void` | `#0a0f14` | Vignette behind the Eye |
| `surface.bar` | `#121b24` (≈92% alpha) | Search bar |
| `surface.panel` | `#0f171f` (≈94% alpha) | Results panel, action panel |
| `surface.selected` | `#2c3e50` | Selected row |
| `surface.hover` | `#18232e` | Hovered row |
| `border.subtle` | `#23313f` | Panel borders, dividers |
| `border.glow` | `#4f7594` | Focused bar outline |
| `text.primary` | `#e6edf3` | Titles, input text |
| `text.secondary` | `#93a4b5` | Subtitles |
| `text.muted` | `#5e7183` | Placeholders, hints, section headers |
| `accent.ember` | `#e3924b` | Caret, fuzzy-match highlights, selection marker, key hints |
| `accent.ember_soft` | `#f3c08f` | Calculator answer, hover on accent elements |
| `status.ok` | `#5fb88f` | Success toasts |
| `status.warn` | `#e3c14b` | Confirmation prompts |
| `status.danger` | `#d9625b` | Destructive actions |

Contrast: `text.primary` on `surface.bar` ≈ 15:1; `text.secondary` ≈ 7:1; `accent.ember` on
`surface.selected` ≈ 4.6:1 (AA).

All tokens live in `config.toml` under `[theme]` so users can re-skin Sauron (themes are free, unlike Raycast's).

## 2. Layout (logical pixels; scaled by monitor DPI)

```
┌──────────────────────────── window 920 × 660, fully transparent ───────────────────────────┐
│                                   ░░  aura / flames  ░░                                     │
│                         ░░░  ╭───────────────────────────────╮  ░░░                         │
│                        ░░  ╱      upper half of the Eye        ╲  ░░                        │
│      y≈250 ───────────────[ 🔍  Search for apps and commands…   ⌃K ]────────── gaze line    │
│                        ░░  ╲      lower half of the Eye        ╱  ░░                        │
│                         ░░░  ╰─┌───────────────────────────────┐╯ ░░░                       │
│                                │  ▌ App   Visual Studio Code    │  ← results panel          │
│                                │    App   Vivaldi               │    (only when typing)     │
│                                │    Calc  12 ft → 3.6576 m      │                           │
│                                │  ↵ Open   ⌃↵ Run as admin  ⌃K  │  ← footer key hints       │
│                                └────────────────────────────────┘                           │
└─────────────────────────────────────────────────────────────────────────────────────────────┘
```

- Window: borderless, transparent, always-on-top, no taskbar button; centred on the monitor under the mouse cursor.
- Eye: centred horizontally; its horizontal axis is the **gaze line** at y≈250. Almond ≈ 700×300, aura ≈ 880×560.
- Search bar: 640×56, rounded 14, centred on the gaze line. The vertical slit pupil peeks out above and below it.
- Results: 640 wide, starting 12 px under the bar, rows 44 px, max 7 visible, footer 30 px with key hints.
- Empty query: no results panel, so the whole Eye is visible, with the **widget row** under its lower lid
  (y≈422, 96 px tall, 640 wide): **Now Playing** (album art, title · artist · app, ⏮ ⏯ ⏭, speaker/mute, volume
  slider, %) and, optionally, **System** (CPU / RAM / GPU rows with 60 s sparklines in accent / iris-bright / ok).
  Widgets fade in with the lids and give way to the results panel as soon as you type.
- Typing: the panel unfurls and the Eye dims to ~60%.
- Clicking anywhere outside the bar/panel/widgets dismisses (as does losing focus or Esc).

### 2.1 Settings panel (`Ctrl+,`)
- An opaque card (840×592) over the fully dimmed Eye, with a soft three-step shadow. Header: Eye tile + "Settings",
  `Esc Close` on the right. Left rail tabs (Appearance, Shortcuts, Widgets, General) with the same selected-row
  treatment as results (steel fill + ember bar). Content scrolls on the right; uppercase section headings in `accent_soft`.
- **Appearance** shows each preset as a card with a mini almond eye in that preset's colours plus its accent dot.
  Colour pickers preview live: the Eye behind the card recolours as you drag.
- **Shortcuts** shows each binding as keycaps inside a field. Clicking arms the recorder (ember outline, "Press keys…").
  All global hotkeys are suspended while recording.

### 2.2 Colour presets
| Preset | Eye body | Hottest glow | Accent |
|---|---|---|---|
| Midnight Steel (default, hand-tuned) | `#2c3e50` | `#d6e4f0` | `#e3924b` |
| Barad-dûr Ember | `#7a2a0c` | `#ffd27a` | `#4f9dd9` |
| Lórien Silver | `#36505a` | `#eef6f7` | `#d4af37` |
| Shire Meadow | `#2f5236` | `#e6f2c9` | `#e8a849` |
| Nazgûl Night | `#3b2c55` | `#e2d4ff` | `#b6e34b` |
| Palantír Abyss | `#14405a` | `#c8f4ff` | `#ff7a59` |

Non-default presets derive all 24 tokens from those three seeds (`theme::derive`), so new presets are one line each.

## 3. Motion

| Moment | Animation | Duration |
|---|---|---|
| Summon | Lids open (eye height 0→1, ease-out-back), aura fades in, bar scales 0.96→1 | 260 ms |
| Idle | Flames flicker (layered sine noise), iris breathes (2.6 s period), sparks drift up | continuous |
| Gaze | Pupil drifts toward the mouse cursor (clamped inside the iris, eased) | continuous |
| Typing | Pupil dilates briefly on each keystroke, decays over 300 ms | per key |
| Results open | Eye dims to 60%, panel height eases open | 160 ms |
| Launch | Eye **blinks** (lids close) and the window hides | 140 ms |
| Dismiss | Lids close quickly, then hide | 110 ms |

Rule: animations never block input. A launch hides the window after the blink but the target app starts immediately.

## 4. Eye rendering

The MVP renders the Eye **procedurally** (meshes with per-vertex colour), so no assets are required.
Any layer can be replaced by artwork placed in `%APPDATA%\Sauron\assets\eye\` (or `assets\eye\` next to `sauron.exe`):

| File | Suggested size | Content | Notes |
|---|---|---|---|
| `aura.png` | 1760×1120 | Flames / glow around the eye | Transparent background; centred on the eye centre; drawn first |
| `iris.png` | 1400×600 | Almond eye body + iris, **no pupil** | Transparent outside the almond; squashed vertically for lid animation |
| `pupil.png` | 96×560 | Vertical slit pupil | Transparent; drawn on top and moved for the gaze effect |

Art direction: midnight-steel eye (#2c3e50 body), icy white-hot core, cold blue flames, no orange except
optional faint ember flecks. Export at 2× the listed logical size for HiDPI (the listed sizes already are 2×).

## 5. Interaction conventions (borrowed from the launcher genre)

- `Alt+Space` (default, configurable) toggles the Eye; `Ctrl+,` opens Settings (global: `Ctrl+Alt+,`).
- Global media keys (configurable): `Ctrl+Alt+Space` play/pause, `Ctrl+Alt+→/←` next/previous,
  `Ctrl+Alt+↑/↓` volume, `Ctrl+Alt+M` mute. Volume hotkeys send real volume keys so Windows shows its flyout.
- `↑/↓` or `Ctrl+N/P` move the selection; hover only selects after the mouse actually moves.
- `↵` primary action, `Ctrl+↵` secondary action, `Ctrl+K` action panel, `Esc` back/close.
- `Tab` autocompletes the selected item's alias or title into the bar.
- Aliases: typing `yt cats` runs the YouTube quicklink with "cats". Alias + space switches to argument mode.
- Fallbacks: when nothing matches, "Search the web for …" entries appear.
- Destructive system commands (shut down, restart, sign out, empty recycle bin) require a second `↵` to confirm.
