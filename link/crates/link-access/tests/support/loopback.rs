//! Loopback relay helpers for the `relay-test` feature (BUILD-PLAN M11a checks 2-4).
//!
//! Everything binds 127.0.0.1. Test files go under `.evani/tmp/link-access/` in the
//! repository and are deleted when the test ends (BUILD-PLAN 1 rule 6).

#![allow(dead_code)]

use std::{
    net::{SocketAddr, TcpListener, UdpSocket},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use iroh::{
    Endpoint, RelayMap, RelayMode, RelayUrl, SecretKey, endpoint::presets, tls::CaTlsConfig,
};
use iroh_relay::server::{
    self as relay, Access, AccessControl, CertConfig, ClientRateLimit, ClientRequest, QuicConfig,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

use crate::relay_toml::{self, AccessToml, CertModeToml, IROH_RELAY_1_4_1_QUIC_PORT, RelayToml};

/// QUIC application name used only by these tests.
pub const TEST_ALPN: &[u8] = b"evani-link-access-test/0";

/// A temporary folder under `<repo>/.evani/tmp/link-access/`, removed on drop.
pub fn test_dir(name: &str) -> tempfile::TempDir {
    let base = std::env::var_os("EVANI_LINK_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-access")
        });
    std::fs::create_dir_all(&base).expect("create the test folder");
    tempfile::Builder::new()
        .prefix(&format!("{name}-"))
        .tempdir_in(base)
        .expect("create a temporary folder")
}

/// A self-signed certificate for localhost / 127.0.0.1 / ::1, written where
/// relay.test.toml expects it (`test-cert/relay.crt`, `test-cert/relay.key`,
/// relative to the folder the relay starts in).
pub fn write_test_cert(dir: &Path) -> CertificateDer<'static> {
    let cert = rcgen::generate_simple_self_signed(vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ])
    .expect("generate a test certificate");
    let cert_dir = dir.join("test-cert");
    std::fs::create_dir_all(&cert_dir).unwrap();
    std::fs::write(cert_dir.join("relay.crt"), cert.cert.pem()).unwrap();
    std::fs::write(cert_dir.join("relay.key"), cert.signing_key.serialize_pem()).unwrap();
    cert.cert.der().clone()
}

/// Ports for one relay.
#[derive(Debug, Clone, Copy)]
pub struct Ports {
    pub http: u16,
    pub https: u16,
    pub quic: u16,
    pub metrics: u16,
}

impl Ports {
    /// Port 0 everywhere: the in-process server picks free ports.
    pub fn any() -> Self {
        Ports {
            http: 0,
            https: 0,
            quic: 0,
            metrics: 0,
        }
    }

    /// Free ports right now (for the separate relay process, which must be told).
    pub fn free() -> Self {
        let tcp = || {
            TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port()
        };
        let udp = UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Ports {
            http: tcp(),
            https: tcp(),
            quic: udp,
            metrics: tcp(),
        }
    }
}

/// relay.test.toml exactly as written, except the five values a test must change:
/// the four ports and the access-check URL. Optionally a different token bucket.
pub fn test_config_table(
    ports: Ports,
    access_url: &str,
    bucket: Option<(u32, u32)>,
) -> toml::Table {
    let mut t = relay_toml::load_table("relay.test.toml");
    let addr = |p: u16| toml::Value::String(format!("127.0.0.1:{p}"));
    relay_toml::set(&mut t, "http_bind_addr", addr(ports.http));
    relay_toml::set(&mut t, "metrics_bind_addr", addr(ports.metrics));
    relay_toml::set(&mut t, "tls.https_bind_addr", addr(ports.https));
    relay_toml::set(&mut t, "tls.quic_bind_addr", addr(ports.quic));
    relay_toml::set(
        &mut t,
        "access.http.url",
        toml::Value::String(access_url.to_string()),
    );
    if let Some((rate, burst)) = bucket {
        relay_toml::set(
            &mut t,
            "limits.client.rx.bytes_per_second",
            toml::Value::Integer(rate.into()),
        );
        relay_toml::set(
            &mut t,
            "limits.client.rx.max_burst_bytes",
            toml::Value::Integer(burst.into()),
        );
    }
    t
}

