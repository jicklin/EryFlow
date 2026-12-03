fn main() {
    let target = std::env::var("CARGO_CFG_TARGET_OS").unwrap();
    let source = match target.as_str() {
        "windows" => Some("native/locator_windows.c"),
        "macos" => Some("native/locator_macos.m"),
        _ => None,
    };
    if let Some(source) = source {
        println!("cargo:rerun-if-changed={source}");
        println!("cargo:rerun-if-changed=native/locator_taps.h");
        let mut build = cc::Build::new();
        if target == "macos" {
            build.flag("-fobjc-arc");
            println!("cargo:rustc-link-lib=framework=AppKit");
        }
        build.file(source).compile("eryflow_locator");
    }
    println!("cargo:rerun-if-changed=assets/icons/EryFlow.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/icons/EryFlow.ico")
            .compile()
            .expect("embed EryFlow icon");
    }
}
