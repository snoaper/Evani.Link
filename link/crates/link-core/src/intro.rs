//! The introductions server: how two paired computers on different networks
//! find each other (SPEC 1.4 "hints service", 6.2).
//!
//! An introductions server only passes connection hints: which relay a
//! computer waits at (looked up by its public key), the public address the
//! server sees it coming from, and the encrypted connection-setup and
//! hole-punch packets until a direct path is open. **No job data passes
//! through it**: no application stream is opened until Iroh reports a direct
//! path ([`crate::path::require_direct`]), and a watch on the relay path closes
//! the link if a single application byte ever shows up on it
//! ([`crate::path::PathMonitor`]).
//!
//! Three settings:
//!
//! | Setting | What is contacted | Dial without a ticket |
//! |---|---|---|
//! | `off` | Nothing at all (the spike's original behaviour) | No: the other computer's ticket is needed |
//! | `n0` | n0's free public relays and its address lookup (`dns.iroh.link`) | Yes: looked up by key |
//! | `<url>` | A relay you run yourself (`iroh-relay`); both computers name the same one | Yes: both wait at that relay |
//!
//! The setting is kept in `settings.json` in the settings folder (see
//! [`crate::trust`]), changed with `evani-link settings introductions <...>`,
//! and can be overridden for one run with `--introductions <...>` or the
//! `EVANI_LINK_INTRODUCTIONS` environment variable. The library default is
//! `off`; the program's default when nothing is set is [`Introductions::program_default`].
//!
//! Note for the spec: SPEC 1.3 and 6.2 say n0's public servers are never used
//! and Evani runs its own hints service. This test build uses n0's public
//! servers as its default **for introductions only**, by the owner's choice for
//! the two-network test, until an own server exists (`<url>` switches to it).
//!
//! **Release builds** (BUILD-PLAN M11a) are built with the cargo feature
//! `release-hints`: n0 is not a setting at all (`n0` is refused with a plain
//! sentence), no n0 relay map or address lookup is ever selected or built, and the
//! default is our own server ([`OWN_SERVERS`], D5), or `off` while it isn't rented.

use std::{fmt, path::Path, str::FromStr};

use anyhow::Context;
use iroh::{RelayMode, RelayUrl};
use serde::{Deserialize, Serialize};

/// The settings file inside the settings folder.
pub const SETTINGS_FILE: &str = "settings.json";
/// Overrides the introductions setting for one run (the tests use it).
pub const INTRODUCTIONS_ENV: &str = "EVANI_LINK_INTRODUCTIONS";
/// n0's public address lookup (pkarr records under `dns.iroh.link`).
#[cfg(not(feature = "release-hints"))]
pub const N0_LOOKUP: &str = "https://dns.iroh.link/pkarr";
/// Release builds know no n0 address lookup.
#[cfg(feature = "release-hints")]
pub const N0_LOOKUP: &str = "(not in this build)";

/// Whether this build may use n0's public servers for introductions (test builds).
pub const N0_ALLOWED: bool = cfg!(not(feature = "release-hints"));

/// Evani's own introductions servers, built into release builds and tried in order
/// (BUILD-PLAN M11a, D5). Empty until the server is rented: release builds then
/// start with introductions off.
pub const OWN_SERVERS: &[&str] = &[];

/// What `n0` gets in a release build.
pub const N0_REFUSED: &str = "This version of Evani.Link doesn't use the free public introductions servers. Use off, or the https:// address of your own server.";

/// n0's relays as a relay mode. Release builds never build n0's relay map.
#[cfg(not(feature = "release-hints"))]
fn n0_relay_mode() -> RelayMode {
    RelayMode::Default
}
#[cfg(feature = "release-hints")]
fn n0_relay_mode() -> RelayMode {
    RelayMode::Disabled
}

/// n0's relay addresses, for people. Empty in release builds.
#[cfg(not(feature = "release-hints"))]
fn n0_relay_urls() -> Vec<String> {
    iroh::defaults::prod::default_relay_map()
        .urls::<Vec<RelayUrl>>()
        .iter()
        .map(short_url)
        .collect()
}
#[cfg(feature = "release-hints")]
fn n0_relay_urls() -> Vec<String> {
    Vec::new()
}

