//! Errors of the local control API, each with a plain sentence for the person
//! (BUILD-PLAN M4; rule: "anything a person may read is a plain English sentence").
//!
//! - [`ApiError`]: what a route answers when it can't do what was asked. Sent as
//!   `{"error": {"code": "...", "message": "..."}}` with an HTTP status.
//! - [`ClientError`]: what the CLI, the tray app or Evani.App gets from
//!   [`crate::Client`], including "Evani.Link isn't running".
//! - [`ServerError`]: why the agent couldn't start the API.

use serde::{Deserialize, Serialize};

/// The HTTP status family of an [`ApiError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// 400: the request was malformed or a value is out of range.
    BadRequest,
    /// 401: missing or wrong token. Nothing was changed.
    Unauthorized,
    /// 403: understood, but not allowed (for example `premium_needed`).
    Forbidden,
    /// 404: no such route, computer, job or pairing.
    NotFound,
    /// 405: the path exists but not with this method.
    MethodNotAllowed,
    /// 409: not possible in the current state (for example cancelling a finished job).
    Conflict,
    /// 413: the request body is too large.
    TooLarge,
    /// 415: the request body is not JSON.
    UnsupportedMediaType,
    /// 503: the agent is busy starting, stopping or paused.
    Unavailable,
    /// 500: something went wrong inside the agent.
    Internal,
}

impl ErrorKind {
    /// The HTTP status code.
    pub fn status(&self) -> u16 {
        match self {
            ErrorKind::BadRequest => 400,
            ErrorKind::Unauthorized => 401,
            ErrorKind::Forbidden => 403,
            ErrorKind::NotFound => 404,
            ErrorKind::MethodNotAllowed => 405,
            ErrorKind::Conflict => 409,
            ErrorKind::TooLarge => 413,
            ErrorKind::UnsupportedMediaType => 415,
            ErrorKind::Unavailable => 503,
            ErrorKind::Internal => 500,
        }
    }

    /// The kind for an HTTP status (client side).
    pub fn from_status(status: u16) -> Self {
        match status {
            400 => ErrorKind::BadRequest,
            401 => ErrorKind::Unauthorized,
            403 => ErrorKind::Forbidden,
            404 => ErrorKind::NotFound,
            405 => ErrorKind::MethodNotAllowed,
            409 => ErrorKind::Conflict,
            413 => ErrorKind::TooLarge,
            415 => ErrorKind::UnsupportedMediaType,
            503 => ErrorKind::Unavailable,
            _ => ErrorKind::Internal,
        }
    }
}

/// An error a route answers with. The `code` is stable and machine-readable;
/// the `message` is the sentence to show.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ApiError {
    pub kind: ErrorKind,
    pub code: String,
    pub message: String,
    /// For a state that passes by itself: ask again after about this many
    /// milliseconds. Sent as `retry_after_ms` in the body.
    pub retry_after_ms: Option<u32>,
}

impl ApiError {
    pub fn new(kind: ErrorKind, code: impl Into<String>, message: impl Into<String>) -> Self {
        ApiError {
            kind,
            code: code.into(),
            message: message.into(),
            retry_after_ms: None,
        }
    }

    /// The link to that computer is not ready for a moment (reconnecting, shaking
    /// hands, waiting for a direct path). 409 like the other "not right now"
    /// answers, but with its own code and a hint to ask again.
    pub fn link_not_ready(message: impl Into<String>) -> Self {
        ApiError {
            retry_after_ms: Some(LINK_RETRY_AFTER_MS),
            ..Self::new(ErrorKind::Conflict, "link_not_ready", message)
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::BadRequest, "bad_request", message)
    }

    pub fn unauthorized() -> Self {
        Self::new(
            ErrorKind::Unauthorized,
            "unauthorized",
            "This program isn't allowed to control Evani.Link: its access key is missing or \
             wrong. Nothing was changed.",
        )
    }

    pub fn forbidden(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Forbidden, code, message)
    }

    /// 403 `premium_needed` (SPEC 2.2, 4.1).
    pub fn premium_needed(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Forbidden, "premium_needed", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, "not_found", message)
    }

    pub fn conflict(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Conflict, code, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unavailable, "unavailable", message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, "internal", message)
    }

    /// The standard "no such computer" answer.
    pub fn unknown_peer() -> Self {
        Self::new(
            ErrorKind::NotFound,
            "unknown_peer",
            "That computer isn't on the paired list.",
        )
    }

    /// The standard "no such job" answer.
    pub fn unknown_job() -> Self {
        Self::new(
            ErrorKind::NotFound,
            "unknown_job",
            "There is no job with that ID on this computer.",
        )
    }

    /// The standard "no such pairing" answer.
    pub fn unknown_pairing() -> Self {
        Self::new(
            ErrorKind::NotFound,
            "unknown_pairing",
            "That pairing has ended or never started. Start again with a new code.",
        )
    }

    /// The JSON body sent for this error.
    pub fn body(&self) -> ErrorBody {
        ErrorBody {
            error: ErrorDetail {
                code: self.code.clone(),
                message: self.message.clone(),
                retry_after_ms: self.retry_after_ms,
            },
        }
    }
}

