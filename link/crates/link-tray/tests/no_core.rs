//! BUILD-PLAN M10 check 1: the tray app's dependency tree has no `link-core`
//! (it talks to the agent only through the local API, `link-api`). Also checks
//! the licences file the About screen shows.

use std::process::Command;

#[test]
fn dependency_tree_has_no_link_core() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args([
            "tree",
            "-p",
            "link-tray",
            "--edges",
            "normal,build",
            "--prefix",
            "none",
            "--offline",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo tree runs");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.lines().any(|l| l.starts_with("link-api ")),
        "link-api is a dependency:\n{text}"
    );
    for banned in [
        "link-core ",
        "link-trust ",
        "link-transfer ",
        "link-jobs ",
        "iroh ",
    ] {
        assert!(
            !text.lines().any(|l| l.starts_with(banned)),
            "{} must not be in link-tray's tree",
            banned.trim()
        );
    }
}

/// BUILD-PLAN M12a check 8: the bundle identifier is frozen in
/// `installer/macos/bundle-id.txt`; the Tauri config and the Info.plist part
/// must say the same.
#[test]
fn bundle_identity_is_frozen() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let frozen = std::fs::read_to_string(root.join("../../installer/macos/bundle-id.txt"))
        .expect("bundle-id.txt");
    let frozen = frozen.trim();
    let conf: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("tauri.conf.json")).unwrap())
            .unwrap();
    assert_eq!(conf["identifier"].as_str(), Some(frozen), "tauri.conf.json");
    let plist =
        std::fs::read_to_string(root.join("../../installer/macos/Info.plist.part")).unwrap();
    let at = plist
        .find("<key>CFBundleIdentifier</key>")
        .expect("CFBundleIdentifier");
    let rest = &plist[at..];
    let value = rest
        .split("<string>")
        .nth(1)
        .and_then(|s| s.split("</string>").next())
        .unwrap();
    assert_eq!(value, frozen, "Info.plist.part");
    let agent =
        std::fs::read_to_string(root.join("../../installer/macos/app.evani.link.agent.plist"))
            .unwrap();
    assert!(
        agent.contains(&format!("<string>{frozen}</string>")),
        "the LaunchAgent names the app"
    );
}

#[test]
fn about_screen_shows_the_generated_third_party_notices() {
    // ui/notices/<id>.txt are copies of THIRD-PARTY-NOTICES.md and notices/<id>.txt
    // (run link/scripts/make-licences.mjs after link/scripts/make-notices.mjs).
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |p: std::path::PathBuf| {
        std::fs::read_to_string(&p)
            .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
            .replace("\r\n", "\n")
    };
    for (id, src) in [
        ("overview", "THIRD-PARTY-NOTICES.md"),
        ("tray", "notices/tray.txt"),
        ("agent", "notices/agent.txt"),
        ("cli", "notices/cli.txt"),
        ("firewall", "notices/firewall.txt"),
    ] {
        let shown = read(root.join(format!("ui/notices/{id}.txt")));
        let generated = read(root.join("../..").join(src));
        assert!(
            shown == generated,
            "ui/notices/{id}.txt is out of date: run link/scripts/make-licences.mjs"
        );
    }
    let js = std::fs::read_to_string(root.join("ui/app.js")).unwrap();
    assert!(
        js.contains("notices/' + id + '.txt"),
        "the About screen reads the notice files"
    );
}

#[test]
fn about_screen_licences_hold_the_iroh_credit_and_bsd3_notice() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let shown = std::fs::read_to_string(root.join("ui/licences.txt")).expect("ui/licences.txt");
    assert!(
        shown
            .contains("Iroh (n0-computer), https://github.com/n0-computer/iroh, MIT OR Apache-2.0")
    );
    let bsd3 = std::fs::read_to_string(root.join("../../third-party/iroh/LICENSE-BSD3")).unwrap();
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        norm(&shown).contains(&norm(&bsd3)),
        "the BSD-3 notice is shown in full"
    );
    let credits = std::fs::read_to_string(root.join("../../CREDITS.md")).unwrap();
    assert!(
        norm(&shown).contains(&norm(&credits)),
        "CREDITS.md is shown in full (run link/scripts/make-licences.mjs)"
    );
}

/// A second `started` from the other computer must close the old H.264 decoder
/// before a new one is made (as the Remote tab does), so decoders don't pile up.
#[test]
fn watch_window_closes_the_old_decoder_when_a_second_started_arrives() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let js = std::fs::read_to_string(root.join("ui/screens.js")).expect("ui/screens.js");
    let started = js
        .split("msg.type === 'started'")
        .nth(1)
        .expect("the started handler");
    let handler = started.split("msg.type === 'stalled'").next().unwrap();
    let close = handler
        .find("closeViewerDecoder()")
        .expect("started closes the old decoder");
    let make = handler
        .find("new VideoDecoder")
        .expect("started makes a decoder");
    assert!(
        close < make,
        "the old decoder is closed before the new one is made"
    );
    assert!(js.contains("function closeViewerDecoder()"));
}