/// Version of the settings file format.
const FORMAT: u32 = 1;

/// Which introductions server, if any, helps two computers find each other.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Introductions {
    /// No server at all: direct or nothing, and the dialler needs a ticket.
    #[default]
    Off,
    /// n0's free public relays and address lookup, for introductions only.
    N0Public,
    /// A relay the owner runs. Both computers name the same one.
    Own(RelayUrl),
}

impl Introductions {
    /// What the program uses when nothing is set: n0's public servers, for
    /// introductions only (the owner's choice for this test build).
    pub fn program_default() -> Self {
        if N0_ALLOWED {
            return Introductions::N0Public;
        }
        OWN_SERVERS
            .iter()
            .find_map(|u| RelayUrl::from_str(u).ok())
            .map(Introductions::Own)
            .unwrap_or(Introductions::Off)
    }

    /// Reads `off`, `n0` or a relay address (`https://...`).
    pub fn parse(s: &str) -> Result<Self, String> {
        let t = s.trim();
        match t.to_ascii_lowercase().as_str() {
            "off" | "none" | "no" | "never" => Ok(Introductions::Off),
            "n0" | "public" | "default" if !N0_ALLOWED => Err(N0_REFUSED.to_string()),
            "n0" | "public" | "default" => Ok(Introductions::N0Public),
            lower if lower.starts_with("https://") || lower.starts_with("http://") => {
                RelayUrl::from_str(t)
                    .map(Introductions::Own)
                    .map_err(|e| format!("{t:?} is not a valid server address: {e}"))
            }
            _ => Err(format!(
                "{t:?} is not an introductions setting. Use off (no server at all), n0 (the free \
                 public servers, introductions only) or the https:// address of a relay you run."
            )),
        }
    }

    /// The word kept in the settings file.
    pub fn setting(&self) -> String {
        match self {
            Introductions::Off => "off".into(),
            Introductions::N0Public => "n0".into(),
            Introductions::Own(url) => url.to_string(),
        }
    }

    /// One word for the `RESULT` line: `none`, `n0` or `own`.
    pub fn tag(&self) -> &'static str {
        match self {
            Introductions::Off => "none",
            Introductions::N0Public => "n0",
            Introductions::Own(_) => "own",
        }
    }

    pub fn is_on(&self) -> bool {
        !matches!(self, Introductions::Off)
    }

    /// The relay servers the endpoint may connect to.
    pub fn relay_mode(&self) -> RelayMode {
        match self {
            Introductions::Off => RelayMode::Disabled,
            // n0's production relays, never the staging ones.
            Introductions::N0Public => n0_relay_mode(),
            Introductions::Own(url) => RelayMode::custom([url.clone()]),
        }
    }

    /// The servers in force, for people: every relay address, and the lookup.
    pub fn servers(&self) -> String {
        match self {
            Introductions::Off => "none".into(),
            Introductions::N0Public => {
                let list = n0_relay_urls();
                format!(
                    "n0 public relays {} (each computer uses its nearest) and lookup {N0_LOOKUP}",
                    list.join(", ")
                )
            }
            Introductions::Own(url) => format!("{} (your own)", short_url(url)),
        }
    }

    /// The server addresses in force, one per entry (the local API's status).
    pub fn server_urls(&self) -> Vec<String> {
        match self {
            Introductions::Off => Vec::new(),
            Introductions::N0Public if !N0_ALLOWED => Vec::new(),
            Introductions::N0Public => {
                let mut v = n0_relay_urls();
                v.push(N0_LOOKUP.to_string());
                v
            }
            Introductions::Own(url) => vec![short_url(url)],
        }
    }

    /// The one line every run prints, so it is always clear what is contacted.
    /// `data_through_relay` is true only when "Direct only" is off and the
    /// server is the owner's own (the only case where data may go through it).
    pub fn banner(&self, data_through_relay: bool) -> String {
        match self {
            Introductions::Off => "Introductions server: none (no server at all is contacted; the \
                                   other computer needs this computer's ticket)."
                .into(),
            Introductions::Own(_) if data_through_relay => format!(
                "Introductions server: {} (\"Direct only\" is OFF: if no direct path opens, test \
                 data goes through it, end-to-end encrypted and flagged RELAYED).",
                self.servers()
            ),
            _ => format!(
                "Introductions server: {} (connection hints only; no job data passes through it).",
                self.servers()
            ),
        }
    }
}

