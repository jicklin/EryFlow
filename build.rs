fn main() {
    println!("cargo:rerun-if-changed=assets/icons/EryFlow.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/icons/EryFlow.ico")
            .compile()
            .expect("embed EryFlow icon");
    }
}
