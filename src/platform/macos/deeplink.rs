//! `sauron://` on macOS: the scheme is declared in the app bundle's Info.plist and Launch
//! Services registers it when the bundle is installed, so there is nothing to do at runtime.
//! Links arrive as Apple events, see [`super::instance`].

pub fn ensure_registered() {}
