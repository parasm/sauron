//! Tests that need the real main thread: keyboard layouts, `NSScreen`, a running main loop, and
//! Accessibility on a window of our own.
//!
//! `cargo test` runs tests on other threads, so this file brings its own small harness. It first
//! checks what works without a run loop, then runs one like an app does, while the remaining tests
//! run on a worker thread.
//!
//! The window is fully transparent, ignores the mouse and belongs to a process that never becomes
//! active, so nobody notices it. No events are posted and no other app is touched.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac::main();
}

#[cfg(target_os = "macos")]
mod mac {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSScreen, NSTextView, NSWindow,
        NSWindowCollectionBehavior, NSWindowStyleMask,
    };
    use objc2_foundation::{NSPoint, NSRange, NSRect, NSSize, NSString, ns_string};

    use sauron_mac::window::{self, AxWindow};
    use sauron_mac::{Error, Rect, display, keys, main_thread, selection};

    type Test = (&'static str, fn(&Fixture));

    /// Run on the main thread, before there is a run loop.
    const BEFORE: &[Test] = &[
        ("displays_worked_out_agree_with_nsscreen", displays_worked_out_agree_with_nsscreen),
        ("shortcut_keys_on_foreign_layouts", shortcut_keys_on_foreign_layouts),
        ("current_layout_on_the_main_thread", current_layout_on_the_main_thread),
    ];
    /// Run on a worker thread while the main thread runs its loop.
    const DURING: &[Test] = &[
        ("calls_reach_the_main_thread", calls_reach_the_main_thread),
        ("a_busy_main_thread_is_not_waited_for", a_busy_main_thread_is_not_waited_for),
        ("layout_and_displays_from_a_worker", layout_and_displays_from_a_worker),
        ("finding_a_window", finding_a_window),
        ("moving_and_resizing", moving_and_resizing),
        ("a_fixed_window_only_moves", a_fixed_window_only_moves),
        ("zooming", zooming),
        ("reading_the_selection", reading_the_selection),
        ("finding_a_window_by_number", finding_a_window_by_number),
        ("windows_taken_off_the_screen", windows_taken_off_the_screen),
        ("closing", closing),
    ];
    /// Only with `--ignored` or `--include-ignored`.
    const IGNORED: &[Test] =
        &[("minimising_shows_in_the_dock_for_a_moment", minimising_shows_in_the_dock_for_a_moment)];

    /// What the tests share: window numbers, valid during `DURING`.
    #[derive(Clone, Copy, Default)]
    struct Fixture {
        window: isize,
        fixed: isize,
        hidden: isize,
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let has = |flag: &str| args.iter().any(|a| a == flag);
        // Everything that isn't an option (or the value of one) is a filter, as usual.
        let is_value =
            |i: usize| i > 0 && matches!(args[i - 1].as_str(), "--test-threads" | "--skip" | "--color" | "--format");
        let filters: Vec<&String> =
            args.iter().enumerate().filter(|(i, a)| !a.starts_with('-') && !is_value(*i)).map(|(_, a)| a).collect();
        let selected = |name: &str| filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str()));
        if has("--list") {
            for (name, _) in BEFORE.iter().chain(DURING).chain(IGNORED) {
                println!("{name}: test");
            }
            return;
        }
        let ignored = has("--ignored") || has("--include-ignored");
        let normal = !has("--ignored");
        let pick = |tests: &'static [Test], wanted: bool| -> Vec<Test> {
            tests.iter().filter(|(name, _)| wanted && selected(name)).copied().collect()
        };

        let mut failed = run(&pick(BEFORE, normal), &Fixture::default());

        let mut during = pick(DURING, normal);
        // The last regular test closes the window.
        let at = during.iter().position(|(name, _)| *name == "closing").unwrap_or(during.len());
        during.splice(at..at, pick(IGNORED, ignored));

        let mtm = MainThreadMarker::new().expect("the main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        let (windows, fixture) = make_windows(mtm);
        std::thread::spawn(move || {
            wait_for("the main loop", main_thread::run_loop_running);
            failed += run(&during, &fixture);
            println!("\ntest result: {}. {failed} failed\n", if failed == 0 { "ok" } else { "FAILED" });
            std::process::exit(i32::from(failed > 0) * 101);
        });
        app.run();
        drop(windows);
    }

    fn run(tests: &[Test], fixture: &Fixture) -> usize {
        let mut failed = 0;
        for (name, test) in tests {
            let ok = catch_unwind(AssertUnwindSafe(|| test(fixture))).is_ok();
            println!("test main_thread::{name} ... {}", if ok { "ok" } else { "FAILED" });
            failed += usize::from(!ok);
        }
        failed
    }

    fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
        let t = Instant::now();
        while !condition() {
            assert!(t.elapsed() < Duration::from_secs(5), "waited too long for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // ---- the windows ----

    fn make_windows(mtm: MainThreadMarker) -> (Vec<Retained<NSWindow>>, Fixture) {
        let all = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        let window = make_window(mtm, ns_string!("Sauron test"), all);
        let text =
            NSTextView::initWithFrame(NSTextView::alloc(mtm), NSRect::new(NSPoint::ZERO, NSSize::new(400.0, 300.0)));
        text.setString(&NSString::from_str("one two three"));
        text.setSelectedRange(NSRange::new(4, 3));
        window.contentView().expect("a content view").addSubview(&text);
        window.makeFirstResponder(Some(&text));
        let fixed = make_window(mtm, ns_string!("Fixed"), NSWindowStyleMask::Titled);
        let hidden = make_window(mtm, ns_string!("Hidden"), all);
        window.orderBack(None);
        fixed.orderBack(None);
        hidden.orderBack(None);
        let numbers =
            Fixture { window: window.windowNumber(), fixed: fixed.windowNumber(), hidden: hidden.windowNumber() };
        (vec![window, fixed, hidden], numbers)
    }

    fn make_window(mtm: MainThreadMarker, title: &NSString, style: NSWindowStyleMask) -> Retained<NSWindow> {
        let frame = NSRect::new(NSPoint::new(200.0, 200.0), NSSize::new(400.0, 300.0));
        // SAFETY: a plain window; it isn't released on closing (next line), as Rust owns it.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        window.setTitle(title);
        window.setAlphaValue(0.0);
        window.setIgnoresMouseEvents(true);
        window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenNone);
        window
    }

    // ---- before ----

    fn displays_worked_out_agree_with_nsscreen(_: &Fixture) {
        assert!(main_thread::is_main());
        // No run loop yet and nothing cached: a thread has to work it out.
        let worked_out = std::thread::spawn(display::list).join().unwrap();
        let asked = display::list();
        assert_eq!(asked.len(), worked_out.len());
        let mtm = MainThreadMarker::new().unwrap();
        assert_eq!(asked.len(), NSScreen::screens(mtm).len());
        for (ours, theirs) in worked_out.iter().zip(&asked) {
            println!("worked out {:?}, NSScreen {:?} ({})", ours.visible_frame, theirs.visible_frame, theirs.name);
            assert_eq!((ours.id, ours.frame, ours.scale), (theirs.id, theirs.frame, theirs.scale));
            assert!(ours.visible_frame.is_close_to(&theirs.visible_frame, 5.0), "{ours:?} {theirs:?}");
        }
        let main = NSScreen::screens(mtm).firstObject().expect("a screen");
        assert_eq!(asked[0].name, main.localizedName().to_string());
        assert_eq!(asked[0].scale, main.backingScaleFactor());
        // Now the thread can use the answer NSScreen gave.
        assert_eq!(std::thread::spawn(display::list).join().unwrap(), asked);
    }

    fn shortcut_keys_on_foreign_layouts(_: &Fixture) {
        let key = |layout: &str, c| keys::keycode_in_layout(&format!("com.apple.keylayout.{layout}"), c);
        for (layout, c, code) in [
            ("US", 'v', keys::V),
            ("US", 'a', keys::A),
            // French: A and Q, Z and W have changed places.
            ("French", 'a', 12),
            ("French", 'q', 0),
            ("French", 'v', keys::V),
            // German: Z and Y have.
            ("German", 'z', 16),
            ("Dvorak", 'v', 47),
            ("Dvorak", 'c', 34),
            // Dvorak for typing, but shortcuts stay where they are.
            ("DVORAK-QWERTYCMD", 'v', keys::V),
            ("DVORAK-QWERTYCMD", 'c', keys::C),
            // Cyrillic letters, Latin shortcuts.
            ("Russian", 'v', keys::V),
            ("Russian", 'c', keys::C),
            ("Greek", 'v', keys::V),
        ] {
            assert_eq!(key(layout, c), Some(code), "{c} on {layout}");
        }
        assert_eq!(key("Russian", 'ж'), Some(41), "without a Latin letter, the plain one");

        // The other way round: what is on the key that a US keyboard has there.
        let label = |layout: &str, c| keys::char_in_layout(&format!("com.apple.keylayout.{layout}"), c);
        for (layout, place, printed) in [
            ("US", 'k', 'k'),
            ("US", ',', ','),
            ("German", 'z', 'y'),
            ("French", 'a', 'q'),
            ("French", 'm', ','),
            ("French", ',', ';'),
            ("Russian", 'k', 'k'),
        ] {
            assert_eq!(label(layout, place), Some(printed), "{place} on {layout}");
        }
        assert_eq!(label("US", 'é'), None);
        assert_eq!(key("NoSuchLayout", 'v'), None);
    }

    fn current_layout_on_the_main_thread(_: &Fixture) {
        let id = keys::layout_id().expect("a layout");
        println!("current layout: {id}");
        assert_eq!(keys::keycode_for_char('v'), keys::keycode_in_layout(&id, 'v').or(Some(keys::V)));
        assert_eq!(keys::keycode_for_char('V'), keys::keycode_for_char('v'));
        let t = Instant::now();
        for _ in 0..100 {
            keys::keycode_for_char('v');
        }
        println!("{:?} per lookup", t.elapsed() / 100);
    }

    // ---- during ----

    fn calls_reach_the_main_thread(_: &Fixture) {
        assert!(!main_thread::is_main());
        assert_eq!(main_thread::call_on_main(Duration::from_secs(5), main_thread::is_main), Some(true));
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        main_thread::run_on_main(move || flag.store(main_thread::is_main(), Ordering::Release));
        wait_for("run_on_main", || ran.load(Ordering::Acquire));
    }

    fn a_busy_main_thread_is_not_waited_for(_: &Fixture) {
        main_thread::run_on_main(|| std::thread::sleep(Duration::from_millis(400)));
        std::thread::sleep(Duration::from_millis(30));
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let t = Instant::now();
        assert_eq!(
            main_thread::call_on_main(Duration::from_millis(50), move || flag.store(true, Ordering::Release)),
            None
        );
        assert!(t.elapsed() < Duration::from_millis(300), "{:?}", t.elapsed());
        // The main thread gets round to it eventually, and must skip what nobody waits for.
        assert_eq!(main_thread::call_on_main(Duration::from_secs(5), || ()), Some(()));
        assert!(!ran.load(Ordering::Acquire));
    }

    fn layout_and_displays_from_a_worker(_: &Fixture) {
        let id = keys::layout_id().expect("the main thread answers");
        assert_eq!(main_thread::call_on_main(Duration::from_secs(5), keys::layout_id).flatten(), Some(id));
        let here = display::list();
        assert_eq!(main_thread::call_on_main(Duration::from_secs(5), display::list), Some(here));
    }

    fn finding_a_window(f: &Fixture) {
        assert!(window::exists(f.window));
        assert_eq!(window::pid_of(f.window), Some(std::process::id() as i32));
        assert!(window::is_own(f.window));
        // The window has only just been put on the screen.
        wait_for("the window server", || window::get(f.window as u32).is_some_and(|w| w.bounds.width > 0.0));
        let listed = window::get(f.window as u32).expect("listed");
        assert_eq!(listed.title.as_deref(), Some("Sauron test"), "our own titles need no permission");
        assert!(!listed.is_ordinary(), "transparent");

        let w = AxWindow::find(f.window).expect("our own window needs no permission");
        assert_eq!(w.id(), Some(f.window as u32));
        assert_eq!(w.pid(), std::process::id() as i32);
        assert_eq!(w.title().as_deref(), Ok("Sauron test"));
        assert_eq!(w.role().as_deref(), Ok("AXWindow"));
        assert_eq!(w.subrole().as_deref(), Ok("AXStandardWindow"));
        assert_eq!(w.frame(), Ok(listed.bounds), "both worlds use the same coordinates");
        assert_eq!((w.is_minimized(), w.is_fullscreen()), (Ok(false), Ok(false)));
        assert_eq!((w.is_resizable(), w.is_movable()), (Ok(true), Ok(true)));
        w.raise().unwrap();

        let ids: Vec<_> = AxWindow::for_pid(w.pid()).unwrap().iter().map(AxWindow::id).collect();
        assert!(ids.contains(&Some(f.window as u32)) && ids.contains(&Some(f.fixed as u32)), "{ids:?}");
    }

    fn moving_and_resizing(f: &Fixture) {
        let w = AxWindow::find(f.window).unwrap();
        let area = display::list()[0].visible_frame;
        for wanted in [
            Rect::new(area.x, area.y, (area.width / 2.0).floor(), area.height),
            Rect::new(area.x + 300.0, area.y + 100.0, 500.0, 350.0),
            area,
            Rect::new(area.right() - 420.0, area.bottom() - 310.0, 420.0, 310.0),
        ] {
            w.set_frame(wanted).unwrap();
            let got = w.frame().unwrap();
            assert!(got.is_close_to(&wanted, 1.0), "wanted {wanted:?}, got {got:?}");
            wait_for("the window server", || {
                window::get(f.window as u32).is_some_and(|c| c.bounds.is_close_to(&wanted, 1.0))
            });
        }
    }

    fn a_fixed_window_only_moves(f: &Fixture) {
        let w = AxWindow::find(f.fixed).unwrap();
        assert_eq!((w.is_resizable(), w.is_movable()), (Ok(false), Ok(true)));
        let before = w.frame().unwrap();
        w.set_frame(Rect::new(100.0, 120.0, 700.0, 500.0)).unwrap();
        let after = w.frame().unwrap();
        assert_eq!((after.x, after.y), (100.0, 120.0));
        assert_eq!((after.width, after.height), (before.width, before.height));
        assert!(matches!(w.close(), Err(Error::NotSupported(_))), "no close button");
        assert!(matches!(w.zoom(), Err(Error::NotSupported(_))), "no zoom button");
    }

    fn zooming(f: &Fixture) {
        let w = AxWindow::find(f.window).unwrap();
        w.set_frame(Rect::new(300.0, 200.0, 420.0, 320.0)).unwrap();
        let before = w.frame().unwrap();
        w.zoom().unwrap();
        wait_for("zooming", || w.frame().is_ok_and(|r| r.width > before.width && r.height > before.height));
    }

    fn reading_the_selection(f: &Fixture) {
        assert_eq!(selection::selected_text(Some(f.window)), Ok(Some("two".into())));
    }

    /// How windows on other Spaces are found.
    fn finding_a_window_by_number(f: &Fixture) {
        let w = AxWindow::find(f.window).unwrap();
        let t = Instant::now();
        let found = AxWindow::find_by_number(f.window);
        println!("searched for {:?}", t.elapsed());
        assert_eq!(found, Ok(w));
    }

    /// The window server still knows it, but for the app it isn't there.
    fn windows_taken_off_the_screen(f: &Fixture) {
        let number = f.hidden;
        assert!(AxWindow::find(number).is_ok());
        main_thread::run_on_main(move || {
            let mtm = MainThreadMarker::new().expect("the main thread");
            let app = NSApplication::sharedApplication(mtm);
            app.windowWithWindowNumber(number).expect("our window").orderOut(None);
        });
        wait_for("hiding", || AxWindow::find(number) == Err(Error::NotFound));
        assert!(window::exists(number));
        assert!(window::get(number as u32).is_some_and(|w| !w.on_screen));
        assert!(!window::list(false).iter().any(|w| w.id == number as u32));
        let t = Instant::now();
        assert_eq!(AxWindow::find(number), Err(Error::NotFound));
        assert!(t.elapsed() < Duration::from_secs(1), "gives up in time");
    }

    fn minimising_shows_in_the_dock_for_a_moment(f: &Fixture) {
        let w = AxWindow::find(f.window).unwrap();
        w.set_minimized(true).unwrap();
        wait_for("minimising", || w.is_minimized() == Ok(true));
        assert!(AxWindow::find(f.window).is_ok(), "minimised windows can be found");
        w.set_minimized(false).unwrap();
        wait_for("restoring", || w.is_minimized() == Ok(false));
    }

    fn closing(f: &Fixture) {
        let w = AxWindow::find(f.window).unwrap();
        w.close().unwrap();
        wait_for("closing", || !AxWindow::for_pid(w.pid()).unwrap().iter().any(|w| w.id() == Some(f.window as u32)));
        assert!(w.title().is_err() || window::get(f.window as u32).is_none_or(|c| !c.on_screen));
    }
}
