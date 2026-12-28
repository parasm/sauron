//! Window management on real windows, which belong to this test itself.
//!
//! Accessibility needs no permission for one's own windows, and nobody notices these: they are
//! fully transparent, ignore the mouse and belong to a process that never becomes active. No other
//! app's window is touched and no key is pressed.
//!
//! The windows need a main thread that runs an event loop, and `cargo test` keeps that thread to
//! itself; hence the small harness. macOS only: on Windows the ignored Notepad tests do this job.
//!
//! ```text
//! cargo test --test own_window -- --nocapture
//! cargo test --test own_window -- --ignored minimized     # shows in the Dock for a moment
//! cargo test --test own_window -- --ignored full_screen   # takes over the screen for some seconds
//! ```
//!
//! The harness chooses tests like the usual one, by name, `--exact`, `--skip`, `--ignored` and
//! `--include-ignored`, and refuses options it doesn't know: it must not run a test that somebody
//! meant to exclude.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac::main();
}

#[cfg(target_os = "macos")]
mod mac {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::time::{Duration, Instant};

    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow, NSWindowCollectionBehavior,
        NSWindowStyleMask,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

    use sauron_desktop::{
        Error, Layout, LayoutContext, LayoutOptions, Monitor, Rect, apply_layout, close, list_windows, minimize,
        monitors, move_resize, target_rect, toggle_maximize, window_bounds,
    };
    use sauron_mac::main_thread;

    type Test = (&'static str, fn(&Windows));

    const TESTS: [Test; 12] = [
        ("the_command_line_is_obeyed", the_command_line_is_obeyed),
        ("every_layout_lands_where_it_should", every_layout_lands_where_it_should),
        ("gaps_are_points", gaps_are_points),
        ("halves_cycle", halves_cycle),
        ("restore_goes_back_to_the_start", restore_goes_back_to_the_start),
        ("a_large_minimum_size_keeps_the_edge", a_large_minimum_size_keeps_the_edge),
        ("a_fixed_size_is_respected", a_fixed_size_is_respected),
        ("maximizing_and_back", maximizing_and_back),
        ("maximizing_within_limits_and_back", maximizing_within_limits_and_back),
        ("calls_on_the_main_thread", calls_on_the_main_thread),
        ("our_own_windows_are_not_listed", our_own_windows_are_not_listed),
        ("closing", closing),
    ];
    const IGNORED: [Test; 2] = [
        ("a_minimized_window_comes_back", a_minimized_window_comes_back),
        ("a_full_screen_window_is_arranged_and_restored", a_full_screen_window_is_arranged_and_restored),
    ];

    /// Handles of the test windows.
    #[derive(Clone, Copy)]
    struct Windows {
        ordinary: isize,
        /// At least 900 x 600.
        stubborn: isize,
        fixed: isize,
        /// At most 700 wide.
        narrow: isize,
        /// Grows in steps of 7 x 17, like a terminal.
        cells: isize,
        /// Closed by a test.
        doomed: isize,
    }

    /// What the command line asks for.
    #[derive(Debug, Default)]
    struct Options {
        /// Parts of names, or whole names if `exact`. None means all tests.
        names: Vec<String>,
        skip: Vec<String>,
        exact: bool,
        ignored: bool,
        include_ignored: bool,
        list: bool,
    }

    impl Options {
        fn parse<S: Into<String>>(args: impl IntoIterator<Item = S>) -> Result<Self, String> {
            let mut options = Self::default();
            let mut args = args.into_iter().map(Into::into);
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--exact" => options.exact = true,
                    "--ignored" => options.ignored = true,
                    "--include-ignored" => options.include_ignored = true,
                    "--list" => options.list = true,
                    // The tests always run in order, one after the other, and show what they print.
                    "--nocapture" | "--no-capture" | "--show-output" | "--quiet" | "-q" | "--shuffle" => {}
                    name if !name.starts_with('-') => options.names.push(arg),
                    option => {
                        let (option, value) = match option.split_once('=') {
                            Some((option, value)) => (option, Some(value.to_owned())),
                            None => (option, None),
                        };
                        let mut value =
                            || value.clone().or_else(|| args.next()).ok_or_else(|| format!("{option} needs a value"));
                        match option {
                            "--skip" => options.skip.push(value()?),
                            "--test-threads" | "--color" | "--format" | "--logfile" | "--shuffle-seed" | "-Z" => {
                                value()?;
                            }
                            _ => return Err(format!("this harness doesn't know the option {arg}")),
                        }
                    }
                }
            }
            Ok(options)
        }

