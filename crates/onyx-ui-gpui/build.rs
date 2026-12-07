fn main() -> std::io::Result<()> {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }

    // Delay-load heavy GPU, DirectWrite, Shell, COM, and network DLLs on MSVC so
    // warm single-instance re-launches only touch `kernel32`/`user32` before
    // forwarding over the Named Pipe and exiting.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-lib=delayimp");
        for dll in [
            "d3d11.dll",
            "dxgi.dll",
            "d2d1.dll",
            "dwrite.dll",
            "dwmapi.dll",
            "shell32.dll",
            "ole32.dll",
            "comctl32.dll",
            "shlwapi.dll",
            "propsys.dll",
            "mpr.dll",
            "netapi32.dll",
            "mfplat.dll",
            "mf.dll",
            "windowscodecs.dll",
        ] {
            println!("cargo:rustc-link-arg-bin=onyx=/DELAYLOAD:{dll}");
        }
        // Silence LNK4199 when a listed DLL is not directly imported.
        println!("cargo:rustc-link-arg-bin=onyx=/IGNORE:4199");
    }

    let icon = "../../assets/branding/onyx.ico";
    println!("cargo:rerun-if-changed={icon}");
    winresource::WindowsResource::new()
        // Keep the resource ID in sync with set_window_icon_from_exe.
        .set_icon_with_id(icon, "1")
        .set("ProductName", "Onyx")
        .set(
            "FileDescription",
            "Onyx — Next-Generation Windows File Explorer",
        )
        .set("LegalCopyright", "Copyright © Onyx Contributors")
        .compile_for("onyx")
}
