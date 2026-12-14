//! Embeds the Eye icon and a version-info block into sauron.exe so Explorer, the taskbar
//! and "Apps & features" show Sauron properly. Needs rc.exe from the Windows SDK, which
//! comes with the MSVC build tools; without it the build still succeeds, just unbranded.
//!
//! Regenerate the icon with `cargo run -- --write-icon assets\sauron.ico`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/sauron.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    if std::path::Path::new("assets/sauron.ico").exists() {
        res.set_icon("assets/sauron.ico");
    } else {
        println!("cargo:warning=assets/sauron.ico is missing; building without an exe icon");
    }
    res.set_language(0x0409) // en-US
        .set("ProductName", "Sauron")
        .set("FileDescription", "Sauron")
        .set("InternalName", "sauron")
        .set("OriginalFilename", "sauron.exe")
        .set("CompanyName", "Sauron")
        .set("LegalCopyright", "MIT License");
    if let Err(e) = res.compile() {
        println!("cargo:warning=could not embed the icon/version info: {e}");
    }
}
