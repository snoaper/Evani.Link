fn main() {
    println!("cargo:rerun-if-changed=src/capture/mac_camera.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    cc::Build::new()
        .file("src/capture/mac_camera.m")
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .compile("evani_mac_camera");
    for framework in ["AVFoundation", "CoreMedia", "CoreVideo", "Foundation"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
