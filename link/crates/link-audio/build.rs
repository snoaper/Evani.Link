fn main() {
    println!("cargo:rerun-if-changed=native");
    println!("cargo:rustc-check-cfg=cfg(evani_signed_microphone)");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("native/screen-mac.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("evani_screen_sound");
        for framework in ["ScreenCaptureKit", "CoreMedia", "Foundation"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        cc::Build::new()
            .file("native/microphone-mac.c")
            .compile("evani_mic_client");
        println!("cargo:rustc-link-lib=framework=CoreAudio");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    } else if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        cc::Build::new()
            .file("native/microphone-windows.c")
            // Expand the nested SDK GUID macro using the conforming MSVC preprocessor.
            .flag_if_supported("/Zc:preprocessor")
            .compile("evani_mic_client");
        println!("cargo:rustc-link-lib=setupapi");
        signed_driver();
    }
}

// Driver development and end-user setup are deliberately separate. A release
// build can embed only a package returned by Microsoft and verified by SignTool.
fn signed_driver() {
    use std::{env, fs, path::PathBuf, process::Command};
    println!("cargo:rerun-if-env-changed=EVANI_MIC_SIGNED_DIR");
    let Some(dir) = env::var_os("EVANI_MIC_SIGNED_DIR").map(PathBuf::from) else {
        return;
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    assert_eq!(env::var("TARGET").unwrap(), "x86_64-pc-windows-msvc");
    for name in [
        "EvaniLinkMicrophone.inf",
        "EvaniLinkMicrophone.cat",
        "EvaniLinkMicrophone.sys",
    ] {
        let src = dir.join(name);
        println!("cargo:rerun-if-changed={}", src.display());
        fs::copy(src, out.join(name)).expect("missing Evani.Link microphone package file");
    }
    for name in ["EvaniLinkMicrophone.inf", "EvaniLinkMicrophone.sys"] {
        let result = Command::new("signtool.exe")
            .args(["verify", "/kp", "/c"])
            .arg(out.join("EvaniLinkMicrophone.cat"))
            .arg(out.join(name))
            .status()
            .expect("Microsoft SignTool is required to verify the driver");
        assert!(
            result.success(),
            "The Evani.Link microphone catalog was rejected"
        );
    }
    cc::Build::new()
        .file("native/microphone-install.c")
        .compile("evani_mic_setup");
    println!("cargo:rustc-link-lib=newdev");
    println!("cargo:rustc-cfg=evani_signed_microphone");
}
