//! `evani-link-access`: the access check of Evani.Link's own introductions server
//! (BUILD-PLAN M11a; SPEC 6.2 "Signalling: hints only", SPEC 7.4 "Record keeping
//! and privacy").
//!
//! The introductions server is a stock `iroh-relay` 1.4.1, configured by
//! `link/hints/relay.toml` with `access.http.url` pointing here. For every computer
//! that connects, the relay POSTs its device key in `X-Iroh-Endpoint-Id` and lets it
//! in only if this service answers status 200 with the body `true`
//! ([`server`] has the full table). Which computers get `true` is the [`rule::Rule`]:
//! everyone (tests only), an allow file of preview computers, or the Evani account
//! service (a stub until BUILD-PLAN D8).
//!
//! The service stores nothing on disk, keeps only counters and a short in-memory
//! cache ([`cache`]), and never logs a device key at info level.
//!
//! Library use (tests, or embedding):
//!
//! ```no_run
//! # async fn demo() -> Result<(), link_access::StartError> {
//! let server = link_access::AccessServer::start(&link_access::Config::everyone_on_loopback()).await?;
//! println!("point the relay at {}", server.check_url());
//! let counts = server.shutdown().await;
//! println!("{} let in, {} turned away", counts.allowed, counts.denied);
//! # Ok(()) }
//! ```

pub mod allow_file;
pub mod cache;
pub mod config;
pub mod key;
pub mod rule;
pub mod server;

pub use config::{Command, Config, ConfigError, ModeConfig, parse_args};
pub use key::DeviceKey;
pub use rule::{Decision, DenyReason, Rule};
pub use server::{AccessServer, AccessService, CHECK_PATH, HEALTH_PATH, StartError, StatsSnapshot};

/// What iroh 1.4.1 reports on the client side when this service (through the relay)
/// turns a computer away: `RelayStatus::auth_denied_reason()` returns this text,
/// because iroh-relay's HTTP callout denies without a reason of its own and the relay
/// fills in this default (iroh-relay `src/protos/handshake.rs`, `deny`). Measured in
/// `tests/relay_loopback.rs`. `link-core` should match on "a denial reason is
/// present", not on this text, and show [`TURNED_AWAY_MESSAGE`].
pub const RELAY_DENIAL_REASON: &str = "not authorized";

/// The sentence the app shows when the introductions server turns this computer
/// away (BUILD-PLAN M11a check 3).
pub const TURNED_AWAY_MESSAGE: &str = "The introductions server turned this computer away";
