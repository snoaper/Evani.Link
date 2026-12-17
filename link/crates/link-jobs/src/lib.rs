//! Evani.Link jobs between peers (BUILD-PLAN M7, SPEC 4 and 5).
//!
//! Two owners while M7 is built (do not edit the other's modules):
//! - reports, conditions, checks, offers, state, journal, engine: the dispatch side;
//! - jobtype, types, runner, and `src/bin/jobhost.rs`: the execution side.

// Dispatch side.
pub mod checks;
pub mod conditions;
pub mod engine;
pub mod journal;
pub mod offers;
pub mod reports;
pub mod state;

// Execution side.
pub mod jobtype;
pub mod runner;
pub mod types;
