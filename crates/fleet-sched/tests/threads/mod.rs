//! The thread broker through the real service, the `fleet` command and its HTTP route.

use super::{Command, FLEET, Fleet, Read, STEADY, Stdio, Value, Write, configure};

mod board;
mod legacy;
mod local;
mod placement;
