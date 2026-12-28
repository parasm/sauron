//! Switch Windows: the windows a person would name when asked what is open, most recently used
//! first.
//!
//! The window server knows every window and its place in the stack, without any permission, but
//! can't tell a minimized window from the leftovers apps keep around. The apps themselves can,
//! through Accessibility, which also gives titles; but they may hang. So the window server's list
//! is the basis, all apps are asked at the same time, and those that don't answer soon are listed
//! with what is known without them. See [`judge`] for the rules.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use sauron_mac::app::{self, RunningApp};
use sauron_mac::window::{self, AxWindow, CgWindow};
use sauron_mac::{Error as MacError, permissions};

use super::spaces::{Place, Spaces};
use super::{fills, monitors, rect_from};
use crate::{Monitor, WindowInfo, monitor};

/// How long the list waits for the apps. Most answer within a few milliseconds; one that macOS
/// has put to sleep in the background takes longer.
const PATIENCE: Duration = Duration::from_millis(250);

/// Lists the open windows of ordinary apps (those in the Dock), most recently used first: from
/// front to back, then minimized ones and those of hidden apps, then those on other Spaces, with
/// `on_current_desktop == false`.
///
/// Sauron's own windows are never listed; `exclude` leaves out one more. The window server takes
/// some 15 ms; with Accessibility the slowest app's answer comes on top, a quarter of a second at
/// most when one hangs.
///
/// Without Accessibility, minimized windows are missing, dialogs attached to a window (sheets) are
/// listed separately, and titles need Screen Recording; without that too, the app's name takes
/// their place. Of windows on other Spaces even Accessibility doesn't give the title.
pub fn list_windows(exclude: Option<isize>) -> Vec<WindowInfo> {
    let own_pid = i32::try_from(std::process::id()).ok();
    let mut apps: HashMap<i32, Option<RunningApp>> = HashMap::new();
    let mut windows = window::list(true);
    windows.retain(|w| {
        w.is_ordinary()
            && Some(w.pid) != own_pid
            && Some(w.handle()) != exclude
            && apps.entry(w.pid).or_insert_with(|| app::by_pid(w.pid).filter(|a| a.is_regular)).is_some()
    });

    let reports = if permissions::accessibility() {
        let pids: HashSet<i32> = windows.iter().map(|w| w.pid).collect();
        ask_all(pids, PATIENCE, report)
    } else {
        HashMap::new()
    };
    let spaces = Spaces::read();
    let titles_readable = permissions::screen_recording();
    let displays = monitors();

    let mut listed: Vec<(Verdict, WindowInfo)> = windows
        .into_iter()
        .filter_map(|w| {
            let app = apps.get(&w.pid)?.as_ref()?;
            let entry = reports.get(&w.pid).map(|windows| windows.get(&w.id));
            let place =
                if w.on_screen { Place::Here } else { spaces.as_ref().map_or(Place::Unknown, |s| s.place_of(w.id)) };
            let verdict = judge(&Candidate {
                on_screen: w.on_screen,
                size: (w.bounds.width, w.bounds.height),
                untitled: titles_readable && w.title.is_none(),
                app_hidden: app.is_hidden,
                place,
                entry,
            })?;
            Some((verdict, describe(&w, app, entry.flatten(), verdict, &displays)))
        })
        .collect();
    // Stable, so the order within each group stays.
    listed.sort_by_key(|(verdict, _)| *verdict);
    listed.into_iter().map(|(_, info)| info).collect()
}

fn describe(
    w: &CgWindow,
    app: &RunningApp,
    entry: Option<&Entry>,
    verdict: Verdict,
    displays: &[Monitor],
) -> WindowInfo {
    let exe_name = app.app_name();
    let app_name = if app.name.is_empty() { exe_name.clone() } else { app.name.clone() };
    let title = entry.map(|e| e.title.as_str()).into_iter().chain(w.title.as_deref()).map(str::trim);
    let title = title.into_iter().find(|t| !t.is_empty()).unwrap_or(&app_name).to_owned();
    let bounds = rect_from(w.bounds);
    let display = monitor::showing(displays, bounds);
    WindowInfo {
        hwnd: w.handle(),
        title,
        process_id: w.pid.unsigned_abs(),
        exe_path: app.executable_path.clone(),
        exe_name,
        app_name,
        is_minimized: verdict == Verdict::Minimized,
        is_maximized: verdict != Verdict::Minimized && display.is_some_and(|d| fills(bounds, d.work_area)),
        monitor_index: display.map_or(0, |d| d.index),
        on_current_desktop: verdict != Verdict::OtherSpace,
    }
}

