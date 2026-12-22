//! What opens a quarantine, what it holds and what closes it, through the real service.
//!
//! `reports` plays the worker over HTTP, so it decides the order in which the service hears
//! things. `worker` runs the real worker and breaks what it depends on.

use std::path::Path;

use super::{Command, Duration, Fleet, QUICK, Read, STEADY, SlowAnswer, Stdio, TcpStream, Value, Write};
use super::{configure, git, state, wait_until};
use serde_json::json;

mod reports;
mod worker;

/// The CPU that a job of the class `work` reserves, from the fixture's `classes.toml`.
const WORK_CPU: u64 = 400_000;

impl Fleet {
    /// `POST /v1{path}` straight to the service. Returns the status and the JSON body.
    fn post(&self, path: &str, token: &str, body: &Value) -> (u16, Value) {
        let body = body.to_string();
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let head = [
            format!("POST /v1{path} HTTP/1.1"),
            "Host: 127.0.0.1".to_owned(),
            format!("Authorization: Bearer {token}"),
            "Content-Type: application/json".to_owned(),
            format!("Content-Length: {}", body.len()),
            "Connection: close".to_owned(),
        ]
        .join("\r\n");
        write!(stream, "{head}\r\n\r\n{body}").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    /// One machine's entry in `fleet capacity`, or `Null` when it has none.
    fn capacity(&self, machine: &str) -> Value {
        let all = self.json(&["capacity"]);
        let found = all.as_array().unwrap().iter().find(|entry| entry["machine"] == machine);
        found.cloned().unwrap_or(Value::Null)
    }

    /// The attempts with an open quarantine on `machine`.
    fn quarantined(&self, machine: &str) -> Vec<String> {
        let entry = self.capacity(machine);
        let open = entry["quarantines"].as_array().map_or(&[][..], Vec::as_slice);
        open.iter()
            .map(|quarantine| quarantine["attempt"].as_str().unwrap().to_owned())
            .collect()
    }

    /// Asserts that `attempt` alone holds `machine`: quarantined, charged and out of placement.
    fn assert_held(&self, machine: &str, attempt: &str) {
        let entry = self.capacity(machine);
        assert_eq!(self.quarantined(machine), [attempt], "{entry}");
        assert_eq!(entry["reservations"], json!([attempt]), "{entry}");
        assert_eq!(entry["reserved"]["cpu"], WORK_CPU, "{entry}");
        assert_eq!(entry["ready"], false, "{entry}");
    }

    fn clear(&self, machine: &str, attempt: &str) -> (u16, Value) {
        let path = format!("/machines/{machine}/quarantines/{attempt}/clear");
        self.post(&path, "operator-token", &json!(null))
    }
}
