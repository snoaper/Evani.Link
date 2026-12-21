//! The route table: the one list the server dispatches on, the docs check
//! compares with `link/docs/API.md` (BUILD-PLAN M4 check 6), and the round-trip
//! test counts (check 1).

/// Every route. The server's `match` on this enum is exhaustive, so a route
/// without a handler does not compile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouteId {
    Status,
    Peers,
    RemoveAllPeers,
    RemovePeer,
    UpdatePeer,
    PairingOffer,
    PairingJoin,
    Pairing,
    PairingConfirm,
    PairingCancel,
    SetOpen,
    Settings,
    UpdateSettings,
    SetPaused,
    ClearCache,
    Quit,
    Jobs,
    SendJob,
    Job,
    CancelJob,
    RetryJob,
    CheckUpdates,
    ReportRelease,
    ConnectionStats,
    Log,
    Events,
    ScreenShare,
    SetScreenShare,
    ScreenSources,
    ScreenStream,
    ScreenSound,
    SetScreenSpeaker,
    ScreenKey,
    Input,
    SetInput,
    ReleaseInput,
    Assist,
    OpenView,
    CloseView,
    Clipboard,
    PasteFrom,
    Diagnostics,
    Adapters,
    AppPostMessage,
    AppMessages,
    AppAck,
    AppExpectFile,
    AppForgetExpected,
    AppSendFile,
    AppFiles,
    AppFile,
    AppDeleteFile,
    Camera,
    SetCamera,
    SelectCamera,
    Peripherals,
    SetPeripherals,
    Mic,
    SetMic,
    MicStream,
    CameraStream,
    SetMedia,
    KeychainSetup,
    AudioOutputs,
    ListenMic,
    MicSetup,
    ConfigureMic,
}

/// One route: method, path pattern (`{id}` is one path segment) and whether it
/// changes anything (a read-only token may call only routes that don't).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteSpec {
    pub id: RouteId,
    pub method: &'static str,
    pub path: &'static str,
    pub changes: bool,
}

const fn r(id: RouteId, method: &'static str, path: &'static str, changes: bool) -> RouteSpec {
    RouteSpec {
        id,
        method,
        path,
        changes,
    }
}