/// `https://euc1-1.relay.n0.iroh.link` for `https://euc1-1.relay.n0.iroh.link./`:
/// without the trailing root dot and slash that Iroh keeps.
fn short_url(url: &RelayUrl) -> String {
    let s = url.to_string();
    let s = s.trim_end_matches('/');
    s.trim_end_matches('.').to_string()
}

impl fmt::Display for Introductions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.setting())
    }
}

#[derive(Serialize, Deserialize)]
struct StoredSettings {
    format: u32,
    introductions: String,
}

/// The introductions setting saved at `path`, or `None` if there is no file.
pub fn load(path: &Path) -> anyhow::Result<Option<Introductions>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let damaged = |why: String| {
        anyhow::anyhow!(
            "The settings file {} is damaged ({why}). Remove it, or set it again with \
             `evani-link settings introductions n0` (or off, or your server's address).",
            path.display()
        )
    };
    let stored: StoredSettings = serde_json::from_str(&text).map_err(|e| damaged(e.to_string()))?;
    if stored.format != FORMAT {
        return Err(damaged(format!(
            "format {} is not known to this version",
            stored.format
        )));
    }
    Introductions::parse(&stored.introductions)
        .map(Some)
        .map_err(damaged)
}

/// Saves the introductions setting at `path` (temporary file, then renamed).
pub fn save(path: &Path, intro: &Introductions) -> anyhow::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("cannot create the folder {}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(&StoredSettings {
        format: FORMAT,
        introductions: intro.setting(),
    })? + "\n";
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("cannot replace {}", path.display()))?;
    Ok(())
}

/// Where the setting in force came from, for the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Flag,
    Env,
    File,
    Default,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Source::Flag => "--introductions",
            Source::Env => INTRODUCTIONS_ENV,
            Source::File => "settings file",
            Source::Default => "built-in default",
        })
    }
}

