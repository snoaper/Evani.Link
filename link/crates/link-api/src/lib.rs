//! Evani.Link local control API (BUILD-PLAN M4; architecture in 3.1 and 3.2,
//! "Local API" row). The full schema for other programs is `link/docs/API.md`.
//!
//! HTTP/1.1 with JSON, every route under `/v1`, over a per-user **named pipe**
//! (Windows) or **Unix socket** (macOS), plus a bearer token. There is no TCP
//! listener at all, so no browser, no other user and no other computer can
//! reach it, and it needs no firewall rule.
//!
//! - [`types`]: every request, answer and event, with the plain words the UI
//!   shows (SPEC 1.5 path status, 6.2 signalling flag, 6.3 waiting reasons, 4.1
//!   open to jobs, 5.1 job states, 2.7 Premium).
//! - [`Core`]: what the agent implements, one async method per route;
//!   [`EventBus`] feeds `GET /v1/events`.
//! - [`ApiServer`]: the server the agent mounts. [`FakeCore`]: an in-memory
//!   core for tests and for M10's mock.
//! - [`Client`]: typed calls for the CLI and the tray app, and [`EventStream`].
//!
//! Security, in order (BUILD-PLAN M4): the pipe admits only the current user
//! and refuses remote clients; the server refuses to start on a pipe name
//! someone else already holds; clients refuse a server that isn't this user's
//! agent ([`ExpectedServer`]); every request needs the token from the
//! user-only `api-token` file, and a missing or wrong token gets 401 with
//! nothing changed. This crate depends on nothing in the core (BUILD-PLAN 3.3);
//! it uses `link-proto` only for conversions.

pub mod app;
pub mod build;
pub mod camera;
pub mod client;
pub mod core;
pub mod diagnostics;
pub mod endpoint;
pub mod error;
pub mod fake;
pub mod input;
pub mod mic;
pub mod peripherals;
pub mod routes;
pub mod screen;
pub mod server;
pub mod sys;
pub mod token;
pub mod types;

pub use app::*;
pub use camera::*;
pub use client::{Client, EventStream, MicStream, RawAuth, RawResponse, ScreenStream};
pub use core::{ApiResult, Core, EventBus};
pub use endpoint::{
    AGENT_PROGRAM, APP_DIR, CONFIG_DIR_ENV, ENDPOINT_FILE, Endpoint, EndpointInfo, ExpectedServer,
    default_settings_dir, settings_dir,
};
pub use error::{ApiError, ClientError, ERROR_CODES, ErrorBody, ErrorKind, ServerError};
pub use fake::FakeCore;
pub use input::*;
pub use mic::{MicRequest, MicState};
pub use peripherals::*;
pub use routes::{ROUTES, RouteId, RouteSpec};
pub use screen::*;
pub use server::{ApiServer, ServerConfig, ServerHandle};
pub use token::{ApiToken, TOKEN_FILE, TokenScope};
pub use types::*;