/// Every route of the API (BUILD-PLAN M4, plus the three M10's tray and
/// Settings screen need: `PUT /v1/paused`, `POST /v1/cache/clear`, `POST /v1/quit`).
pub const ROUTES: &[RouteSpec] = &[
    r(RouteId::Status, "GET", "/v1/status", false),
    r(RouteId::Peers, "GET", "/v1/peers", false),
    r(RouteId::RemoveAllPeers, "DELETE", "/v1/peers", true),
    r(RouteId::RemovePeer, "DELETE", "/v1/peers/{id}", true),
    r(RouteId::UpdatePeer, "POST", "/v1/peers/{id}/update", true),
    r(RouteId::PairingOffer, "POST", "/v1/pairing/offer", true),
    r(RouteId::PairingJoin, "POST", "/v1/pairing/join", true),
    r(RouteId::Pairing, "GET", "/v1/pairing/{id}", false),
    r(
        RouteId::PairingConfirm,
        "POST",
        "/v1/pairing/{id}/confirm",
        true,
    ),
    r(RouteId::PairingCancel, "DELETE", "/v1/pairing/{id}", true),
    r(RouteId::SetOpen, "PUT", "/v1/open", true),
    r(RouteId::Settings, "GET", "/v1/settings", false),
    r(RouteId::UpdateSettings, "PUT", "/v1/settings", true),
    r(RouteId::SetPaused, "PUT", "/v1/paused", true),
    r(RouteId::ClearCache, "POST", "/v1/cache/clear", true),
    r(RouteId::Quit, "POST", "/v1/quit", true),
    r(RouteId::Jobs, "GET", "/v1/jobs", false),
    r(RouteId::SendJob, "POST", "/v1/jobs", true),
    r(RouteId::Job, "GET", "/v1/jobs/{id}", false),
    r(RouteId::CancelJob, "POST", "/v1/jobs/{id}/cancel", true),
    r(RouteId::RetryJob, "POST", "/v1/jobs/{id}/retry", true),
    r(RouteId::CheckUpdates, "POST", "/v1/updates/check", true),
    r(RouteId::ReportRelease, "POST", "/v1/updates/report", true),
    r(
        RouteId::ConnectionStats,
        "GET",
        "/v1/stats/connections",
        false,
    ),
    r(RouteId::Log, "GET", "/v1/log", false),
    r(RouteId::Events, "GET", "/v1/events", false),
    // Screen sharing (API.md section 6).
    r(RouteId::ScreenShare, "GET", "/v1/screen/share", false),
    r(RouteId::SetScreenShare, "PUT", "/v1/screen/share", true),
    r(RouteId::SetScreenSpeaker, "PUT", "/v1/screen/sound", true),
    r(RouteId::ScreenSources, "GET", "/v1/screen/sources", false),
    r(
        RouteId::ScreenStream,
        "GET",
        "/v1/screen/sources/{id}/stream",
        false,
    ),
    r(
        RouteId::ScreenSound,
        "GET",
        "/v1/screen/sources/{id}/sound",
        false,
    ),
    r(
        RouteId::ScreenKey,
        "POST",
        "/v1/screen/sources/{id}/key",
        true,
    ),
    // Shared keyboard and mouse, and Paste from (API.md section 7).
    r(RouteId::Input, "GET", "/v1/input", false),
    r(RouteId::SetInput, "PUT", "/v1/input", true),
    r(RouteId::ReleaseInput, "POST", "/v1/input/release", true),
    r(RouteId::Assist, "POST", "/v1/input/codex", true),
    r(RouteId::OpenView, "POST", "/v1/input/view", true),
    r(RouteId::CloseView, "DELETE", "/v1/input/view", true),
    r(RouteId::Clipboard, "GET", "/v1/clipboard", false),
    r(RouteId::PasteFrom, "POST", "/v1/clipboard/{id}/paste", true),
    // Plan 1.1 robustness 4 and 9 (API.md section 8).
    r(RouteId::Diagnostics, "GET", "/v1/diagnostics", false),
    r(RouteId::Adapters, "GET", "/v1/adapters", false),
    // App messages and files between two Evani.Apps (API.md section 9, 0.6.0).
    r(RouteId::AppPostMessage, "POST", "/v1/app/messages", true),
    r(RouteId::AppMessages, "GET", "/v1/app/messages", false),
    r(RouteId::AppAck, "POST", "/v1/app/messages/ack", true),
    r(
        RouteId::AppExpectFile,
        "PUT",
        "/v1/app/files/expected/{id}",
        true,
    ),
    r(
        RouteId::AppForgetExpected,
        "DELETE",
        "/v1/app/files/expected/{id}",
        true,
    ),
    r(RouteId::AppSendFile, "POST", "/v1/app/files", true),
    r(RouteId::AppFiles, "GET", "/v1/app/files", false),
    r(RouteId::AppFile, "GET", "/v1/app/files/{id}", false),
    r(RouteId::AppDeleteFile, "DELETE", "/v1/app/files/{id}", true),
    // Camera sharing (API.md section 10, 0.6.4).
    r(RouteId::Camera, "GET", "/v1/camera", false),
    r(RouteId::SetCamera, "PUT", "/v1/camera", true),
    r(RouteId::SelectCamera, "PUT", "/v1/camera/source", true),
    r(
        RouteId::CameraStream,
        "GET",
        "/v1/camera/sources/{id}/stream",
        false,
    ),
    r(RouteId::KeychainSetup, "POST", "/v1/setup/keychain", true),
    r(RouteId::SetMedia, "PUT", "/v1/peripherals/media", true),
    // "Allow peripherals" (API.md section 11, 0.6.4).
    r(RouteId::Peripherals, "GET", "/v1/peripherals", false),
    r(RouteId::SetPeripherals, "PUT", "/v1/peripherals", true),
    // Microphone sharing (API.md section 12, 0.6.4).
    r(RouteId::Mic, "GET", "/v1/mic", false),
    r(RouteId::MicSetup, "GET", "/v1/mic/setup", false),
    r(RouteId::ConfigureMic, "PUT", "/v1/mic/setup", true),
    r(RouteId::AudioOutputs, "GET", "/v1/mic/outputs", false),
    r(
        RouteId::ListenMic,
        "POST",
        "/v1/mic/sources/{id}/listen",
        true,
    ),
    r(RouteId::SetMic, "PUT", "/v1/mic", true),
    r(
        RouteId::MicStream,
        "GET",
        "/v1/mic/sources/{id}/stream",
        false,
    ),
];

impl RouteSpec {
    /// The route's position in [`ROUTES`].
    pub fn index(id: RouteId) -> usize {
        ROUTES.iter().position(|r| r.id == id).unwrap_or(0)
    }

