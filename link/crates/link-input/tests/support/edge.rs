// Browser tests run only on a network-disabled, disposable desktop.
// Install the guard before navigation, including in any newly opened tabs.
pub(super) fn in_guest() -> bool {
    std::env::var("EVANI_LINK_SANDBOX_TEST").as_deref() == Ok("1")
        && std::env::var("USERNAME").is_ok_and(|s| s.eq_ignore_ascii_case("WDAGUtilityAccount"))
}

pub(super) fn sandbox_browser(guard: &std::path::Path) -> std::process::Command {
    assert!(in_guest());
    std::fs::create_dir(guard).unwrap();
    std::fs::write(
        guard.join("manifest.json"),
        r#"{
        "name":"Test pointer guard","manifest_version":3,"version":"1",
        "content_scripts":[{"matches":["http://127.0.0.1/*","https://example.org/*"],
        "run_at":"document_start","all_frames":true,"world":"MAIN","js":["guard.js"]}]
    }"#,
    )
    .unwrap();
    std::fs::write(guard.join("guard.js"), r#"
        for (const key of ["requestPointerLock","webkitRequestPointerLock","mozRequestPointerLock"]) {
          Object.defineProperty(Element.prototype,key,{value:()=>Promise.reject(new Error("Disabled in test"))});
        }"#).unwrap();
    let mut browser =
        std::process::Command::new(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe");
    browser
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .arg(format!("--load-extension={}", guard.display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-blink-features=PointerLock",
            "--new-window",
        ]);
    browser
}
