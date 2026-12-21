fn main() {
    println!("cargo:rerun-if-changed=native/drag.m");
    println!("cargo:rerun-if-changed=native/browser.m");
    println!("cargo:rerun-if-changed=native/pointer.m");
    // A cross-target cargo check only needs the binding types. Native
    // packages compile the AppKit bridge on the Mac that signs the app.
    if cfg!(target_os = "macos") && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("native/drag.m")
            .file("native/browser.m")
            .file("native/pointer.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("evani_drag");
        for framework in [
            "AppKit",
            "ApplicationServices",
            "QuartzCore",
            "CoreGraphics",
            "ImageIO",
            "UniformTypeIdentifiers",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