    /// The spec of a route.
    pub fn of(id: RouteId) -> &'static RouteSpec {
        &ROUTES[Self::index(id)]
    }

    /// True for the routes a scope-`app` token may call: `/v1/app/*`,
    /// `GET /v1/peers`, `GET /v1/status` and `GET /v1/events`.
    pub fn app_scope(&self) -> bool {
        self.path.starts_with("/v1/app/")
            || matches!(self.id, RouteId::Peers | RouteId::Status | RouteId::Events)
    }

    /// True for the routes only the full token may call although they change nothing:
    /// listening to another PC's microphone (0.6.4) is never for a program that may only look.
    pub fn full_scope_only(&self) -> bool {
        matches!(
            self.id,
            RouteId::ScreenSound
                | RouteId::MicStream
                | RouteId::CameraStream
                | RouteId::AudioOutputs
                | RouteId::MicSetup
        )
    }

    /// `"GET /v1/status"`.
    pub fn label(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

/// The result of matching a request against [`ROUTES`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteMatch {
    Found {
        spec: &'static RouteSpec,
        /// The `{id}` segment, if the pattern has one.
        param: Option<String>,
    },
    /// The path exists, with other methods.
    MethodNotAllowed {
        allowed: Vec<&'static str>,
    },
    NotFound,
}

fn match_path(pattern: &str, path: &str) -> Option<Option<String>> {
    let mut pat = pattern.split('/');
    let mut got = path.split('/');
    let mut param = None;
    loop {
        match (pat.next(), got.next()) {
            (None, None) => return Some(param),
            (Some("{id}"), Some(seg)) if !seg.is_empty() => param = Some(seg.to_string()),
            (Some(p), Some(seg)) if p == seg => {}
            _ => return None,
        }
    }
}

/// Finds the route for a method and a path (the path without the query).
pub fn match_route(method: &str, path: &str) -> RouteMatch {
    // One trailing slash is forgiven: `/v1/status/` is `/v1/status`.
    let path = if path.len() > 1 {
        path.strip_suffix('/').unwrap_or(path)
    } else {
        path
    };
    let mut allowed = Vec::new();
    for spec in ROUTES {
        if let Some(param) = match_path(spec.path, path) {
            if spec.method == method {
                return RouteMatch::Found { spec, param };
            }
            allowed.push(spec.method);
        }
    }
    if allowed.is_empty() {
        RouteMatch::NotFound
    } else {
        RouteMatch::MethodNotAllowed { allowed }
    }
}

/// Reads `since` and `limit` from `GET /v1/log`'s query string.
pub fn parse_log_query(query: Option<&str>) -> Result<crate::types::LogQuery, String> {
    let mut q = crate::types::LogQuery::default();
    for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k {
            "since" if v.is_empty() => {}
            "since" => {
                q.since = Some(v.parse().map_err(|_| {
                    "\"since\" must be a whole number: the last log number you have.".to_string()
                })?)
            }
            "limit" if v.is_empty() => {}
            "limit" => {
                q.limit =
                    Some(v.parse().map_err(|_| {
                        "\"limit\" must be a whole number from 1 to 1000.".to_string()
                    })?)
            }
            _ => {}
        }
    }
    Ok(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_route_matches_itself() {
        for spec in ROUTES {
            let path = spec.path.replace("{id}", "abc");
            match match_route(spec.method, &path) {
                RouteMatch::Found { spec: got, param } => {
                    assert_eq!(got.id, spec.id);
                    assert_eq!(param.is_some(), spec.path.contains("{id}"));
                }
                other => panic!("{} did not match: {other:?}", spec.label()),
            }
        }
    }

    #[test]
    fn routes_are_unique_and_under_v1() {
        let mut seen = std::collections::HashSet::new();
        for spec in ROUTES {
            assert!(spec.path.starts_with("/v1/"), "{}", spec.label());
            assert!(seen.insert(spec.label()), "duplicate {}", spec.label());
            assert_eq!(spec.changes, spec.method != "GET", "{}", spec.label());
        }
    }

    #[test]
    fn wrong_method_and_unknown_paths() {
        assert_eq!(
            match_route("POST", "/v1/status"),
            RouteMatch::MethodNotAllowed {
                allowed: vec!["GET"]
            }
        );
        assert_eq!(match_route("GET", "/v1/nothing"), RouteMatch::NotFound);
        assert_eq!(
            match_route("GET", "/v1/peers//update"),
            RouteMatch::NotFound
        );
        assert_eq!(match_route("GET", "/"), RouteMatch::NotFound);
        assert!(matches!(
            match_route("GET", "/v1/status/"),
            RouteMatch::Found { .. }
        ));
    }

    #[test]
    fn log_query() {
        let q = parse_log_query(Some("since=5&limit=10")).unwrap();
        assert_eq!((q.since, q.limit), (Some(5), Some(10)));
        assert_eq!(parse_log_query(Some("since=")).unwrap().since, None);
        assert!(parse_log_query(Some("since=x")).is_err());
        assert_eq!(parse_log_query(None).unwrap(), Default::default());
    }
}