// ---------------------------------------------------------------------------------------------
// Which windows count
// ---------------------------------------------------------------------------------------------

/// What an app says about one of its windows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Entry {
    title: String,
    minimized: bool,
    /// The app doesn't call it a window of any known kind.
    unknown_kind: bool,
}

/// What is known about a window, judged by [`judge`].
#[derive(Clone, Copy, Debug)]
struct Candidate<'a> {
    on_screen: bool,
    size: (f64, f64),
    /// Titles could be read, but this window has none.
    untitled: bool,
    app_hidden: bool,
    place: Place,
    /// `None`: the app wasn't asked or didn't answer. `Some(None)`: it answered, and doesn't list
    /// this window.
    entry: Option<Option<&'a Entry>>,
}

/// How a window is listed, in the order of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Verdict {
    /// On the screen, perhaps covered by others.
    Visible,
    /// On this Space, but its app is hidden.
    Hidden,
    /// In the Dock.
    Minimized,
    OtherSpace,
}

/// Decides whether and how to list a window that is on the ordinary layer, not transparent and not
/// tiny.
///
/// Apps list their windows on the Spaces that are showing, minimized ones and, when hidden, all of
/// them. So if the app answered,
///
/// * what it lists is a window, unless it doesn't know what kind and there is no title either;
/// * what it doesn't list is part of another window (a sheet, a pop-over, a toolbar), a tab in the
///   background or a leftover, unless it is on another Space.
///
/// Without an answer, what is on the screen counts. Of the rest, windows on other Spaces do, and
/// those of hidden apps, if they have a title (or titles are unknown) and aren't as flat as the
/// toolbars and title bars that belong to full-screen windows. An unseen window on this Space may
/// be minimized or a leftover, nobody can tell; it isn't listed.
fn judge(c: &Candidate<'_>) -> Option<Verdict> {
    const SMALLEST: (f64, f64) = (100.0, 60.0);

    if let Some(Some(entry)) = c.entry {
        if entry.unknown_kind && entry.title.trim().is_empty() && c.untitled {
            return None;
        }
        return Some(match c.place {
            _ if entry.minimized => Verdict::Minimized,
            _ if c.on_screen => Verdict::Visible,
            Place::Elsewhere => Verdict::OtherSpace,
            _ => Verdict::Hidden,
        });
    }
    if c.size.0 < SMALLEST.0 || c.size.1 < SMALLEST.1 {
        return None;
    }
    let answered = c.entry.is_some();
    if c.on_screen {
        return (!answered).then_some(Verdict::Visible);
    }
    match c.place {
        _ if c.untitled => None,
        Place::Elsewhere => Some(Verdict::OtherSpace),
        Place::Here if c.app_hidden && !answered => Some(Verdict::Hidden),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Asking the apps
// ---------------------------------------------------------------------------------------------

/// An app's windows by `CGWindowID`. `None` if it hangs, lists nothing (some games and toolkits
/// don't take part in Accessibility) or doesn't say which window is which.
fn report(pid: i32) -> Option<HashMap<u32, Entry>> {
    let mut windows = HashMap::new();
    for w in AxWindow::for_pid(pid).ok()? {
        let Some(id) = w.id() else { continue };
        let title = match w.title() {
            // Don't spend half a second on each of its windows.
            Err(MacError::Timeout) => return None,
            other => other.unwrap_or_default(),
        };
        let unknown_kind = w.subrole().map_or(true, |s| s == "AXUnknown");
        windows.insert(id, Entry { title, minimized: w.is_minimized().unwrap_or(false), unknown_kind });
    }
    (!windows.is_empty()).then_some(windows)
}

/// Asks all processes at once, each on a thread of its own, and returns the answers that arrive
/// within `patience`. The other threads end by themselves; nobody listens to them any more.
fn ask_all<T: Send + 'static>(
    pids: impl IntoIterator<Item = i32>,
    patience: Duration,
    ask: impl Fn(i32) -> Option<T> + Send + Sync + 'static,
) -> HashMap<i32, T> {
    let ask = Arc::new(ask);
    let (tx, rx) = mpsc::channel();
    for pid in pids {
        let (tx, ask) = (tx.clone(), ask.clone());
        let asking = std::thread::Builder::new().name("sauron-ax-windows".into()).spawn(move || {
            // Failing to send only means that the answer comes too late.
            let _ = tx.send((pid, ask(pid)));
        });
        if let Err(e) = asking {
            log::warn!("couldn't start a thread to ask process {pid} for its windows: {e}");
        }
    }
    // The threads hold the remaining senders: without this one the channel closes after the last
    // answer.
    drop(tx);
    let deadline = Instant::now() + patience;
    let mut answers = HashMap::new();
    while let Ok((pid, answer)) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        if let Some(answer) = answer {
            answers.insert(pid, answer);
        }
    }
    answers
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn window() -> Candidate<'static> {
        Candidate {
            on_screen: true,
            size: (800.0, 600.0),
            untitled: false,
            app_hidden: false,
            place: Place::Here,
            entry: None,
        }
    }

    fn unseen(place: Place) -> Candidate<'static> {
        Candidate { on_screen: false, place, ..window() }
    }

    fn entry(title: &str) -> Entry {
        Entry { title: title.into(), ..Entry::default() }
    }

    #[test]
    fn without_an_answer_from_the_app() {
        assert_eq!(judge(&window()), Some(Verdict::Visible));
        assert_eq!(judge(&Candidate { untitled: true, ..window() }), Some(Verdict::Visible), "it is there to see");
        assert_eq!(judge(&Candidate { size: (1512.0, 37.0), ..window() }), None, "a toolbar in full screen");

        assert_eq!(judge(&unseen(Place::Elsewhere)), Some(Verdict::OtherSpace));
        assert_eq!(judge(&Candidate { untitled: true, ..unseen(Place::Elsewhere) }), None);
        assert_eq!(judge(&Candidate { size: (1512.0, 37.0), ..unseen(Place::Elsewhere) }), None);
        assert_eq!(judge(&unseen(Place::Nowhere)), None, "closed, or a tab in the background");
        assert_eq!(judge(&unseen(Place::Here)), None, "minimized or a leftover, who knows");
        assert_eq!(judge(&unseen(Place::Unknown)), None);
        assert_eq!(judge(&Candidate { app_hidden: true, ..unseen(Place::Here) }), Some(Verdict::Hidden));
        assert_eq!(judge(&Candidate { app_hidden: true, ..unseen(Place::Nowhere) }), None);
    }

    #[test]
    fn windows_the_app_lists() {
        let (plain, minimized) = (entry("Notes"), Entry { minimized: true, ..entry("Notes") });
        let listed = |entry| Some(Some(entry));
        assert_eq!(judge(&Candidate { entry: listed(&plain), ..window() }), Some(Verdict::Visible));
        for place in [Place::Here, Place::Elsewhere, Place::Nowhere, Place::Unknown] {
            assert_eq!(judge(&Candidate { entry: listed(&minimized), ..unseen(place) }), Some(Verdict::Minimized));
        }
        assert_eq!(judge(&Candidate { entry: listed(&plain), ..unseen(Place::Here) }), Some(Verdict::Hidden));
        assert_eq!(judge(&Candidate { entry: listed(&plain), ..unseen(Place::Unknown) }), Some(Verdict::Hidden));
        assert_eq!(judge(&Candidate { entry: listed(&plain), ..unseen(Place::Elsewhere) }), Some(Verdict::OtherSpace));
        let small = Candidate { size: (90.0, 40.0), entry: listed(&plain), ..window() };
        assert_eq!(judge(&small), Some(Verdict::Visible), "the app knows better than a rule about sizes");
    }

    #[test]
    fn listed_things_of_no_known_kind_need_a_title() {
        let nameless = Entry { unknown_kind: true, ..entry(" ") };
        let game = Entry { unknown_kind: true, ..entry("Some Game") };
        let c = Candidate { untitled: true, entry: Some(Some(&nameless)), ..window() };
        assert_eq!(judge(&c), None);
        assert_eq!(judge(&Candidate { untitled: false, ..c }), Some(Verdict::Visible));
        assert_eq!(judge(&Candidate { entry: Some(Some(&game)), ..c }), Some(Verdict::Visible), "a borderless window");
    }

    #[test]
    fn things_the_app_does_not_list() {
        let c = |c| Candidate { entry: Some(None), ..c };
        assert_eq!(judge(&c(window())), None, "a sheet belongs to its window");
        assert_eq!(judge(&c(unseen(Place::Here))), None);
        assert_eq!(judge(&c(Candidate { app_hidden: true, ..unseen(Place::Here) })), None, "it would be listed");
        assert_eq!(judge(&c(unseen(Place::Nowhere))), None);
        assert_eq!(judge(&c(unseen(Place::Elsewhere))), Some(Verdict::OtherSpace), "apps leave those out");
    }

    #[test]
    fn the_order_of_the_list() {
        let mut order = [Verdict::OtherSpace, Verdict::Minimized, Verdict::Visible, Verdict::Hidden];
        order.sort();
        assert_eq!(order, [Verdict::Visible, Verdict::Hidden, Verdict::Minimized, Verdict::OtherSpace]);
    }

    fn textedit() -> (CgWindow, RunningApp) {
        let window = CgWindow {
            id: 42,
            pid: 4711,
            owner: "TextEdit".into(),
            title: None,
            layer: 0,
            bounds: sauron_mac::Rect::new(0.0, 38.0, 1512.0, 894.0),
            on_screen: true,
            alpha: 1.0,
        };
        let app = RunningApp {
            pid: 4711,
            name: "Texteditor".into(),
            bundle_id: Some("com.apple.TextEdit".into()),
            bundle_path: Some("/System/Applications/TextEdit.app".into()),
            executable_path: Some("/System/Applications/TextEdit.app/Contents/MacOS/TextEdit".into()),
            is_regular: true,
            is_hidden: false,
        };
        (window, app)
    }

    fn macbook() -> Vec<Monitor> {
        vec![Monitor {
            handle: 1,
            index: 0,
            rect: crate::Rect::new(0, 0, 1512, 982),
            work_area: crate::Rect::new(0, 38, 1512, 933),
            dpi: 192,
            is_primary: true,
        }]
    }

    #[test]
    fn describing_a_window() {
        let (w, app) = textedit();
        let info = describe(&w, &app, Some(&entry("Letter.txt")), Verdict::Visible, &macbook());
        assert_eq!(
            info,
            WindowInfo {
                hwnd: 42,
                title: "Letter.txt".into(),
                process_id: 4711,
                exe_path: Some(PathBuf::from("/System/Applications/TextEdit.app/Contents/MacOS/TextEdit")),
                exe_name: "TextEdit".into(),
                app_name: "Texteditor".into(),
                is_minimized: false,
                is_maximized: true,
                monitor_index: 0,
                on_current_desktop: true,
            }
        );
        let minimized = describe(&w, &app, None, Verdict::Minimized, &macbook());
        assert!(minimized.is_minimized && !minimized.is_maximized && minimized.on_current_desktop);
        let elsewhere = describe(&w, &app, None, Verdict::OtherSpace, &[]);
        assert!(!elsewhere.on_current_desktop && !elsewhere.is_maximized);
        assert_eq!(elsewhere.monitor_index, 0);
    }

    #[test]
    fn the_best_title_there_is() {
        let (w, app) = textedit();
        let title = |w: &CgWindow, e: Option<&Entry>| describe(w, &app, e, Verdict::Visible, &[]).title;
        let from_server = CgWindow { title: Some("From the window server".into()), ..w.clone() };
        assert_eq!(title(&from_server, Some(&entry("From the app"))), "From the app");
        assert_eq!(title(&from_server, Some(&entry("  "))), "From the window server");
        assert_eq!(title(&from_server, None), "From the window server");
        assert_eq!(title(&w, Some(&entry(""))), "Texteditor", "never empty");
    }

    #[test]
    fn a_hung_app_does_not_hold_up_the_others() {
        let start = Instant::now();
        let answers = ask_all(1..=20, Duration::from_millis(200), |pid| {
            if pid == 7 {
                std::thread::sleep(Duration::from_secs(3));
            }
            (pid != 8).then_some(pid * 10)
        });
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        assert_eq!(answers.len(), 18, "all but the hung one and the one without an answer");
        assert_eq!(answers.get(&20), Some(&200));
    }

    #[test]
    fn nobody_waits_when_everyone_has_answered() {
        let start = Instant::now();
        assert_eq!(ask_all(1..=5, Duration::from_secs(10), Some).len(), 5);
        assert!(ask_all([], Duration::from_secs(10), Some).is_empty());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// Read-only: what is on the screen now, compared with the window server's own order.
    #[test]
    fn the_real_list_is_front_to_back() {
        let listed = list_windows(None);
        let own_pid = std::process::id();
        assert!(listed.iter().all(|w| w.process_id != own_pid));
        let stack: Vec<isize> = window::list(false).iter().map(CgWindow::handle).collect();
        let places: Vec<usize> = listed.iter().filter_map(|w| stack.iter().position(|h| *h == w.hwnd)).collect();
        // The user may be switching windows right now; then there is nothing to compare.
        if stack == window::list(false).iter().map(CgWindow::handle).collect::<Vec<_>>() && list_windows(None) == listed
        {
            assert!(places.is_sorted(), "{places:?}");
        }
        for w in &listed {
            assert!(!(w.is_minimized && !w.on_current_desktop));
        }
    }
}
