//! Fleet's workload scheduler.
//!
//! [`core`] holds every scheduling rule as pure functions over plain data. It reads no clock and
//! does no I/O. The service, the worker and the command line build on it. The design is
//! `docs/SCHEDULER.md`.

pub mod core;
pub mod sim;
