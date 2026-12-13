//! Fleet's workload scheduler.
//!
//! [`core`] holds every scheduling rule as pure functions over plain data. It reads no clock and
//! does no I/O. The service ([`service`]), the worker ([`worker`]) and the command line build on it. The design
//! is `docs/SCHEDULER.md`.

pub mod api;
pub mod client;
pub mod config;
pub mod core;
pub mod http;
pub mod service;
pub mod sim;
pub mod source;
pub mod worker;