        fn selects(&self, name: &str, is_ignored: bool) -> bool {
            let is_meant =
                |pattern: &String| if self.exact { name == pattern } else { name.contains(pattern.as_str()) };
            let kind = if is_ignored { self.ignored || self.include_ignored } else { !self.ignored };
            kind && (self.names.is_empty() || self.names.iter().any(is_meant)) && !self.skip.iter().any(is_meant)
        }

        fn tests(&self) -> Vec<Test> {
            let ignored = IGNORED.iter().filter(|(name, _)| self.selects(name, true));
            let normal = TESTS.iter().filter(|(name, _)| self.selects(name, false));
            ignored.chain(normal).copied().collect()
        }
    }

    pub fn main() {
        let options = Options::parse(std::env::args().skip(1)).unwrap_or_else(|problem| {
            eprintln!("error: {problem}");
            std::process::exit(101);
        });
        let tests = options.tests();
        if options.list {
            tests.iter().for_each(|(name, _)| println!("{name}: test"));
            return;
        }
        if tests.is_empty() {
            return;
        }

        let mtm = MainThreadMarker::new().expect("the main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        let (keep, windows) = make_windows(mtm);
        std::thread::spawn(move || {
            wait_for("the main loop", main_thread::run_loop_running);
            wait_for("the windows", || window_bounds(windows.doomed).is_ok_and(|b| b.visible.width() > 0));
            let mut failed = 0;
            for (name, test) in &tests {
                let ok = catch_unwind(AssertUnwindSafe(|| test(&windows))).is_ok();
                println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
                failed += usize::from(!ok);
            }
            let result = if failed == 0 { "ok" } else { "FAILED" };
            println!("\ntest result: {result}. {} passed; {failed} failed\n", tests.len() - failed);
            std::process::exit(i32::from(failed > 0) * 101);
        });
        app.run();
        drop(keep);
    }

    fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
        let t = Instant::now();
        while !condition() {
            assert!(t.elapsed() < Duration::from_secs(5), "waited too long for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // ---- the windows ----

    fn make_windows(mtm: MainThreadMarker) -> (Vec<Retained<NSWindow>>, Windows) {
        let all = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        let ordinary = make_window(mtm, "Sauron test", all);
        let stubborn = make_window(mtm, "Stubborn", all);
        stubborn.setContentMinSize(NSSize::new(900.0, 600.0));
        let fixed = make_window(mtm, "Fixed", NSWindowStyleMask::Titled);
        let narrow = make_window(mtm, "Narrow", all);
        narrow.setContentMaxSize(NSSize::new(700.0, 10_000.0));
        let cells = make_window(mtm, "Cells", all);
        cells.setContentResizeIncrements(NSSize::new(7.0, 17.0));
        let doomed = make_window(mtm, "Doomed", all);
        let handles = Windows {
            ordinary: ordinary.windowNumber(),
            stubborn: stubborn.windowNumber(),
            fixed: fixed.windowNumber(),
            narrow: narrow.windowNumber(),
            cells: cells.windowNumber(),
            doomed: doomed.windowNumber(),
        };
        (vec![ordinary, stubborn, fixed, narrow, cells, doomed], handles)
    }

    fn make_window(mtm: MainThreadMarker, title: &str, style: NSWindowStyleMask) -> Retained<NSWindow> {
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
        window.setTitle(&NSString::from_str(title));
        window.setAlphaValue(0.0);
        window.setIgnoresMouseEvents(true);
        window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
        window.orderBack(None);
        window
    }

    // ---- helpers ----

    const PLAIN: LayoutOptions = LayoutOptions { gap: 0, cycle: false };

    fn frame(window: isize) -> Rect {
        window_bounds(window).expect("the window exists").visible
    }

    fn display_of(window: isize) -> Monitor {
        let displays = monitors();
        let rects: Vec<Rect> = displays.iter().map(|m| m.rect).collect();
        displays[sauron_desktop::display_for_rect(&rects, frame(window)).expect("a display")].clone()
    }

    /// Checks where the window is according to `window_bounds`, at once, and to the window server,
    /// which takes a moment to notice. AppKit takes a point off windows at the bottom edge.
    #[track_caller]
    fn assert_frame(window: isize, wanted: Rect) {
        let line = std::panic::Location::caller().line();
        let got = frame(window);
        assert!(got.approx_eq(&wanted, 1), "line {line}: wanted {wanted:?}, got {got:?}");
        let on_screen = || {
            let r = sauron_mac::window::get(window as u32).expect("the window exists").bounds;
            Rect::from_xywh(r.x as i32, r.y as i32, r.width as i32, r.height as i32)
        };
        let t = Instant::now();
        while !on_screen().approx_eq(&wanted, 1) {
            assert!(t.elapsed() < Duration::from_secs(2), "line {line}: wanted {wanted:?}, showing {:?}", on_screen());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // ---- tests ----

    fn the_command_line_is_obeyed(_: &Windows) {
        let chosen = |args: &str| -> Vec<&str> {
            let options = Options::parse(args.split_whitespace()).expect(args);
            options.tests().into_iter().map(|(name, _)| name).collect()
        };
        let (minimized, full_screen) = (IGNORED[0].0, IGNORED[1].0);

        // What changes the screen takes an explicit request.
        for args in ["", "--nocapture --test-threads=1", "--test-threads 1 -q", "--color always", "-Z unstable-options"]
        {
            assert_eq!(chosen(args), TESTS.map(|(name, _)| name), "{args}");
        }
        assert_eq!(chosen("minimized full_screen"), [""; 0]);
        assert_eq!(chosen("--ignored"), [minimized, full_screen]);
        assert_eq!(chosen("--include-ignored").len(), IGNORED.len() + TESTS.len());
        assert_eq!(chosen("--include-ignored minimized closing"), [minimized, "closing"]);
        assert_eq!(chosen("closing --exact"), ["closing"]);
        assert_eq!(chosen("closin --exact"), [""; 0]);

        // And skipping wins.
        for args in ["--skip full_screen --skip minimized", "--skip=full_screen --skip=minimized"] {
            assert_eq!(chosen(&format!("--include-ignored {args}")), TESTS.map(|(name, _)| name), "{args}");
            assert_eq!(chosen(&format!("{args} --ignored")), [""; 0], "{args}");
        }
        assert_eq!(chosen("--ignored full_screen --skip full_screen"), [""; 0]);
        assert_eq!(chosen(&format!("--ignored --exact --skip {full_screen}")), [minimized]);
        assert_eq!(chosen("--ignored --exact --skip full_screen"), [minimized, full_screen], "not a whole name");

        for bad in ["--skp full_screen", "--skip", "--ignored=no", "--exclude=full_screen", "-i", "--"] {
            assert!(Options::parse(bad.split_whitespace()).is_err(), "{bad}");
        }
    }

    fn every_layout_lands_where_it_should(w: &Windows) {
        let options = LayoutOptions { gap: 8, cycle: false };
        let work_areas: Vec<Rect> = monitors().iter().map(|m| m.work_area).collect();
        for layout in Layout::ALL.into_iter().filter(|l| *l != Layout::Restore) {
            // Each from the same place, which none of the layouts leads to.
            move_resize(w.ordinary, Rect::from_xywh(210, 170, 640, 430)).unwrap();
            assert_frame(w.ordinary, Rect::from_xywh(210, 170, 640, 430));
            let work_area = display_of(w.ordinary).work_area;
            let context = LayoutContext { displays: &work_areas, ..LayoutContext::default() };
            let wanted = target_rect(work_area, layout, 8, frame(w.ordinary), &context);
            let t = Instant::now();
            match (apply_layout(w.ordinary, layout, &options), wanted) {
                (Ok(()), Some(wanted)) => {
                    let took = t.elapsed();
                    assert_frame(w.ordinary, wanted);
                    println!("{layout} in {took:?}: {:?}", frame(w.ordinary));
                }
                (Err(Error::NotApplicable), None) => println!("{layout}: not applicable"),
                other => panic!("{layout}: {other:?}"),
            }
        }
    }

    /// The display's scale must not be applied to gaps: coordinates are points already.
    fn gaps_are_points(w: &Windows) {
        let display = display_of(w.ordinary);
        let work = display.work_area;
        println!("gap of 10 on a display with scale {}", display.scale());
        apply_layout(w.ordinary, Layout::Maximize, &LayoutOptions { gap: 10, cycle: false }).unwrap();
        assert_frame(w.ordinary, Rect::new(work.left + 10, work.top + 10, work.right - 10, work.bottom - 10));
        let bounds = window_bounds(w.ordinary).unwrap();
        assert_eq!(bounds.outer, bounds.visible, "no invisible borders");
        apply_layout(w.ordinary, Layout::ReasonableSize, &PLAIN).unwrap();
        let wanted = ((f64::from(work.width()) * 0.6).round() as i32).min(1025);
        assert!((frame(w.ordinary).width() - wanted).abs() <= 1, "{:?}", frame(w.ordinary));
    }

    fn halves_cycle(w: &Windows) {
        let work = display_of(w.ordinary).work_area;
        let options = LayoutOptions { gap: 0, cycle: true };
        // Don't continue the cycle of another test.
        move_resize(w.ordinary, Rect::from_xywh(210, 170, 640, 430)).unwrap();
        for (numerator, denominator) in [(1, 2), (2, 3), (1, 3), (1, 2)] {
            apply_layout(w.ordinary, Layout::RightHalf, &options).unwrap();
            let width = work.width() * numerator / denominator;
            assert_frame(w.ordinary, Rect::new(work.right - width, work.top, work.right, work.bottom));
        }
    }

    fn restore_goes_back_to_the_start(w: &Windows) {
        // Forget what other tests did.
        let _ = apply_layout(w.ordinary, Layout::Restore, &PLAIN);
        assert!(matches!(apply_layout(w.ordinary, Layout::Restore, &PLAIN), Err(Error::NothingToRestore)));
        let start = frame(w.ordinary);
        apply_layout(w.ordinary, Layout::TopLeftQuarter, &PLAIN).unwrap();
        apply_layout(w.ordinary, Layout::LastThird, &PLAIN).unwrap();
        assert!(!frame(w.ordinary).approx_eq(&start, 10));
        apply_layout(w.ordinary, Layout::Restore, &PLAIN).unwrap();
        assert_frame(w.ordinary, start);
        assert!(matches!(apply_layout(w.ordinary, Layout::Restore, &PLAIN), Err(Error::NothingToRestore)));
    }

    fn a_large_minimum_size_keeps_the_edge(w: &Windows) {
        let work = display_of(w.stubborn).work_area;
        apply_layout(w.stubborn, Layout::BottomRightQuarter, &PLAIN).unwrap();
        let got = frame(w.stubborn);
        assert!(got.width() >= 900 && got.height() >= 600, "{got:?}");
        assert_frame(
            w.stubborn,
            Rect::new(work.right - got.width(), work.bottom - got.height(), work.right, work.bottom),
        );
    }

    fn a_fixed_size_is_respected(w: &Windows) {
        let before = frame(w.fixed);
        assert!(matches!(toggle_maximize(w.fixed), Err(Error::NotApplicable)));
        assert_eq!(frame(w.fixed), before);
        let work = display_of(w.fixed).work_area;
        apply_layout(w.fixed, Layout::MoveRight, &PLAIN).unwrap();
        assert_frame(
            w.fixed,
            Rect::from_xywh(work.right - before.width(), before.top, before.width(), before.height()),
        );
        apply_layout(w.fixed, Layout::LeftHalf, &PLAIN).unwrap();
        let got = frame(w.fixed);
        assert_eq!((got.left, got.width(), got.height()), (work.left, before.width(), before.height()));
        assert!(matches!(close(w.fixed), Err(Error::Unsupported(_))), "no close button");
    }

    fn maximizing_and_back(w: &Windows) {
        let _ = apply_layout(w.ordinary, Layout::Restore, &PLAIN);
        let work = display_of(w.ordinary).work_area;
        let start = Rect::from_xywh(230, 190, 600, 400);
        move_resize(w.ordinary, start).unwrap();
        assert_frame(w.ordinary, start);
        toggle_maximize(w.ordinary).unwrap();
        assert_frame(w.ordinary, work);
        toggle_maximize(w.ordinary).unwrap();
        assert_frame(w.ordinary, start);

        // Enlarged by a layout: back to where it was before Sauron came along.
        let _ = apply_layout(w.ordinary, Layout::Restore, &PLAIN);
        let original = frame(w.ordinary);
        apply_layout(w.ordinary, Layout::Maximize, &PLAIN).unwrap();
        assert_frame(w.ordinary, work);
        toggle_maximize(w.ordinary).unwrap();
        assert_frame(w.ordinary, original);
    }

    /// Windows that can't fill the work area must not be enlarged for ever.
    fn maximizing_within_limits_and_back(w: &Windows) {
        for (what, window) in [("limited width", w.narrow), ("character cells", w.cells)] {
            let work = display_of(window).work_area;
            move_resize(window, Rect::from_xywh(230, 190, 600, 400)).unwrap();
            let start = frame(window);
            let mut large = None;
            for _ in 0..2 {
                toggle_maximize(window).unwrap();
                let got = frame(window);
                println!("{what}: {start:?} enlarged to {got:?}");
                assert!(got.width() > start.width() && got.height() > work.height() - 20, "{what}: {got:?}");
                assert!(!got.approx_eq(&work, 2), "{what}: this window wasn't supposed to fill {work:?}");
                assert_frame(window, *large.get_or_insert(got));
                toggle_maximize(window).unwrap();
                assert_frame(window, start);
            }

            // The layout does the same, and leaves gaps too.
            for gap in [0, 10] {
                let _ = apply_layout(window, Layout::Restore, &PLAIN);
                let original = frame(window);
                apply_layout(window, Layout::Maximize, &LayoutOptions { gap, cycle: false }).unwrap();
                assert!(!frame(window).approx_eq(&original, 10), "{what}, gap {gap}");
                toggle_maximize(window).unwrap();
                assert_frame(window, original);
            }
        }
    }

    /// Where the app calls from today.
    fn calls_on_the_main_thread(w: &Windows) {
        let handle = w.ordinary;
        let ok = main_thread::call_on_main(Duration::from_secs(5), move || {
            apply_layout(handle, Layout::LeftHalf, &PLAIN).is_ok()
                && !list_windows(None).iter().any(|w| w.hwnd == handle)
        });
        assert_eq!(ok, Some(true));
        let work = display_of(handle).work_area;
        assert_frame(handle, Rect::new(work.left, work.top, work.left + work.width() / 2, work.bottom));
        assert_eq!(main_thread::call_on_main(Duration::from_secs(5), monitors), Some(monitors()));
    }

    fn our_own_windows_are_not_listed(_: &Windows) {
        let me = std::process::id();
        let t = Instant::now();
        let windows = list_windows(None);
        println!("{} windows in {:?}", windows.len(), t.elapsed());
        assert!(windows.iter().all(|w| w.process_id != me));
    }

    fn closing(w: &Windows) {
        assert!(apply_layout(w.doomed, Layout::Center, &PLAIN).is_ok());
        close(w.doomed).unwrap();
        // The window server keeps it (this process still holds the object), but for the app it is
        // gone. The message must not claim that the window doesn't exist, nor blame a permission.
        wait_for("closing", || apply_layout(w.doomed, Layout::Center, &PLAIN).is_err());
        assert!(matches!(apply_layout(w.doomed, Layout::Center, &PLAIN), Err(Error::Unsupported(_))));
    }

    fn a_minimized_window_comes_back(w: &Windows) {
        move_resize(w.ordinary, Rect::from_xywh(210, 170, 640, 430)).unwrap();
        minimize(w.ordinary).unwrap();
        let shown = || sauron_mac::window::get(w.ordinary as u32).is_some_and(|w| w.on_screen);
        wait_for("minimizing", || !shown());
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(frame(w.ordinary), Rect::from_xywh(210, 170, 640, 430), "where it will come back");
        let t = Instant::now();
        apply_layout(w.ordinary, Layout::LeftHalf, &PLAIN).unwrap();
        println!("back from the Dock and arranged in {:?}", t.elapsed());
        let work = display_of(w.ordinary).work_area;
        assert_frame(w.ordinary, Rect::new(work.left, work.top, work.left + work.width() / 2, work.bottom));
        assert!(shown());
    }

    /// Never run while somebody uses the Mac: it switches to another Space and back, twice.
    fn a_full_screen_window_is_arranged_and_restored(w: &Windows) {
        use sauron_mac::window::AxWindow;

        let full_screen = || AxWindow::find(w.ordinary).unwrap().is_fullscreen().unwrap();
        AxWindow::find(w.ordinary).unwrap().set_fullscreen(true).unwrap();
        wait_for("full screen", full_screen);
        std::thread::sleep(Duration::from_millis(1500));
        assert!(matches!(minimize(w.ordinary), Err(Error::Unsupported(_))));

        let t = Instant::now();
        apply_layout(w.ordinary, Layout::LeftHalf, &PLAIN).unwrap();
        println!("left full screen in {:?}", t.elapsed());
        std::thread::sleep(Duration::from_millis(1000));
        assert!(!full_screen());
        let work = display_of(w.ordinary).work_area;
        assert_frame(w.ordinary, Rect::new(work.left, work.top, work.left + work.width() / 2, work.bottom));

        apply_layout(w.ordinary, Layout::Restore, &PLAIN).unwrap();
        wait_for("full screen again", full_screen);
        std::thread::sleep(Duration::from_millis(1500));
        toggle_maximize(w.ordinary).unwrap();
        wait_for("leaving full screen", || !full_screen());
        std::thread::sleep(Duration::from_millis(1000));
    }
}
