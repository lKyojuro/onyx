fn main() -> std::io::Result<()> {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }

    let icon = "../../assets/branding/onyx.ico";
    println!("cargo:rerun-if-changed={icon}");
    winresource::WindowsResource::new()
        .set_icon_with_id(icon, "1")
        .set("ProductName", "Onyx")
        .set("FileDescription", "Onyx — Instant Launcher")
        .set("LegalCopyright", "Copyright © Onyx Contributors")
        .compile_for("onyx-launch")
}
