//! Build script: embeds the application icon into the Windows executable so it
//! shows in Explorer and the taskbar. Other platforms use the runtime window icon.

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    // `CARGO_CFG_TARGET_OS` reflects the *target*, so cross-compiling from Linux to
    // Windows still embeds the icon, and Windows hosts building for Linux skip it.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/icon.ico")
            .compile()?;
    }
    Ok(())
}
