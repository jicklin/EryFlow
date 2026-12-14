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
            build.file("native/remote_display_macos.m");
            println!("cargo:rerun-if-changed=native/remote_display_macos.m");
            println!("cargo:rustc-link-lib=framework=AppKit");
            println!("cargo:rustc-link-lib=framework=CoreGraphics");
        }
        let pet = if target == "macos" {
            "native/pet_macos.m"
        } else {
            "native/pet_windows.c"
        };
        println!("cargo:rerun-if-changed={pet}");
        println!("cargo:rerun-if-changed=native/pet_scene.h");
        println!("cargo:rerun-if-changed=native/pet_theater.h");
        build.file(source).file(pet).compile("eryflow_locator");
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
