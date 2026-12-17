//! A strict copy of iroh-relay 1.4.1's configuration file format, for tests.
//!
//! iroh-relay 1.4.1 reads its TOML into `struct Config` in its `src/main.rs`
//! (MIT OR Apache-2.0, n0-computer). That struct has no `deny_unknown_fields`, so a
//! misspelt key in our relay.toml would be silently ignored and, for example, the
//! rate limit would quietly be off. These structs repeat the same field names and
//! defaults, but refuse unknown keys, so `tests/relay_config.rs` catches typos.
//! The field list was copied by hand from the 1.4.1 source in the cargo registry;
//! update it together with the pinned Iroh version (SPEC 1.3).

#![allow(dead_code)]

use std::{net::SocketAddr, path::PathBuf};

use serde::Deserialize;

/// iroh-relay 1.4.1 `src/defaults.rs`: `DEFAULT_RELAY_QUIC_PORT`.
pub const IROH_RELAY_1_4_1_QUIC_PORT: u16 = 7842;

/// `struct Config` in iroh-relay 1.4.1 `src/main.rs`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayToml {
    #[serde(default = "yes")]
    pub enable_relay: bool,
    pub http_bind_addr: Option<SocketAddr>,
    pub tls: Option<TlsToml>,
    #[serde(default)]
    pub enable_quic_addr_discovery: bool,
    pub limits: Option<LimitsToml>,
    #[serde(default = "yes")]
    pub enable_metrics: bool,
    pub metrics_bind_addr: Option<SocketAddr>,
    pub key_cache_capacity: Option<usize>,
    #[serde(default)]
    pub access: AccessToml,
}

fn yes() -> bool {
    true
}

/// `enum AccessConfig` (`#[serde(rename_all = "lowercase")]`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessToml {
    #[default]
    Everyone,
    Allowlist(Vec<String>),
    Denylist(Vec<String>),
    Http(HttpAccessToml),
    #[serde(rename = "shared_token")]
    SharedToken(Vec<String>),
}

/// `struct HttpAccessConfig`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpAccessToml {
    pub url: String,
    pub bearer_token: Option<String>,
}

/// `enum CertMode` (variant names as written: "Manual", "LetsEncrypt", "Reloading").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum CertModeToml {
    Manual,
    LetsEncrypt,
    Reloading,
}

/// `struct TlsConfig`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsToml {
    pub https_bind_addr: Option<SocketAddr>,
    pub quic_bind_addr: Option<SocketAddr>,
    #[serde(default, deserialize_with = "string_or_seq")]
    pub hostname: Vec<String>,
    pub cert_mode: CertModeToml,
    pub cert_dir: Option<PathBuf>,
    pub manual_cert_path: Option<PathBuf>,
    pub manual_key_path: Option<PathBuf>,
    #[serde(default = "yes")]
    pub prod_tls: bool,
    pub contact: Option<String>,
    #[serde(default)]
    pub dangerous_http_only: bool,
}

fn string_or_seq<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::One(s) => vec![s],
        OneOrMany::Many(v) => v,
    })
}

/// `struct Limits`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsToml {
    pub accept_conn_limit: Option<f64>,
    pub accept_conn_burst: Option<usize>,
    pub client: Option<PerClientToml>,
}

/// `struct PerClientRateLimitConfig`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PerClientToml {
    pub rx: Option<RateToml>,
}

/// `struct RateLimitConfig`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateToml {
    pub bytes_per_second: Option<u32>,
    pub max_burst_bytes: Option<u32>,
}

impl RelayToml {
    /// The per-client receive bucket, as (bytes per second, burst bytes).
    pub fn client_rx(&self) -> Option<(u32, Option<u32>)> {
        let rx = self.limits.as_ref()?.client.as_ref()?.rx.as_ref()?;
        Some((rx.bytes_per_second?, rx.max_burst_bytes))
    }

    /// The HTTP access callout URL, if access is an HTTP callout.
    pub fn access_url(&self) -> Option<&str> {
        match &self.access {
            AccessToml::Http(h) => Some(&h.url),
            _ => None,
        }
    }
}

/// The `link/hints` folder.
pub fn hints_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../hints")
}

/// Reads and strictly parses a file from `link/hints`.
pub fn load(name: &str) -> RelayToml {
    let path = hints_dir().join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("could not read {}: {e}", path.display()));
    toml::from_str(&text)
        .unwrap_or_else(|e| panic!("{} does not match iroh-relay 1.4.1: {e}", path.display()))
}

/// Reads `link/hints/<name>` as a generic TOML table, for tests that change a few
/// values (ports, the access URL) and keep the rest exactly as written.
pub fn load_table(name: &str) -> toml::Table {
    let path = hints_dir().join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("could not read {}: {e}", path.display()));
    toml::from_str::<toml::Table>(&text)
        .unwrap_or_else(|e| panic!("{} is not valid TOML: {e}", path.display()))
}

/// Sets `table.a.b.c = value`, creating nothing: the key must already exist, so a
/// test cannot silently add a setting the file does not have.
pub fn set(table: &mut toml::Table, dotted: &str, value: toml::Value) {
    let mut parts: Vec<&str> = dotted.split('.').collect();
    let last = parts.pop().expect("a key");
    let mut cur = table;
    for p in parts {
        cur = cur
            .get_mut(p)
            .and_then(toml::Value::as_table_mut)
            .unwrap_or_else(|| panic!("no table [{p}] for {dotted}"));
    }
    assert!(cur.contains_key(last), "the file has no {dotted}");
    cur.insert(last.to_string(), value);
}
