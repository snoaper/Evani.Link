//! 0.6.2 (security review S6): the scope test map (`ScopeGuard::set_test_map`,
//! which makes the "Same network only" guard see a loopback path as an internet
//! address or a relay) is in test builds only, never in a shipped program.
//!
//! The map is compiled only with `cfg(test)` or link-core's `test-hooks` feature,
//! and only link-core's own dev-dependency turns that feature on. This test asks
//! cargo, for every shipped program with the features it is built with (the ones
//! Evani.App's `linkBuild.mjs` and `scripts/make-notices.mjs` name), which features
//! every crate in a normal build has (`cargo tree -e no-dev -f "{p} [{f}]"`: one
//! line per crate with its resolved features), and fails if `test-hooks` is among
//! them. A control run with the dev-dependencies shows the check does see it.

use std::{collections::BTreeSet, path::PathBuf, process::Command};

/// The shipped programs: package, features (as `cargo build` gets them).
const SHIPPED: [(&str, &str); 4] = [
    // evani-link-agent.exe
    ("link-agent", "preview release-hints"),
    // evani-link.exe and evani-link-firewall.exe
    ("link-cli", "release-hints"),
    // evani-link-firewall.exe's own list (make-notices.mjs)
    ("link-core", "release-hints"),
    // evani-link-tray.exe (standalone Evani.Link only)
    ("link-tray", ""),
];

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// `cargo tree` of `package` with `features`, edges `edges`: one line per crate,
/// `name vX.Y.Z (path) [feature,feature]`, no tree drawing.
fn tree(package: &str, features: &str, edges: &str) -> String {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut c = Command::new(cargo);
    c.current_dir(workspace())
        .args(["tree", "--locked", "--offline", "--prefix", "none"])
        .args([
            "--target",
            "all",
            "-e",
            edges,
            "-f",
            "{p} [{f}]",
            "-p",
            package,
        ]);
    if !features.is_empty() {
        c.args(["--features", features]);
    }
    let out = c.output().expect("run cargo tree");
    assert!(
        out.status.success(),
        "cargo tree -p {package} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The features `krate` has in a `tree` listing (every line it appears on; cargo
/// gives one crate one feature set per build). Empty if it isn't in the build.
fn features_of(listing: &str, krate: &str) -> Vec<BTreeSet<String>> {
    let head = format!("{krate} v");
    listing
        .lines()
        .filter(|l| l.starts_with(&head))
        .map(|l| {
            let l = l.trim_end().trim_end_matches("(*)").trim_end();
            let inner = l
                .rfind('[')
                .zip(l.rfind(']'))
                .map(|(a, b)| &l[a + 1..b])
                .unwrap_or_else(|| panic!("no feature list on: {l}"));
            inner
                .split(',')
                .filter(|f| !f.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .collect()
}

#[test]
fn no_shipped_program_has_the_scope_test_map() {
    for (package, features) in SHIPPED {
        let normal = tree(package, features, "no-dev");
        // The build checked is the one shipped: the program has its features.
        let own = features_of(&normal, package);
        assert!(
            !own.is_empty(),
            "{package} isn't in its own tree:\n{normal}"
        );
        for f in features.split_whitespace() {
            assert!(
                own.iter().all(|set| set.contains(f)),
                "{package} lacks its shipped feature {f}:\n{normal}"
            );
        }
        // No crate in it, link-core above all, has test-hooks.
        assert!(
            !normal.contains("test-hooks"),
            "{package} ({features}) is built with link-core's test-hooks:\n{normal}"
        );
        // Where the program has link-core, it is the release build of it.
        if !features.is_empty() {
            for set in features_of(&normal, "link-core") {
                assert!(
                    set.contains("release-hints") && !set.contains("test-hooks"),
                    "{package} ({features}) has link-core with {set:?}"
                );
            }
        }
    }
    // The agent and the CLI really do carry link-core (so the check above bites).
    for package in ["link-agent", "link-cli"] {
        let (_, features) = SHIPPED.iter().find(|(p, _)| *p == package).unwrap();
        assert!(
            !features_of(&tree(package, features, "no-dev"), "link-core").is_empty(),
            "{package} has no link-core"
        );
    }
    // Control: with its dev-dependencies (a test build) link-core has the
    // feature, so the check above would see it.
    let test_build = features_of(&tree("link-core", "", "normal,build,dev"), "link-core");
    assert!(
        test_build.iter().any(|set| set.contains("test-hooks")),
        "the control run doesn't see test-hooks: {test_build:?}"
    );
}

#[test]
fn this_test_build_has_the_map() {
    // Compiles only with the feature on (from link-core's dev-dependency).
    let g = link_core::scope::ScopeGuard::new(link_core::scope::LinkScope::Local);
    g.set_test_map(None);
}
