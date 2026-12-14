---
title: "Alfred, Apple Shortcuts & Automator — automation design references"
researched_on: 2026-12-11
purpose: "Reference for Sauron's automation builder (Settings → Automations) and launcher UX"
sources:
  - https://www.alfredapp.com/ (features help, every workflow object page, advanced: variables, placeholders, debugger, sharing)
  - https://support.apple.com/guide/shortcuts/ (iOS + Mac user guides), https://support.apple.com/guide/automator/
format_notes: "Facts come from the vendors' pages. Section 4 is our own design conclusions for Sauron."
---

# 1. Alfred (macOS launcher)

## 1.1 Core features and their keys
- **One box, keyword modes:** `open` (or press Space), `find` (reveal in Finder), `in` (search file contents), `define`, `spell`, `=` (advanced calculator), `>` (shell command in Terminal), `email`, `music`, `snip`, `1p`, `clear` (bulk-clear clipboard), `random` (album). Keywords are renameable; objects accept `a||b` alias lists.
- **File navigation:** `/` root, `~` home, `*` wildcard, arrow keys to walk folders; `⌘⇧I` toggles the preview pane; Shift-tap = Quick Look.
- **File Buffer (multi-select tray):** `⌥↑` add, `⌥↓` add and advance, `⌥←` remove last, `⌥→` act on all, `⌥⌫` clear; staged rows get an arrow marker and a hover cheat-sheet.
- **Universal Actions:** a selection hotkey anywhere (text / URL / file) opens a type-filtered action list (60+ built-ins: copy, save as snippet, web search, extract URLs…); inside Alfred the → key opens the same list for the highlighted result.
- **Clipboard History:** off by default; retention 24 h / 7 d / 1 m / 3 m; `↩` paste, `⌘C` copy, `⌘S` save as snippet, `fn⌫` delete; "clear" keyword (5 min / 15 min / all); `⌘CC` merges copies; ignores password managers and "concealed" data; `{clipboard:n}` placeholders.
- **Snippets:** collections with shared prefix/suffix; auto-expansion off by default; skipped in secure fields; placeholders `{date}` `{clipboard}` `{cursor}` `{snippet:!sig}` (no recursion).
- **Calculator:** answer appears below; `↩` copies; `=` replaces the expression with its result for chaining; currency symbols ignored.
- **Large Type:** `⌘L` shows the current text/result huge on screen.
- **System commands:** Screen Saver, Show/Empty Trash, Log Out, Sleep, Sleep Displays, Lock, Restart, Shut Down, Hide, Quit, Force Quit, Quit All, Volume Up/Down, Toggle Mute, Eject (All) — optional confirmations.
- **Learning:** 4-week rolling usage + **keyword latching** (the exact typed prefix maps to the chosen result; `c` and `ca` may latch to different apps); can be disabled/cleared.
- **Fallback searches:** shown when nothing matches, or "intelligently at the end"; each is a web search, custom search or a workflow trigger.
- **Alfred Remote** (iOS remote control), **Alfred Gallery** (workflow store with one-click install), **Alfred UI** (JSON-driven native views for workflows).

## 1.2 The workflow editor
- A **canvas** with a right-hand **palette**: Triggers, Inputs, Actions, Automations, Utilities, Outputs (+ Favourites, Prefabs). `/` opens palette search; ⌥-drag a new object to auto-connect; double-click to configure; right-click → notes, "Save as Prefab", Inbound Configuration.
- **Stream model:** every object receives an input *argument* and emits an output argument along its connections; multiple outputs run in Alfred-decided order. Multi-file inputs arrive as discrete args (joined by TAB for single-string objects); Split Arg / Join Args convert.
- **Alternative actions:** a connection can require `↩` + modifiers (`⌘⌥⇧⌃fn`), with a "modifier subtext" shown while held; square vs round markers on the canvas.
- **Variables:** per-run variables (`{var:name}`, set by Arg and Vars / JSON / scripts) and read-only constants (`{const:name}`, e.g. `alfred_workflow_data`); scripts get them as environment variables.
- **Placeholders:** `{query}`, `{date +7d +3h:long}`, `{time}`, `{datetime}`, `{isodate -7d:dd/MM/yy}`, `{clipboard:n}`, `{random:UUID}`, `{random:1..5}`, `{random:a,b,c}`, `{snippet:!sig}`, `{cursor}`; transform chains `{clipboard.trim.uppercase}` (uppercase, lowercase, capitals, trim, reverse, stripdiacritics, stripnonalphanumeric). Replacement order: variables → query → date/time.
- **Debugger:** per-run trace per object, hyperlinked to the canvas, copy-all for bug reports, filter by object/workflow, flush caches; a Debug utility can pass through or stop and print `{variables}` `{constants}` `{config}`.
- **Packaging:** `.alfredworkflow` bundle; a Configuration Builder (text, checkbox, list, file picker + Markdown docs) so users never edit internals; **hotkey and snippet triggers are stripped on import** (user re-binds); hotkey-conflict badges on trigger objects.

