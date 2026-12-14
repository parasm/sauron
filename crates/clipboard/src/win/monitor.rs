//! The clipboard monitor thread: a message-only window listening for `WM_CLIPBOARDUPDATE`.

use std::cell::RefCell;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, KillTimer, MSG,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetTimer, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_TIMER, WNDCLASSEXW,
};
use windows::core::PCWSTR;

use crate::Error;

const CLASS_NAME: &str = "Sauron.ClipboardMonitor";
const TIMER_ID: usize = 1;
/// Apps often set the clipboard several times in a row; wait for the burst to end.
const DEBOUNCE_MS: u32 = 60;

thread_local! {
    static HANDLER: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

/// A running monitor thread; stopped and joined on drop.
pub(crate) struct Monitor {
    hwnd: isize,
    thread: Option<JoinHandle<()>>,
}

impl Monitor {
    /// Starts the thread and installs the listener. `on_update` runs on the monitor thread
    /// after each (debounced) clipboard change.
    pub fn spawn(on_update: impl FnMut() + Send + 'static) -> Result<Self, Error> {
        let (ready_tx, ready_rx) = channel::<Result<isize, Error>>();
        let thread = std::thread::Builder::new()
            .name("sauron-clipboard-monitor".into())
            .spawn(move || {
                let hwnd = match unsafe { create_window() } {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                HANDLER.with(|h| *h.borrow_mut() = Some(Box::new(on_update)));
                let _ = ready_tx.send(Ok(hwnd.0 as isize));
                unsafe {
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                HANDLER.with(|h| h.borrow_mut().take());
            })
            .map_err(|e| Error::Thread(e.to_string()))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(hwnd)) => Ok(Self { hwnd, thread: Some(thread) }),
            Ok(Err(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => Err(Error::Thread("monitor thread did not start".into())),
            Err(RecvTimeoutError::Disconnected) => Err(Error::Thread("monitor thread exited".into())),
        }
    }

    /// Asks the monitor to re-check the clipboard as if it had just changed.
    pub fn poke(&self) {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_CLIPBOARDUPDATE, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

unsafe fn create_window() -> Result<HWND, Error> {
    unsafe {
        let class = super::wide(CLASS_NAME);
        let instance = GetModuleHandleW(PCWSTR::null())?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(windows::core::Error::from_thread().into());
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        )?;
        if let Err(e) = AddClipboardFormatListener(hwnd) {
            let _ = DestroyWindow(hwnd);
            return Err(e.into());
        }
        Ok(hwnd)
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CLIPBOARDUPDATE => {
                SetTimer(Some(hwnd), TIMER_ID, DEBOUNCE_MS, None);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_ID => {
                let _ = KillTimer(Some(hwnd), TIMER_ID);
                // try_borrow: a re-entrant timer tick while the handler runs is simply skipped.
                HANDLER.with(|h| {
                    if let Ok(mut guard) = h.try_borrow_mut()
                        && let Some(f) = guard.as_mut()
                    {
                        f();
                    }
                });
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = KillTimer(Some(hwnd), TIMER_ID);
                let _ = RemoveClipboardFormatListener(hwnd);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Creates the message-only window and listener, then tears it down. The handler never
    /// touches the clipboard, so a copy made by the user during the test only bumps a counter.
    #[test]
    fn monitor_starts_and_stops() {
        let hits = Arc::new(AtomicU32::new(0));
        let h = hits.clone();
        let monitor = Monitor::spawn(move || {
            h.fetch_add(1, Ordering::Relaxed);
        })
        .expect("monitor");
        assert_ne!(monitor.hwnd, 0);
        // Two monitors in one process (class already registered) must also work.
        let second = Monitor::spawn(|| {}).expect("second monitor");
        drop(second);
        // A poke must reach the handler without any clipboard access.
        monitor.poke();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while hits.load(Ordering::Relaxed) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(hits.load(Ordering::Relaxed) >= 1);
        drop(monitor);
    }
}
