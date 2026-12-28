//! Windows: Win32, DWM and the shell.

mod control;
mod icon;
mod layout;
mod monitor;
mod switcher;
mod sys;
mod vdesk;

pub use control::{activate, close, foreground_window, minimize, toggle_maximize};
pub use icon::{exe_icon_rgba, window_icon_rgba};
pub(crate) use layout::LayoutWindow;
pub use layout::window_bounds;
pub use monitor::monitors;
pub use switcher::list_windows;
pub use vdesk::{INJECTED_INPUT_MARKER, close_desktop, desktops, new_desktop, switch_desktop};
