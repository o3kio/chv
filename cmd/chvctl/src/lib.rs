//! chvctl library surface.
//!
//! The crate is split lib + bin so integration tests (the #372
//! contract-test harness, `tests/contract.rs`) can drive the CLI's real
//! request-building code — `commands::<group>::execute` over a
//! [`client::BffClient`] — against a live BFF router without spawning a
//! process. The binary (`src/main.rs`) is a thin wrapper over this lib;
//! its CLI surface and behavior are byte-identical to the pre-split
//! bin-only crate (kubedoio/chv#372 design §4 Option B).

#![allow(
    clippy::print_stdout,
    reason = "chvctl is a CLI; stdout is its user-facing output (ADR-009)"
)]

pub mod cli;
pub mod client;
pub mod commands;
pub mod compat;
pub mod completion;
pub mod config;
pub mod confirmation;
pub mod output;
