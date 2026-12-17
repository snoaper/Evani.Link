//! Shared helpers for the loopback tests of BUILD-PLAN M6: two real Iroh endpoints
//! on 127.0.0.1 (the spike's test style: the Minimal preset, no relay, no port
//! mapping, bound to 127.0.0.1:0, dialled by address), a test ALPN, test data and
//! test folders under the project's `.evani/tmp/link-transfer`.

#![allow(dead_code)]

use std::{
    fs::File,
    io::{BufWriter, Read, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, RelayMode, SecretKey,
    endpoint::{Connection, IdleTimeout, PortmapperConfig, QuicTransportConfig, presets},
};
use link_transfer::{
    FolderPolicy, HubConfig, Peer, TransferHub, courtesy::NeverMetered, names::NameRules,
    serve_incoming,
};

/// The test's own protocol name, so these endpoints never talk to a real link.
pub const ALPN: &[u8] = b"evani-link-transfer-test/1";

/// `.evani/tmp/link-transfer` in the project (or `$EVANI_LINK_TEST_DIR`).
pub fn test_root() -> PathBuf {
    std::env::var_os("EVANI_LINK_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-transfer")
        })
}

/// An empty folder for one test.
pub fn fresh_dir(name: &str) -> PathBuf {
    let d = test_root().join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("create the test folder");
    d
}

/// Removes a test's folder at the end.
pub fn remove_dir(d: &Path) {
    let _ = std::fs::remove_dir_all(d);
}

/// An endpoint on 127.0.0.1 with a short idle timeout, so a killed peer is noticed
/// within seconds.
pub async fn endpoint(secret: Option<SecretKey>) -> Endpoint {
    endpoint_with_idle(secret, Duration::from_secs(8)).await
}

/// As [`endpoint`], with a chosen idle timeout (keep-alives at a quarter of it).
pub async fn endpoint_with_idle(secret: Option<SecretKey>, idle: Duration) -> Endpoint {
    let transport = QuicTransportConfig::builder()
        .max_idle_timeout(Some(IdleTimeout::try_from(idle).expect("idle timeout")))
        .keep_alive_interval(idle / 4)
        .default_path_keep_alive_interval(idle / 4)
        .build();
    let mut b = Endpoint::builder(presets::Minimal)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .portmapper_config(PortmapperConfig::Disabled)
        .transport_config(transport)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0".parse::<SocketAddr>().expect("address"))
        .expect("bind address");
    if let Some(k) = secret {
        b = b.secret_key(k);
    }
    b.bind().await.expect("bind the endpoint")
}

/// The address to dial an endpoint on this computer.
pub fn addr_of(ep: &Endpoint) -> EndpointAddr {
    let mut a = EndpointAddr::new(ep.id());
    for s in ep.bound_sockets() {
        a = a.with_ip_addr(s);
    }
    a
}

/// A hub with test settings: never metered, a small headroom, folders under `dir`.
pub fn hub_config(name: &str, dir: &Path) -> HubConfig {
    let mut cfg = HubConfig::new(
        name,
        dir.join("staging"),
        Arc::new(FolderPolicy {
            root: dir.join("dest"),
            allowed_bytes: None,
        }),
    );
    cfg.metered = Arc::new(NeverMetered);
    cfg.headroom_bytes = 64 * 1024 * 1024;
    cfg.name_rules = NameRules::for_this_computer();
    cfg
}

/// Two endpoints, one link between them, a hub on each side, and the receiving
/// side's accept loop running.
pub struct Pair {
    pub a: Endpoint,
    pub b: Endpoint,
    /// A's end of the link (A dialled B).
    pub conn_a: Connection,
    /// B's end of the link.
    pub conn_b: Connection,
    pub hub_a: TransferHub,
    pub hub_b: TransferHub,
    /// B as A sees it.
    pub peer_b: Peer,
    /// A as B sees it.
    pub peer_a: Peer,
}

impl Pair {
    pub async fn new(dir: &Path, cfg_a: HubConfig, cfg_b: HubConfig) -> Pair {
        Self::with_accept(dir, cfg_a, cfg_b, true).await
    }

    /// `serve`: run [`serve_incoming`] on B (false when the test runs its own loop).
    pub async fn with_accept(_dir: &Path, cfg_a: HubConfig, cfg_b: HubConfig, serve: bool) -> Pair {
        let a = endpoint(None).await;
        let b = endpoint(None).await;
        let b2 = b.clone();
        let accept = tokio::spawn(async move {
            let incoming = b2.accept().await.expect("an incoming connection");
            incoming.await.expect("the connection completes")
        });
        let conn_a = a.connect(addr_of(&b), ALPN).await.expect("connect");
        let conn_b = accept.await.expect("accept task");
        let hub_a = TransferHub::new(cfg_a).expect("hub A");
        let hub_b = TransferHub::new(cfg_b).expect("hub B");
        let peer_b = Peer::new(b.id(), "Laptop B");
        let peer_a = Peer::new(a.id(), "Laptop A");
        if serve {
            tokio::spawn(serve_incoming(
                conn_b.clone(),
                hub_b.clone(),
                peer_a.clone(),
            ));
            tokio::spawn(serve_incoming(
                conn_a.clone(),
                hub_a.clone(),
                peer_b.clone(),
            ));
        }
        Pair {
            a,
            b,
            conn_a,
            conn_b,
            hub_a,
            hub_b,
            peer_b,
            peer_a,
        }
    }

    pub async fn close(self) {
        self.conn_a.close(0u32.into(), b"done");
        self.a.close().await;
        self.b.close().await;
    }
}

/// Writes `size` bytes of repeatable pseudo-random data (BLAKE3 in extendable
/// output mode, as the spike's test data) and returns its hash.
pub fn make_file(path: &Path, size: u64, seed: &str) -> blake3::Hash {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).expect("create folder");
    }
    let mut xof = blake3::Hasher::new_derive_key("evani-link transfer test data")
        .update(seed.as_bytes())
        .finalize_xof();
    let mut out = BufWriter::with_capacity(1 << 20, File::create(path).expect("create file"));
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut left = size;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        xof.fill(&mut buf[..n]);
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n]).expect("write");
        left -= n as u64;
    }
    out.flush().expect("flush");
    hasher.finalize()
}

/// BLAKE3 of a file read back from disk.
pub fn hash_file(path: &Path) -> blake3::Hash {
    let mut f = File::open(path).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    h.finalize()
}

/// Asserts every file under `src` arrived under `dest` byte for byte.
pub fn assert_same_tree(src: &Path, dest: &Path) -> u64 {
    let mut count = 0;
    let mut stack = vec![src.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read folder") {
            let e = e.expect("entry");
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let rel = p.strip_prefix(src).expect("inside");
                let q = dest.join(rel);
                assert!(q.is_file(), "{} did not arrive", rel.display());
                assert_eq!(
                    std::fs::metadata(&p).unwrap().len(),
                    std::fs::metadata(&q).unwrap().len(),
                    "{} has the wrong size",
                    rel.display()
                );
                assert_eq!(hash_file(&p), hash_file(&q), "{} differs", rel.display());
                count += 1;
            }
        }
    }
    count
}

/// Files left in a folder (recursively).
pub fn count_files(d: &Path) -> usize {
    let mut n = 0;
    let mut stack = vec![d.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                n += 1;
            }
        }
    }
    n
}

/// Megabytes per second.
pub fn mb_per_s(bytes: u64, d: Duration) -> f64 {
    bytes as f64 / 1_000_000.0 / d.as_secs_f64().max(1e-9)
}