/// Strictly parses a (changed) table.
pub fn parse(table: &toml::Table) -> RelayToml {
    let text = toml::to_string(table).unwrap();
    toml::from_str(&text).expect("the changed relay.test.toml still matches iroh-relay 1.4.1")
}

/// Starts an iroh-relay 1.4.1 server in this process, configured from `cfg` the way
/// iroh-relay's own `main.rs` (`build_relay_config`) turns its TOML into a
/// `ServerConfig`. Relative certificate paths are taken from `cwd`. The metrics HTTP
/// server is not started; tests read [`relay::Server::metrics`] directly.
pub async fn spawn_relay(cfg: &RelayToml, cwd: &Path) -> relay::Server {
    let tls = cfg.tls.as_ref().expect("relay.test.toml has [tls]");
    assert_eq!(
        tls.cert_mode,
        CertModeToml::Manual,
        "loopback tests use the self-signed certificate"
    );
    let cert_path = cwd.join(tls.manual_cert_path.as_ref().expect("manual_cert_path"));
    let key_path = cwd.join(tls.manual_key_path.as_ref().expect("manual_key_path"));
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&cert_path)
        .expect("read the test certificate")
        .collect::<Result<_, _>>()
        .expect("parse the test certificate");
    let key = PrivateKeyDer::from_pem_file(&key_path).expect("read the test key");
    let server_config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("TLS versions")
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .expect("TLS config");

    let http = cfg.http_bind_addr.expect("http_bind_addr");
    let https = tls
        .https_bind_addr
        .unwrap_or_else(|| SocketAddr::new(http.ip(), 443));
    let quic = tls
        .quic_bind_addr
        .unwrap_or_else(|| SocketAddr::new(https.ip(), IROH_RELAY_1_4_1_QUIC_PORT));

    let mut limits = relay::Limits::default();
    if let Some(l) = &cfg.limits {
        limits.accept_conn_limit = l.accept_conn_limit;
        limits.accept_conn_burst = l.accept_conn_burst;
    }
    if let Some((bps, burst)) = cfg.client_rx() {
        let mut rx = ClientRateLimit::new(NonZeroU32::new(bps).expect("non-zero rate"));
        rx.max_burst_bytes = burst.map(|b| NonZeroU32::new(b).expect("non-zero burst"));
        limits.client_rx = Some(rx);
    }

    let mut relay_cfg = relay::RelayConfig::new(http);
    relay_cfg.tls = Some(relay::TlsConfig::new(
        https,
        CertConfig::Manual { server_config },
    ));
    relay_cfg.limits = limits;
    relay_cfg.key_cache_capacity = cfg.key_cache_capacity;
    relay_cfg.access = match &cfg.access {
        AccessToml::Http(h) => Arc::new(HttpCallout {
            url: h.url.clone(),
            bearer_token: h.bearer_token.clone(),
        }),
        other => panic!("relay.test.toml must use the HTTP access callout, not {other:?}"),
    };
    assert!(cfg.enable_relay);

    let mut server = relay::ServerConfig::default();
    server.relay = Some(relay_cfg);
    server.quic = cfg
        .enable_quic_addr_discovery
        .then(|| QuicConfig::new(quic));
    server.metrics_addr = None;
    relay::Server::spawn(server).await.expect("start the relay")
}

/// The relay's HTTP access callout, as iroh-relay 1.4.1's `main.rs` does it
/// (`HttpAccess`, `http_access_check_inner`): POST with `X-Iroh-Endpoint-Id` (and the
/// deprecated `X-Iroh-NodeId`), optional bearer token; allowed only on 200 + `true`.
/// That code is private to the relay binary, so the in-process tests repeat it here;
/// `tests/relay_binary.rs` checks the binary's own copy.
#[derive(Debug)]
pub struct HttpCallout {
    pub url: String,
    pub bearer_token: Option<String>,
}

impl AccessControl for HttpCallout {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        match http_check(
            &self.url,
            &request.endpoint_id().to_string(),
            self.bearer_token.as_deref(),
        )
        .await
        {
            Ok(true) => Access::Allow,
            _ => Access::Deny { reason: None },
        }
    }
}

