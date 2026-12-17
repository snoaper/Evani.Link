fn main() {
    // tauri-build by default links the C++ runtime (vcruntime) into the program but leaves
    // the Universal CRT as `api-ms-win-crt-*.dll` imports. The workspace's
    // `.cargo/config.toml` already builds with `+crt-static` (the whole C runtime inside
    // the .exe, as the agent, CLI and firewall helper do), so turn Tauri's own mix off:
    // otherwise its link flags would put the dynamic UCRT back.
    let attrs = tauri_build::Attributes::new()
        .windows_attributes(tauri_build::WindowsAttributes::new().static_vc_runtime(false));
    tauri_build::try_build(attrs).expect("failed to run tauri-build");
}
