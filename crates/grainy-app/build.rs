#[cfg(windows)]
#[path = "../windows_resource.rs"]
mod windows_resource;

fn main() {
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=native/grainy.ico");
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            windows_resource::embed("GrainyRS.exe", "Grainy RS photo editor", Some("native/grainy.ico"));
        } else {
            // Preserve the existing icon-only resource on other Windows targets.
            println!("cargo:rerun-if-changed=native/grainy.rc");
            windows_resource::compile("native/grainy.rc", Some("native"));
        }
        println!("cargo:rerun-if-changed=native/hdr_display.cpp");
        let mut native = cc::Build::new();
        if std::env::var_os("CARGO_FEATURE_ZOOM_DIAGNOSTICS").is_some() {
            native.define("GRAINY_ZOOM_DIAGNOSTICS", None);
        }
        native
            .cpp(true)
            .std("c++17")
            .flag_if_supported("/EHsc")
            .file("native/hdr_display.cpp")
            .compile("grainy_hdr_view");
        for lib in ["d3d11", "dxgi", "d3dcompiler", "user32", "gdi32", "shell32"] {
            println!("cargo:rustc-link-lib={lib}");
        }
    }
    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=native/hdr_display_macos.mm");
        println!("cargo:rerun-if-changed=native/macos_vision.mm");
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .flag("-fobjc-arc")
            .file("native/hdr_display_macos.mm")
            .file("native/macos_vision.mm")
            .compile("grainy_macos_native");
        for framework in ["AppKit", "QuartzCore", "Metal", "CoreGraphics", "CoreVideo", "Vision", "Foundation", "IOKit"]
        {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
