//! BUILD-PLAN M11a, `link/hints`: the relay configuration files use only names that
//! iroh-relay 1.4.1 understands, and hold the values the plan asks for.

#[path = "support/relay_toml.rs"]
mod relay_toml;

use std::net::SocketAddr;

use relay_toml::{AccessToml, CertModeToml, IROH_RELAY_1_4_1_QUIC_PORT, load, load_table};

/// The tight per-computer token bucket (BUILD-PLAN M11a: about 1 KB/s, burst about
/// 256 KB; SPEC 6.2 point 3).
const RATE: u32 = 1024;
const BURST: u32 = 256 * 1024;

#[test]
fn production_relay_toml_matches_iroh_relay_1_4_1_and_the_plan() {
    let cfg = load("relay.toml");
    assert!(
        cfg.enable_relay,
        "the relay must stay on: set-up goes through it"
    );
    assert!(
        cfg.enable_quic_addr_discovery,
        "QUIC address discovery must be on"
    );

    let tls = cfg.tls.as_ref().expect("a [tls] section");
    assert_eq!(tls.cert_mode, CertModeToml::LetsEncrypt);
    assert_eq!(
        tls.hostname,
        vec!["RELAY_HOSTNAME".to_string()],
        "placeholder for D2/D5"
    );
    assert_eq!(
        tls.contact.as_deref(),
        Some("RELAY_CONTACT"),
        "placeholder for D2/D5"
    );
    assert!(tls.prod_tls);
    assert!(!tls.dangerous_http_only);
    assert!(
        tls.cert_dir.is_some(),
        "certificates must be cached across restarts"
    );
    let quic = tls.quic_bind_addr.expect("quic_bind_addr written out");
    assert_eq!(
        quic.port(),
        IROH_RELAY_1_4_1_QUIC_PORT,
        "the UDP port from src/defaults.rs"
    );
    assert_eq!(tls.https_bind_addr.map(|a| a.port()), Some(443));
    assert_eq!(cfg.http_bind_addr.map(|a| a.port()), Some(80));

    // Counters on this machine only (iroh-relay's default is [::]:9090, public).
    let metrics = cfg
        .metrics_bind_addr
        .expect("metrics_bind_addr must be set");
    assert!(
        metrics.ip().is_loopback(),
        "metrics must not be public: {metrics}"
    );

    // Access: the HTTP callout to evani-link-access on the same machine, no token in
    // the file (it comes from the environment).
    match &cfg.access {
        AccessToml::Http(h) => {
            assert_eq!(h.url, "http://127.0.0.1:3341/relay-access");
            assert_eq!(
                h.bearer_token, None,
                "the token must not be written in the file"
            );
        }
        other => panic!("access must be the HTTP callout, not {other:?}"),
    }

    assert_eq!(cfg.client_rx(), Some((RATE, Some(BURST))));
    let limits = cfg.limits.as_ref().expect("[limits]");
    assert!(limits.accept_conn_limit.is_some() && limits.accept_conn_burst.is_some());
    assert!(cfg.key_cache_capacity.is_some_and(|c| c <= 1 << 20));
}

#[test]
fn test_relay_toml_is_the_same_but_local() {
    let prod = load("relay.toml");
    let test = load("relay.test.toml");

    let loopback = |a: Option<SocketAddr>, what: &str| {
        let a = a.unwrap_or_else(|| panic!("relay.test.toml must set {what}"));
        assert!(a.ip().is_loopback(), "{what} must be 127.0.0.1, not {a}");
    };
    let tls = test.tls.as_ref().expect("[tls]");
    loopback(test.http_bind_addr, "http_bind_addr");
    loopback(tls.https_bind_addr, "tls.https_bind_addr");
    loopback(tls.quic_bind_addr, "tls.quic_bind_addr");
    loopback(test.metrics_bind_addr, "metrics_bind_addr");
    assert_eq!(
        tls.cert_mode,
        CertModeToml::Manual,
        "a self-signed test certificate"
    );
    assert!(tls.manual_cert_path.is_some() && tls.manual_key_path.is_some());

    // Same safeguards as production.
    assert_eq!(test.enable_relay, prod.enable_relay);
    assert_eq!(
        test.enable_quic_addr_discovery,
        prod.enable_quic_addr_discovery
    );
    assert_eq!(test.client_rx(), prod.client_rx());
    assert_eq!(test.access_url(), prod.access_url());
}

/// The shared box relay.evani.app (RELAY-PLAN.md 5.3, "Trial deployed"): the same safeguards as
/// production, every TCP listener on loopback beside Caddy, Collaborate's iroh-relay (3340) and
/// Evani Remote (8080), QUIC address discovery public on UDP 7842, Caddy's certificate copied in.
#[test]
fn shared_box_relay_toml_is_production_behind_caddy() {
    let prod = load("relay.toml");
    let shared = load("shared/relay.toml");
    let tls = shared.tls.as_ref().expect("[tls]");

    let on_loopback = |a: Option<SocketAddr>, port: u16, what: &str| {
        let a = a.unwrap_or_else(|| panic!("shared/relay.toml must set {what}"));
        assert!(a.ip().is_loopback(), "{what} must be on loopback, not {a}");
        assert_eq!(a.port(), port, "{what}: RELAY-PLAN.md 5.2 ports");
    };
    on_loopback(shared.http_bind_addr, 3350, "http_bind_addr");
    on_loopback(tls.https_bind_addr, 3353, "tls.https_bind_addr");
    on_loopback(shared.metrics_bind_addr, 9092, "metrics_bind_addr");
    let quic = tls.quic_bind_addr.expect("quic_bind_addr");
    assert!(
        quic.ip().is_unspecified(),
        "QUIC address discovery must be public"
    );
    assert_eq!(quic.port(), IROH_RELAY_1_4_1_QUIC_PORT);

    assert_eq!(
        tls.cert_mode,
        CertModeToml::Manual,
        "Caddy's certificate, copied"
    );
    assert_eq!(tls.hostname, vec!["link.evani.app".to_string()]);
    assert!(tls.manual_cert_path.is_some() && tls.manual_key_path.is_some());

    // Same safeguards as production.
    assert_eq!(shared.enable_relay, prod.enable_relay);
    assert_eq!(
        shared.enable_quic_addr_discovery,
        prod.enable_quic_addr_discovery
    );
    assert_eq!(shared.client_rx(), prod.client_rx());
    assert_eq!(shared.access_url(), prod.access_url());
    assert_eq!(shared.key_cache_capacity, prod.key_cache_capacity);
    match &shared.access {
        AccessToml::Http(h) => assert_eq!(h.bearer_token, None, "no token in the file"),
        other => panic!("access must be the HTTP callout, not {other:?}"),
    }
}

#[test]
fn a_misspelt_key_is_caught() {
    // The guard this file relies on: the strict copy refuses unknown keys, which
    // iroh-relay itself would ignore.
    let mut table = load_table("relay.toml");
    let limits = table
        .get_mut("limits")
        .and_then(toml::Value::as_table_mut)
        .expect("[limits]");
    let client = limits.remove("client").expect("[limits.client]");
    limits.insert("clients".into(), client);
    let text = toml::to_string(&table).unwrap();
    let err = toml::from_str::<relay_toml::RelayToml>(&text).unwrap_err();
    assert!(err.to_string().contains("clients"), "{err}");
}