/// One POST to `http://host:port/path`; true only for 200 with body `true`.
pub async fn http_check(url: &str, key_hex: &str, bearer: Option<&str>) -> Result<bool, String> {
    let rest = url.strip_prefix("http://").ok_or("only http:// in tests")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let addr: SocketAddr = authority.parse().map_err(|e| format!("{e}"))?;
    let stream = tokio::net::TcpStream::connect(addr)
        .await
        .map_err(|e| e.to_string())?;
    let (mut sender, conn) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
            .await
            .map_err(|e| e.to_string())?;
    tokio::spawn(conn);
    let mut req = hyper::Request::post(path)
        .header(hyper::header::HOST, authority)
        .header("X-Iroh-Endpoint-Id", key_hex)
        .header("X-Iroh-NodeId", key_hex);
    if let Some(t) = bearer {
        req = req.header(hyper::header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let req = req.body(Empty::<Bytes>::new()).map_err(|e| e.to_string())?;
    let res = sender.send_request(req).await.map_err(|e| e.to_string())?;
    let ok = res.status() == hyper::StatusCode::OK;
    let body = res
        .into_body()
        .collect()
        .await
        .map_err(|e| e.to_string())?
        .to_bytes();
    Ok(ok && &body[..] == b"true")
}

/// The relay's https URL (by IP: the test certificate names 127.0.0.1).
pub fn relay_url(server: &relay::Server) -> RelayUrl {
    format!("https://{}", server.https_addr().expect("https"))
        .parse()
        .expect("relay url")
}

/// A relay map with our one relay, and its QUIC address-discovery port.
pub fn relay_map(url: &RelayUrl, quic_port: Option<u16>) -> RelayMap {
    iroh::RelayConfig::new(url.clone(), quic_port.map(iroh_relay::RelayQuicConfig::new)).into()
}

/// An endpoint with no IP transports at all: the relay is its only way out, so two
/// of these can only reach each other through it (as in the spike's
/// tests/relay_flag.rs). No n0 relays, no address lookup (preset `Minimal`).
pub async fn relay_only_endpoint(
    secret: SecretKey,
    map: RelayMap,
    cert: &CertificateDer<'static>,
) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(secret)
        .relay_mode(RelayMode::Custom(map))
        .ca_tls_config(CaTlsConfig::custom_roots([cert.clone()]))
        .clear_ip_transports()
        .alpns(vec![TEST_ALPN.to_vec()])
        .bind()
        .await
        .expect("bind a relay-only endpoint")
}

/// A rustls client config trusting only the test certificate (raw relay clients).
pub fn client_tls(cert: &CertificateDer<'static>) -> rustls::ClientConfig {
    CaTlsConfig::custom_roots([cert.clone()])
        .client_config(iroh_relay::tls::default_provider())
        .expect("client TLS config")
}

/// Relay byte counters at one moment (iroh-relay `Metrics`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    /// Datagram payload bytes received from clients.
    pub bytes_recv: u64,
    /// Datagram payload bytes sent to clients.
    pub bytes_sent: u64,
    /// Bytes read from client connections while they were being throttled.
    pub bytes_rx_ratelimited: u64,
    /// Client connections that were throttled at least once.
    pub conns_rx_ratelimited: u64,
    /// Accepted client connections.
    pub accepts: u64,
}

impl Counters {
    pub fn read(server: &relay::Server) -> Self {
        let m = &server.metrics().server;
        Counters {
            bytes_recv: m.bytes_recv.get(),
            bytes_sent: m.bytes_sent.get(),
            bytes_rx_ratelimited: m.bytes_rx_ratelimited_total.get(),
            conns_rx_ratelimited: m.conns_rx_ratelimited_total.get(),
            accepts: m.accepts.get(),
        }
    }

    pub fn since(self, before: Counters) -> Counters {
        Counters {
            bytes_recv: self.bytes_recv - before.bytes_recv,
            bytes_sent: self.bytes_sent - before.bytes_sent,
            bytes_rx_ratelimited: self.bytes_rx_ratelimited - before.bytes_rx_ratelimited,
            conns_rx_ratelimited: self.conns_rx_ratelimited - before.conns_rx_ratelimited,
            accepts: self.accepts - before.accepts,
        }
    }
}

/// Waits up to `limit` for `f` to become true, checking every 50 ms.
pub async fn wait_until(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let start = tokio::time::Instant::now();
    while start.elapsed() < limit {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    f()
}
