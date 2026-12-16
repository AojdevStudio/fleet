//! Fleet's workload scheduler.
//!
//! [`core`] holds every scheduling rule as pure functions over plain data. It reads no clock and
//! does no I/O. The service ([`service`]), the worker ([`worker`]) and the command line build on it. The design
//! is `docs/SCHEDULER.md`.

#[cfg(feature = "service")]
pub mod api;
#[cfg(feature = "service")]
pub mod client;
#[cfg(feature = "service")]
pub mod config;
#[cfg_attr(
    not(feature = "service"),
    expect(dead_code, reason = "its crate-private parts serve only the service")
)]
pub mod core;
#[cfg(feature = "service")]
pub mod http;
#[cfg(feature = "service")]
pub mod service;
#[cfg(feature = "service")]
pub mod sim;
#[cfg(feature = "service")]
pub mod source;
#[cfg(feature = "service")]
pub mod worker;