/// The setting in force: `flag`, else the environment variable, else the
/// settings file at `settings_file`, else [`Introductions::program_default`].
pub fn resolve(
    flag: Option<&Introductions>,
    settings_file: &Path,
) -> anyhow::Result<(Introductions, Source)> {
    if let Some(i) = flag {
        return Ok((i.clone(), Source::Flag));
    }
    if let Some(v) = std::env::var_os(INTRODUCTIONS_ENV).filter(|v| !v.is_empty()) {
        let v = v.to_string_lossy();
        let i =
            Introductions::parse(&v).map_err(|m| anyhow::anyhow!("{INTRODUCTIONS_ENV}: {m}"))?;
        return Ok((i, Source::Env));
    }
    if let Some(i) = load(settings_file)? {
        return Ok((i, Source::File));
    }
    Ok((Introductions::program_default(), Source::Default))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Uses the n0 setting, which only test builds have.
    #[cfg(not(feature = "release-hints"))]
    #[test]
    fn parses_the_three_settings() {
        assert_eq!(Introductions::parse(" OFF ").unwrap(), Introductions::Off);
        assert_eq!(Introductions::parse("none").unwrap(), Introductions::Off);
        assert_eq!(Introductions::parse("n0").unwrap(), Introductions::N0Public);
        let own = Introductions::parse("https://relay.example.org").unwrap();
        assert!(
            matches!(&own, Introductions::Own(u) if u.to_string().starts_with("https://relay.example.org"))
        );
        assert_eq!(own.tag(), "own");
        assert!(Introductions::parse("relay.example.org").is_err());
        assert!(Introductions::parse("https://").is_err());
        // The word in the file reads back as the same setting.
        for i in [Introductions::Off, Introductions::N0Public, own] {
            assert_eq!(Introductions::parse(&i.setting()).unwrap(), i);
        }
    }

    // Uses the n0 setting, which only test builds have.
    #[cfg(not(feature = "release-hints"))]
    #[test]
    fn banner_always_names_the_server_and_says_no_job_data() {
        let n0 = Introductions::N0Public.banner(false);
        assert!(
            n0.starts_with("Introductions server: n0 public relays https://"),
            "{n0}"
        );
        assert!(
            n0.contains("https://euc1-1.relay.n0.iroh.link,")
                || n0.contains("https://euc1-1.relay.n0.iroh.link "),
            "{n0}"
        );
        assert!(n0.contains(N0_LOOKUP), "{n0}");
        assert!(!n0.contains("./"), "{n0}");
        assert!(
            n0.contains("(connection hints only; no job data passes through it)"),
            "{n0}"
        );
        // Public servers never carry data, even if "Direct only" were off.
        assert!(
            Introductions::N0Public
                .banner(true)
                .contains("no job data passes through it")
        );
        let own = Introductions::parse("https://relay.example.org").unwrap();
        assert!(
            own.banner(false)
                .contains("(your own) (connection hints only;")
        );
        assert!(own.banner(true).contains("\"Direct only\" is OFF"));
        assert!(
            Introductions::Off
                .banner(false)
                .starts_with("Introductions server: none")
        );
        assert!(matches!(
            Introductions::Off.relay_mode(),
            RelayMode::Disabled
        ));
    }

    // Uses the n0 setting, which only test builds have.
    #[cfg(not(feature = "release-hints"))]
    #[test]
    fn settings_file_round_trip_and_damage() {
        let dir = std::env::var_os("EVANI_LINK_TEST_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp"))
            .join("unit-intro");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(SETTINGS_FILE);
        assert_eq!(load(&path).unwrap(), None);
        let (i, src) = resolve(Some(&Introductions::Off), &path).unwrap();
        assert_eq!((i, src), (Introductions::Off, Source::Flag));
        save(&path, &Introductions::N0Public).unwrap();
        assert_eq!(load(&path).unwrap(), Some(Introductions::N0Public));
        save(&path, &Introductions::Off).unwrap();
        assert_eq!(load(&path).unwrap(), Some(Introductions::Off));
        std::fs::write(&path, "{\"format\":1,\"introductions\":\"carrier pigeon\"}").unwrap();
        let err = load(&path).unwrap_err().to_string();
        assert!(err.contains("is damaged"), "{err}");
    }

    /// BUILD-PLAN M11a check 1, on the compiled settings of a release build
    /// (`cargo test -p link-core --features release-hints`).
    #[cfg(feature = "release-hints")]
    #[test]
    fn release_builds_know_no_n0_servers() {
        const { assert!(!N0_ALLOWED) };
        assert_ne!(Introductions::program_default(), Introductions::N0Public);
        for word in ["n0", "public", "default", "N0"] {
            assert_eq!(Introductions::parse(word), Err(N0_REFUSED.to_string()));
        }
        assert!(matches!(
            Introductions::N0Public.relay_mode(),
            RelayMode::Disabled
        ));
        assert!(Introductions::N0Public.server_urls().is_empty());
        // The vendored Iroh patch (vendor/iroh/EVANI-PATCH.md): n0's built-in relay
        // maps are not linked, so even Iroh's own defaults resolve to nothing.
        assert!(RelayMode::Default.relay_map().is_empty());
        assert!(RelayMode::Staging.relay_map().is_empty());
        assert!(!N0_LOOKUP.contains("iroh.link"));
        for u in OWN_SERVERS {
            assert!(!u.contains("iroh.link"), "{u}");
        }
    }

    /// Test builds keep n0 for introductions only (the owner's choice for T1).
    #[cfg(not(feature = "release-hints"))]
    #[test]
    fn test_builds_default_to_n0_for_introductions() {
        const { assert!(N0_ALLOWED) };
        assert_eq!(Introductions::program_default(), Introductions::N0Public);
        assert!(
            Introductions::N0Public
                .server_urls()
                .iter()
                .any(|u| u.contains("iroh.link"))
        );
    }
}