/// The hint sent with `link_not_ready`: the link dials again every second.
pub const LINK_RETRY_AFTER_MS: u32 = 1000;

/// `{"error": {"code": "...", "message": "..."}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorDetail {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u32>,
}

/// Every error code the API sends (for the docs check and clients' switch statements).
pub const ERROR_CODES: [&str; 18] = [
    "bad_request",
    "unauthorized",
    "forbidden",
    "read_only_token",
    "premium_needed",
    "not_found",
    "unknown_peer",
    "unknown_job",
    "unknown_pairing",
    "method_not_allowed",
    "conflict",
    "link_not_ready",
    "too_large",
    "unsupported_media_type",
    "unavailable",
    "internal",
    "not_running",
    "not_our_agent",
];

/// The sentence for "the agent isn't running", worded for each system.
pub fn not_running_sentence() -> &'static str {
    if cfg!(windows) {
        "Evani.Link isn't running on this computer. Start it from the Start menu."
    } else if cfg!(target_os = "macos") {
        "Evani.Link isn't running on this computer. Open it from the Applications folder."
    } else {
        "Evani.Link isn't running on this computer. Start it first."
    }
}

/// What a client of the API can run into. `Display` is the plain sentence.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Nothing is listening on this settings folder's pipe or socket.
    #[error("{}", not_running_sentence())]
    NotRunning,
    /// Something answers on the pipe or socket, but it is not this user's
    /// Evani.Link agent (BUILD-PLAN M4: a squatter cannot pose as it).
    #[error(
        "Another program is answering in Evani.Link's place on this computer ({detail}), so \
         nothing was sent to it. Restart the computer, then start Evani.Link again."
    )]
    NotOurAgent { detail: String },
    /// The token file is missing or unreadable.
    #[error(
        "This program can't find Evani.Link's access key ({path}). Start Evani.Link once so \
         it makes one, then try again."
    )]
    TokenMissing { path: String },
    /// The agent answered with an error.
    #[error("{message}")]
    Api {
        status: u16,
        code: String,
        message: String,
    },
    /// All of the agent's connections are in use.
    #[error("Evani.Link is busy. Try again in a moment.")]
    Busy,
    /// No answer in time.
    #[error("Evani.Link didn't answer in time. If it keeps happening, restart Evani.Link.")]
    Timeout,
    /// The answer could not be read.
    #[error(
        "Evani.Link sent an answer this program doesn't understand ({detail}). Make sure both \
         are up to date."
    )]
    Protocol { detail: String },
    /// The settings folder can't be found or used.
    #[error("This program can't find Evani.Link's settings folder: {detail}")]
    Settings { detail: String },
    /// Talking to the agent failed part way.
    #[error("The connection to Evani.Link broke ({detail}). Try again.")]
    Io { detail: String },
}

impl ClientError {
    /// A stable code, matching the API's codes where there is one.
    pub fn code(&self) -> &str {
        match self {
            ClientError::NotRunning => "not_running",
            ClientError::NotOurAgent { .. } => "not_our_agent",
            ClientError::TokenMissing { .. } => "unauthorized",
            ClientError::Api { code, .. } => code,
            ClientError::Busy => "unavailable",
            ClientError::Timeout => "timeout",
            ClientError::Protocol { .. } => "protocol",
            ClientError::Settings { .. } => "settings",
            ClientError::Io { .. } => "io",
        }
    }

    /// The HTTP status, when the agent answered with an error.
    pub fn status(&self) -> Option<u16> {
        match self {
            ClientError::Api { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub(crate) fn io(e: impl std::fmt::Display) -> Self {
        ClientError::Io {
            detail: e.to_string(),
        }
    }

    pub(crate) fn protocol(e: impl std::fmt::Display) -> Self {
        ClientError::Protocol {
            detail: e.to_string(),
        }
    }
}

/// Why the agent couldn't start the API (shown by the agent and its log).
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// The pipe name or socket is already taken (another copy of the agent, or a squatter).
    #[error(
        "Evani.Link can't open its control channel because another program already holds it \
         ({detail}). If Evani.Link is already running, use that copy. Otherwise restart the \
         computer and start Evani.Link again."
    )]
    AlreadyInUse { detail: String },
    /// The settings folder can't be made or used.
    #[error("Evani.Link can't use its settings folder {path}: {detail}")]
    SettingsFolder { path: String, detail: String },
    /// The token file can't be made or secured.
    #[error("Evani.Link can't make its access key in {path}: {detail}")]
    Token { path: String, detail: String },
    /// The pipe or socket can't be secured to this user.
    #[error("Evani.Link can't secure its control channel to this user: {detail}")]
    Security { detail: String },
    /// Any other failure opening the pipe or socket.
    #[error("Evani.Link can't open its control channel: {detail}")]
    Io { detail: String },
}