## 1.3 Object catalogue (what each node does)
| Group | Objects (key config) |
|---|---|
| Triggers | Hotkey (combo, argument: none/selection/clipboard, related apps, modifier release mode), Snippet (keyword, shared prefix/suffix), External (identifier; `alfred://runtrigger/<bundle>/<id>?argument=` or AppleScript; error codes −1..−4), Remote, Universal Action (name, show-for types), File Action (UTIs, `+public.image` inherits), Contact Action, Fallback Search (title, subtext) |
| Inputs | Keyword (title, subtext, argument Required/Optional/None), Script Filter (interpreter, JSON items, queue mode, queue delay, "Alfred filters results" with 4 match modes, cache/rerun), File Filter (types, scopes, fields, date range, limit, sort), Running Apps Filter, List Filter (CSV import, keep order), Dictionary Lookup, Contact Filter |
| Actions | Open File (open-with), Launch Apps/Files (toggle visibility), Reveal in Finder, Browse in Alfred (stacking: Esc goes back), Browse in Terminal, Action in Alfred, File Buffer, Default Web Search, Open URL (encoding), Run Script (sequential/concurrent; stdout or JSON out), Terminal Command (escaping), Run NSAppleScript |
| Automations | Automation Task (hundreds of no-code tasks), Run Shortcut, System Command, Music Command |
| Utilities | Arg and Vars, Split Arg, Join Args, Junction, Conditional (ordered rows, first match wins, regex, unconnected branch = stop), Dialog/File/Contact Conditional, Delay (seconds), Transform (trim/case/reverse/strip), Replace (regex), Random (UUID/number/word), Expression (math), Hide/Show Alfred, JSON (reconfigure other objects at runtime), Debug, Filter (deprecated) |
| Outputs | Post Notification, Large Type, Copy to Clipboard (paste immediately, transient), Write Text File (data/cache/workflow dirs), Play Sound, Speak, Dispatch Key Combo (count, from argument), Call External Trigger (passthrough args/vars) |

**Script Filter JSON** (the reusable contract): `items[]` with `uid` (learning), `title`, `subtitle`, `arg` (string or array), `icon{path,type,resize}`, `valid`, `match`, `autocomplete` (Tab), `type: default|file|file:skipcheck`, `mods{cmd,alt,ctrl,shift,fn,…}` (override arg/subtitle/icon/valid/variables), `action`, `text{copy,largetype}`, `quicklookurl`, `variables`; top-level `variables`, `cache{seconds,loosereload}`, `rerun`, `skipknowledge`, `strictmods`.

# 2. Apple Shortcuts
- **Model:** a shortcut is an ordered list of actions; each action's output implicitly feeds the next. **Magic Variables** expose every action's output as a blue token insertable into any later parameter; **special variables** (Repeat Item, Repeat Index, Ask Each Time, Current Date); manual Set/Get Variable only when a value changes or accumulates. Any parameter can be a variable, so a choice can be asked at run time.
- **Control flow:** If / Otherwise If / Otherwise / End If (conditions by type: is, is not, contains, >, <, between; Any/All), Repeat N, Repeat with Each (Repeat Item/Index; iteration outputs collect into a list), Choose from Menu (skips unselected branches), Wait, Ask for Input, Show Alert/Result, Stop and Output.
- **Automation triggers (iOS + Mac, identical list):** Time of Day, Alarm, Sleep, Arrive, Leave, CarPlay, Email, Message, Transaction, Wi-Fi, Bluetooth, Apple Watch Workout, NFC, App (opened/closed), Airplane Mode, Do Not Disturb, Low Power Mode, Battery Level, Charger, Sound Recognition. Per-automation "Allow running when locked"; filter by Turned On/Off; "run immediately" vs "ask before running".
- **Action picker:** search field + categories (Media, Web, Scripting, Apps…), info button shows description + input/output types, pins for favourites, suggestions of likely next actions, long-press to drag into position; inline editable parameters; permissions prompts on first use.
- **Debugging:** Run/Stop buttons in the editor, undo/redo, close button per action, `shortcuts run "Name"` CLI (exit code 0/1), Quick Look/Show Alert as breakpoints.
- **Launch points:** Siri, widgets, Spotlight, share sheet, menu bar/Quick Actions (Mac), URL scheme, command line, Action button, back-tap, Apple Watch.

# 3. Automator
- Linear **pipeline**: pick a workflow type (Workflow, Application, Quick Action, Folder Action, Calendar Alarm, …), drag actions from a library grouped by app/file type, each action declares its input/output types, drag to reorder, "Watch Me Do" records UI steps, Run Shell Script / AppleScript / JavaScript actions with an in-editor test button. Quick Actions appear in Finder/Services menus. Automator workflows import into Shortcuts.

# 4. [ANALYSIS] What Sauron takes from this
1. **Automations = Shortcuts-style linear lists, not a node canvas.** Alfred's canvas shines for script-filter workflows; for "start X then do Y / at time Z do W" a vertical, draggable list with inline parameters (Shortcuts/Automator) is clearer and fits egui. Nesting via If blocks with indentation.
2. **Triggers:** Manual (root command → also alias, hotkey, deeplink for free), At time (daily / chosen weekdays), Every N minutes, When app starts / quits, When a game goes fullscreen, When Sauron starts. Alfred's External Trigger ⇒ `sauron://run/wf:<id>`.
3. **Steps (v1):** Launch app, Open file/URL, Run any Sauron command, Run script command, Wait, Type text (placeholders), Window layout, Volume / mute / media, Notify, Gaming: kill background apps / night mode / brightness / mouse preset, If (time range, weekday, app running) … else, Stop.
4. **Editor UX borrowed:** "+ Add step" palette with search and categories; drag handle to reorder; inline parameters; Run now + last-run log (Shortcuts' Run button, Alfred's debugger); enable/disable per automation; confirm-before-run flag; duplicate.
5. **Launcher ideas to adopt later:** Alfred's keyword latching per exact prefix; File Buffer staging; Universal Actions on selections (we have per-item Ctrl+K); `=` to chain calculator results; Large Type; argument Required/Optional/None semantics for script commands; Script-Filter-style JSON for plugins.
