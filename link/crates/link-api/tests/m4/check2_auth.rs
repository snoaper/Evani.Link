//! Check 2: no token, a wrong token, or a token from another settings folder
//! gets 401 on every route, and the fake core shows nothing changed.

use link_api::fake::fake_device_id;
use link_api::*;

use crate::common::{settings_folder, start};

/// A plausible body for routes that take one, so only the token decides.
fn body_for(spec: &RouteSpec) -> Option<Vec<u8>> {
    let json = match spec.id {
        RouteId::SetOpen => r#"{"open":true}"#,
        RouteId::UpdateSettings => r#"{"direct_only":false}"#,
        RouteId::SetPaused => r#"{"paused":true}"#,
        RouteId::PairingJoin => r#"{"code":"4-amber-kite"}"#,
        RouteId::SendJob => r#"{"job_type":"selftest.hash"}"#,
        _ => return None,
    };
    Some(json.as_bytes().to_vec())
}

fn path_for(spec: &RouteSpec) -> String {
    let id = match spec.id {
        RouteId::RemovePeer | RouteId::UpdatePeer => fake_device_id(0xa1).to_string(),
        RouteId::Job | RouteId::CancelJob | RouteId::RetryJob => {
            JobId::from_bytes(&[0x01; 16]).to_string()
        }
        _ => PairingId::from_bytes(&[0x05; 16]).to_string(),
    };
    spec.path.replace("{id}", &id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check2_no_token_wrong_token_or_another_folders_token_get_401_and_change_nothing() {
    let r = start(FakeCore::demo()).await;
    // A second settings folder with its own token.
    let other = settings_folder();
    let other_token = link_api::token::load_or_create(other.path()).unwrap();
    let ours = link_api::token::read(r.dir.path()).unwrap();
    assert!(!other_token.matches(&ours));

    let before = r.core.snapshot();
    let mutations = r.core.mutations();
    let attempts = [
        ("no token", RawAuth::None),
        ("wrong token", RawAuth::Other(ApiToken::generate().unwrap())),
        ("another folder's token", RawAuth::Other(other_token)),
        (
            "not a bearer token",
            RawAuth::Header(format!("Basic {}", ours.to_hex())),
        ),
        (
            "cut-off token",
            RawAuth::Header(format!("Bearer {}", &ours.to_hex()[..40])),
        ),
    ];
    let mut checked = 0;
    for spec in ROUTES {
        for (what, auth) in &attempts {
            let resp = r
                .client
                .raw(spec.method, &path_for(spec), auth.clone(), body_for(spec))
                .await
                .unwrap();
            assert_eq!(resp.status, 401, "{} with {what}", spec.label());
            let json = resp.json().unwrap();
            assert_eq!(json["error"]["code"], "unauthorized", "{}", spec.label());
            assert!(
                json["error"]["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Nothing was changed"),
                "{json}"
            );
            checked += 1;
        }
    }
    // Unknown paths are refused before routing too: nothing to learn.
    let resp = r
        .client
        .raw("GET", "/v1/secret", RawAuth::None, None)
        .await
        .unwrap();
    assert_eq!(resp.status, 401);

    assert_eq!(
        r.core.mutations(),
        mutations,
        "a refused request changed nothing"
    );
    assert_eq!(
        r.core.snapshot(),
        before,
        "the fake core's state is unchanged"
    );
    assert!(r.server.route_hits().iter().all(|(_, n)| *n == 0));
    eprintln!("check 2: {checked} refused requests, 0 changes");

    // The right token still works.
    r.client.status().await.unwrap();
    r.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_scoped_token_may_use_the_app_routes_only() {
    let r = start(FakeCore::demo()).await;
    let app = link_api::token::read_file(r.dir.path(), link_api::token::APP_TOKEN_FILE).unwrap();
    let main = link_api::token::read(r.dir.path()).unwrap();
    assert!(!app.matches(&main));
    let sync = r.client.clone().with_token(app);
    sync.status().await.unwrap();
    sync.peers().await.unwrap();
    sync.app_files(None).await.unwrap();
    let mut ev = sync.events().await.unwrap();
    assert!(matches!(ev.next().await, Some(Ok(Event::Connected { .. }))));
    let before = r.core.mutations();
    for spec in ROUTES.iter().filter(|s| !s.app_scope()) {
        let resp = r
            .client
            .raw(
                spec.method,
                &path_for(spec),
                RawAuth::Other(
                    link_api::token::read_file(r.dir.path(), link_api::token::APP_TOKEN_FILE)
                        .unwrap(),
                ),
                body_for(spec),
            )
            .await
            .unwrap();
        assert_eq!(resp.status, 403, "{}", spec.label());
        assert_eq!(resp.json().unwrap()["error"]["code"], "forbidden");
    }
    assert_eq!(r.core.mutations(), before, "nothing changed");
    r.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_scoped_token_may_look_but_not_change() {
    let r = start(FakeCore::demo()).await;
    let ro = ApiToken::generate().unwrap();
    r.server.add_token(ro.clone(), TokenScope::ReadOnly);
    let viewer = r.client.clone().with_token(ro.clone());
    viewer.status().await.unwrap();
    viewer.peers().await.unwrap();
    let mut ev = viewer.events().await.unwrap();
    assert!(matches!(ev.next().await, Some(Ok(Event::Connected { .. }))));
    let before = r.core.mutations();
    let e = viewer
        .set_open(&OpenRequest {
            open: true,
            conditions: None,
        })
        .await
        .unwrap_err();
    assert_eq!((e.status(), e.code()), (Some(403), "read_only_token"));
    assert_eq!(r.core.mutations(), before);
    // Listening to another PC's microphone changes nothing, and still needs the full token
    // (0.6.4); the other looks stay open to it.
    for spec in ROUTES.iter().filter(|s| s.full_scope_only()) {
        assert!(!spec.changes, "{}", spec.label());
        let resp = r
            .client
            .raw(
                spec.method,
                &path_for(spec),
                RawAuth::Other(ro.clone()),
                body_for(spec),
            )
            .await
            .unwrap();
        assert_eq!(resp.status, 403, "{}", spec.label());
        assert_eq!(resp.json().unwrap()["error"]["code"], "read_only_token");
    }
    for id in [RouteId::MicStream, RouteId::MicSetup, RouteId::ScreenSound] {
        assert!(RouteSpec::of(id).full_scope_only());
    }
    for id in [
        RouteId::SetMedia,
        RouteId::ListenMic,
        RouteId::ConfigureMic,
        RouteId::KeychainSetup,
    ] {
        let spec = RouteSpec::of(id);
        let resp = r
            .client
            .raw(
                spec.method,
                &path_for(spec),
                RawAuth::Other(ro.clone()),
                body_for(spec),
            )
            .await
            .unwrap();
        assert_eq!(resp.status, 403, "{}", spec.label());
    }
    viewer.mic().await.unwrap();
    r.server.remove_token(&ro);
    assert_eq!(viewer.status().await.unwrap_err().status(), Some(401));
    // The main token is never removed.
    let main = link_api::token::read(r.dir.path()).unwrap();
    r.server.remove_token(&main);
    r.client.status().await.unwrap();
    r.server.shutdown().await;
}
