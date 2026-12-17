//! Library-level checks of the pin gate and of pairing, on 127.0.0.1.
//!
//! * A stranger that speaks the link protocol itself (as a modified program
//!   could) is cut off right after the encrypted handshake: it receives not
//!   one byte, and the listener reads nothing from it.
//! * Pairing compares versions first; with different versions both sides
//!   refuse and neither pins anything.

use std::{path::PathBuf, time::Duration};

use iroh::{
    SecretKey,
    endpoint::{ConnectError, ConnectionError, VarInt},
};
use link_core::diag::{
    ALPN, APP_VERSION, close_code,
    code::PairCode,
    link::{self, Options},
    pairing,
    path::Refusal,
    trust::{TrustedDevice, fingerprint},
    wire::{Hello, Msg, write_msg},
};

fn test_dir(name: &str) -> PathBuf {
    let base = std::env::var_os("EVANI_LINK_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")));
    let dir = base.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn local(name: &str) -> Options {
    Options {
        device_name: name.into(),
        bind: Some("127.0.0.1:0".parse().unwrap()),
        portmap: false,
        direct_wait: Duration::from_secs(5),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_is_cut_off_before_any_message() {
    let dir = test_dir("stranger-lib");
    let out_dir = dir.join("received");
    // The listener is paired with someone, just not with the stranger.
    let mut lo = local("Listener");
    lo.trusted.pin(TrustedDevice {
        key: SecretKey::from_bytes(&[8u8; 32]).public(),
        name: "Paired one".into(),
        os: "windows".into(),
        arch: "x86_64".into(),
        paired_at: 0,
    });
    let l_ep = link::bind(&lo).await.unwrap();
    let addr = link::local_addr(&l_ep, false, Duration::from_secs(5)).await;
    let s_ep = link::bind(&local("Stranger")).await.unwrap();
    let stranger_id = s_ep.id();

    let stranger = async {
        let conn = match s_ep.connect(addr, ALPN).await {
            Ok(c) => c,
            // Cut off while the handshake was still finishing.
            Err(ConnectError::Connection { source, .. }) => return (0usize, source),
            Err(e) => panic!("stranger could not connect at all: {e:#}"),
        };
        let mut got = 0usize;
        if let Ok((mut send, mut recv)) = conn.open_bi().await {
            let hello = Msg::Hello(Hello::local(APP_VERSION, "Stranger"));
            let _ = write_msg(&mut send, &hello).await;
            let mut buf = [0u8; 64];
            if let Ok(Some(n)) = recv.read(&mut buf).await {
                got += n;
            }
        }
        (got, conn.closed().await)
    };
    let (lr, (got, reason)) =
        tokio::join!(link::accept_and_receive(&l_ep, &lo, &out_dir), stranger);

    let err = lr.expect_err("the listener must refuse the stranger");
    let refusal = err.downcast_ref::<Refusal>().expect("a plain refusal");
    assert!(matches!(refusal, Refusal::NotPaired(_)), "{refusal}");
    assert_eq!(refusal.exit_code(), close_code::NOT_PAIRED);
    let msg = refusal.to_string();
    assert!(msg.contains(&fingerprint(&stranger_id)), "{msg}");
    assert!(
        msg.contains("nothing was sent to it and nothing it sent was read"),
        "{msg}"
    );

    // The stranger got not one byte, and the close code says why.
    assert_eq!(got, 0);
    match reason {
        ConnectionError::ApplicationClosed(c) => {
            assert_eq!(c.error_code, VarInt::from_u32(close_code::NOT_PAIRED));
            assert_eq!(&c.reason[..], b"not_paired");
        }
        other => panic!("unexpected close: {other:?}"),
    }
    assert!(!out_dir.exists());
    l_ep.close().await;
    s_ep.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_checks_versions_first_and_pins_nothing() {
    let dir = test_dir("pair-version-lib");
    let (a_file, b_file) = (dir.join("a.json"), dir.join("b.json"));
    let mut ao = local("Omen");
    ao.app_version = "2.1.0".into();
    let mut bo = local("Desk PC");
    bo.app_version = "2.0.0".into();
    let a_ep = link::bind_for(&ao, pairing::PAIR_ALPN).await.unwrap();
    let b_ep = link::bind_for(&bo, pairing::PAIR_ALPN).await.unwrap();
    let addr = link::local_addr(&a_ep, false, Duration::from_secs(5)).await;
    let code = PairCode::generate().unwrap();

    let (ar, br) = tokio::join!(
        pairing::offer(&a_ep, &ao, &code, Duration::from_secs(60), &a_file),
        pairing::join(&b_ep, addr, &bo, &code, &b_file),
    );
    for (who, r) in [("shows", ar), ("joins", br)] {
        let e = r.expect_err(who);
        let refusal = e
            .downcast_ref::<Refusal>()
            .unwrap_or_else(|| panic!("{who}: {e:#}"));
        assert!(
            matches!(refusal, Refusal::VersionMismatch(_)),
            "{who}: {refusal}"
        );
        let text = refusal.to_string();
        assert!(
            text.contains("2.0.0") && text.contains("2.1.0"),
            "{who}: {text}"
        );
        assert!(text.contains("Nothing was paired."), "{who}: {text}");
    }
    assert!(!a_file.exists() && !b_file.exists());
    a_ep.close().await;
    b_ep.close().await;
}
