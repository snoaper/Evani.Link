//! Builds the camera component, `evani-link-camera.dll`, from `component/` (adapted from
//! VCamSample, MIT: `component/LICENSE`) with the Microsoft C++ compiler, and records its SHA-256
//! so the agent can tell whether the installed copy is this one.
//!
//! - `EVANI_VCAM_DLL`: the built file (the setup helper carries it inside itself).
//! - `EVANI_VCAM_DLL_SHA256`: its hash (lower-case hex).
//!
//! The DLL links the C runtime in (`/MT`, as every Evani.Link program) and resolves its imports
//! from System32 only (`/DEPENDENTLOADFLAG:0x800`): it never loads a library from a folder a user
//! can write to. `EVANI_VCAM_DIAG=1` makes a diagnostic build (Windows Sandbox checks only) that
//! writes a log to the service's temp folder; a normal build writes nothing anywhere.

use std::{env, path::PathBuf, process::Command};

#[allow(deprecated)] // `Tool::env`: the INCLUDE and LIB the compiler needs, the same in every cc 1.x
fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let camera = PathBuf::from("../../installer/macos/camera");
        println!("cargo:rerun-if-changed={}", camera.display());
        cc::Build::new()
            .file(camera.join("Agent.m"))
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .flag("-Wno-unused-parameter")
            .compile("evani_camera_client");
        for framework in [
            "CoreMediaIO",
            "CoreMedia",
            "CoreVideo",
            "CoreAudio",
            "Security",
            "CoreGraphics",
            "ImageIO",
            "Foundation",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        return;
    }
    println!("cargo:rerun-if-changed=component");
    println!("cargo:rerun-if-env-changed=EVANI_VCAM_DIAG");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let target = env::var("TARGET").expect("TARGET");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("component");
    let diag = env::var("EVANI_VCAM_DIAG").is_ok_and(|v| v == "1");

    let mut b = cc::Build::new();
    b.cpp(true)
        .static_crt(true)
        .flag("/std:c++20")
        .flag("/EHsc")
        .flag("/permissive-")
        .flag("/GS")
        .flag("/guard:cf")
        .flag("/sdl")
        .flag("/utf-8")
        .define("UNICODE", None)
        .define("_UNICODE", None)
        .include(&dir);
    if diag {
        b.define("EVANI_VCAM_DIAG", "1");
    }
    // C++/WinRT's headers live beside the Windows SDK's `um` folder.
    if let Some(tool) = cc::windows_registry::find_tool(&target, "cl.exe") {
        for (k, v) in tool.env() {
            if k.eq_ignore_ascii_case("INCLUDE") {
                for p in env::split_paths(v) {
                    if p.ends_with("um") {
                        let winrt = p.with_file_name("cppwinrt");
                        if winrt.is_dir() {
                            b.include(winrt);
                        }
                    }
                }
            }
        }
    }
    for f in [
        "Activator.cpp",
        "Feed.cpp",
        "MediaSource.cpp",
        "MediaStream.cpp",
        "dllmain.cpp",
    ] {
        b.file(dir.join(f));
    }
    let objects = b.compile_intermediates();

    let link = cc::windows_registry::find_tool(&target, "link.exe")
        .expect("the Microsoft C++ linker (link.exe) wasn't found");
    let dll = out.join("evani-link-camera.dll");
    let mut cmd = Command::new(link.path());
    for (k, v) in link.env() {
        cmd.env(k, v);
    }
    cmd.arg("/NOLOGO")
        .arg("/DLL")
        .arg(format!("/OUT:{}", dll.display()))
        .arg(format!(
            "/DEF:{}",
            dir.join("evani-link-camera.def").display()
        ))
        .arg(format!(
            "/PDB:{}",
            out.join("evani-link-camera.pdb").display()
        ))
        .arg("/DEPENDENTLOADFLAG:0x800")
        .arg("/NXCOMPAT")
        .arg("/DYNAMICBASE")
        .arg("/HIGHENTROPYVA")
        .arg("/GUARD:CF")
        .arg("/OPT:REF")
        .arg("/OPT:ICF")
        .arg("/INCREMENTAL:NO")
        .arg("/BREPRO")
        .args(&objects)
        .args([
            "mfplat.lib",
            "mfuuid.lib",
            "mfsensorgroup.lib",
            "cfgmgr32.lib",
            "advapi32.lib",
            "ole32.lib",
            "oleaut32.lib",
            "runtimeobject.lib",
            "propsys.lib",
            "shell32.lib",
            "kernel32.lib",
            "user32.lib",
        ]);
    let status = cmd.status().expect("couldn't run link.exe");
    assert!(status.success(), "linking evani-link-camera.dll failed");

    use sha2::Digest;
    let bytes = std::fs::read(&dll).expect("read the built DLL");
    let hash = sha2::Sha256::digest(&bytes);
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    println!("cargo:rustc-env=EVANI_VCAM_DLL={}", dll.display());
    println!("cargo:rustc-env=EVANI_VCAM_DLL_SHA256={hex}");
}
