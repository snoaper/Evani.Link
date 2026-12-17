//! BUILD-PLAN M4 acceptance checks, one module per check:
//! 1 `check1_*` every route round-trips over the real pipe or socket against
//!   the fake core; 2 `check2_*` 401 and nothing changed; 3 `check3_*` the
//!   pipe's security and squatters; 4 `check4_*` no TCP listener; 5 `check5_*`
//!   a link-state event within 1 s; 6 `check6_*` routes and `docs/API.md` agree.
//!
//! Test folders go under `.evani/tmp/link-api/` (or `$EVANI_LINK_TEST_DIR`) and
//! are deleted when each test ends.

mod check1_routes;
mod check2_auth;
mod check3_security;
mod check4_no_tcp;
mod check5_events;
mod check6_docs;
mod check8_robustness;
mod common;
