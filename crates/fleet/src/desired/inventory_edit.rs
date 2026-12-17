//! Surgical edits to `inventory/fleet.toml` that preserve comments and formatting.
//!
//! Every edit re-parses the result with [`parse_inventory`] and verifies that only the intended
//! field changed before writing atomically.

use std::collections::HashMap;
use std::path::Path;

use super::inventory::{InventoryError, parse_inventory};
use super::model::Inventory;

/// Updates `enabled` for `host_id` in a `fleet.toml` document while preserving comments and layout.
///
/// # Errors
///
/// Returns [`InventoryError`] if the document is invalid, `host_id` does not exist, or the
/// updated TOML fails round-trip verification against the original inventory.
pub fn set_host_enabled_in_toml(
    text: &str,
    host_id: &str,
    enabled: bool,
    environ: &HashMap<String, String>,
) -> Result<String, InventoryError> {
    let original = parse_inventory(text, environ)?;
    if !original.hosts.iter().any(|h| h.id == host_id) {
        return Err(InventoryError(format!(
            "Host '{host_id}' was not found in the inventory."
        )));
    }

    let line_ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let had_trailing_newline = text.ends_with('\n');
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();

    // Locate the `[[hosts]]` section range for `host_id`.
    let section_ranges = host_sections(&lines);
    let target_range = section_ranges
        .into_iter()
        .find(|&(start, end)| section_host_id(&lines[start..end]).as_deref() == Some(host_id))
        .ok_or_else(|| {
            InventoryError(format!(
                "Couldn't locate a [[hosts]] block with id = \"{host_id}\" to edit safely."
            ))
        })?;

    let (start, end) = target_range;
    if let Some((idx, updated_line)) = find_and_rewrite_enabled(&lines[start..end], enabled) {
        lines[start + idx] = updated_line;
    } else if !enabled {
        // Default is `enabled = true`, so we only need to insert a line when turning it off.
        let id_offset = lines[start..end]
            .iter()
            .position(|line| parse_string_assignment(line, "id").is_some())
            .unwrap_or(0);
        let indent = leading_whitespace(&lines[start + id_offset]);
        lines.insert(start + id_offset + 1, format!("{indent}enabled = false"));
    }

    let mut updated = lines.join(line_ending);
    if had_trailing_newline {
        updated.push_str(line_ending);
    }

    // Verify round-trip: the parsed inventory must match `original` with only `host_id.enabled` changed.
    let mut expected = original;
    for host in &mut expected.hosts {
        if host.id == host_id {
            host.enabled = enabled;
        }
    }
    let parsed = parse_inventory(&updated, environ)?;
    if parsed != expected {
        return Err(InventoryError(format!(
            "Refused to save inventory: editing enabled for '{host_id}' changed unexpected fields."
        )));
    }
    Ok(updated)
}

/// Flips `enabled` for `host_id` in `path` atomically and returns the reloaded inventory.
///
/// # Errors
///
/// Returns [`InventoryError`] if `path` cannot be read, parsed, verified, or written atomically.
pub fn set_host_enabled_in_file(
    path: &Path,
    host_id: &str,
    enabled: bool,
    environ: &HashMap<String, String>,
) -> Result<Inventory, InventoryError> {
    let text =
        std::fs::read_to_string(path).map_err(|e| InventoryError(format!("cannot read {}: {e}", path.display())))?;
    let updated = set_host_enabled_in_toml(&text, host_id, enabled, environ)?;
    crate::atomic_write::atomic_write(path, updated.as_bytes())
        .map_err(|e| InventoryError(format!("cannot write {}: {e}", path.display())))?;
    parse_inventory(&updated, environ)
}

/// Returns `(start, end)` line ranges for every `[[hosts]]` table body in `lines`.
fn host_sections(lines: &[String]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut current: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = strip_comment(line).trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if let Some(start) = current.take() {
                ranges.push((start, i));
            }
            if is_hosts_header(trimmed) {
                current = Some(i + 1);
            }
        }
    }
    if let Some(start) = current {
        ranges.push((start, lines.len()));
    }
    ranges
}

fn is_hosts_header(trimmed: &str) -> bool {
    let Some(inner) = trimmed.strip_prefix("[[").and_then(|s| s.strip_suffix("]]")) else {
        return false;
    };
    inner.trim() == "hosts"
}

fn section_host_id(lines: &[String]) -> Option<String> {
    lines.iter().find_map(|line| parse_string_assignment(line, "id"))
}

fn parse_string_assignment(line: &str, key: &str) -> Option<String> {
    let code = strip_comment(line).trim();
    let table: toml::Table = code.parse().ok()?;
    table.get(key)?.as_str().map(str::to_string)
}

fn find_and_rewrite_enabled(lines: &[String], enabled: bool) -> Option<(usize, String)> {
    for (idx, line) in lines.iter().enumerate() {
        let (code, comment) = split_comment(line);
        let Some((lhs, rhs)) = code.split_once('=') else {
            continue;
        };
        if lhs.trim() != "enabled" {
            continue;
        }
        let value = rhs.trim();
        if value != "true" && value != "false" {
            continue;
        }
        let trailing_before_comment = &rhs[rhs.find(value)? + value.len()..];
        let leading_after_eq = &rhs[..rhs.find(value)?];
        let new_val = if enabled { "true" } else { "false" };
        let rewritten = format!("{lhs}={leading_after_eq}{new_val}{trailing_before_comment}{comment}");
        return Some((idx, rewritten));
    }
    None
}

fn leading_whitespace(line: &str) -> &str {
    let end = line.len() - line.trim_start().len();
    &line[..end]
}

fn strip_comment(line: &str) -> &str {
    split_comment(line).0
}

/// Splits a TOML line into `(code, comment)` while ignoring `#` inside single or double quotes.
fn split_comment(line: &str) -> (&str, &str) {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return (&line[..i], &line[i..]),
                _ => {}
            }
        }
    }
    (line, "")
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const SAMPLE: &str = r#"# Top comment stays intact
[organization]
name = "acme"
url = "https://github.com/acme"

[[hosts]]
id = "node-1"
kind = "node"
platform = "linux-x64"
ssh = "node-1.example.ts.net"
root = "~/gh-runners/acme"
service_mode = "systemd"
enabled = false # paused during setup

[[hosts]]
id = "node-2"
kind = "node"
platform = "linux-x64"
ssh = "node-2.example.ts.net"
root = "~/gh-runners/acme"
service_mode = "systemd"
"#;

    #[test]
    fn enables_disabled_host_preserving_comments() {
        let env = HashMap::new();
        let out = set_host_enabled_in_toml(SAMPLE, "node-1", true, &env).unwrap();
        assert!(out.contains("# Top comment stays intact"));
        assert!(out.contains("enabled = true # paused during setup"));
        let parsed = parse_inventory(&out, &env).unwrap();
        assert!(parsed.hosts[0].enabled);
        assert!(parsed.hosts[1].enabled);
    }

    #[test]
    fn disables_host_without_explicit_enabled_key() {
        let env = HashMap::new();
        let out = set_host_enabled_in_toml(SAMPLE, "node-2", false, &env).unwrap();
        assert!(out.contains("id = \"node-2\"\nenabled = false\n"));
        let parsed = parse_inventory(&out, &env).unwrap();
        assert!(!parsed.hosts[0].enabled);
        assert!(!parsed.hosts[1].enabled);
    }

    #[test]
    fn refuses_unknown_host() {
        let err = set_host_enabled_in_toml(SAMPLE, "missing", true, &HashMap::new()).unwrap_err();
        assert!(err.0.contains("missing"));
    }

    proptest! {
        #[test]
        fn flipping_enabled_is_idempotent_and_touches_only_target(
            initial in proptest::collection::vec(any::<bool>(), 1..=5),
            target_idx in 0usize..5,
            next in any::<bool>(),
        ) {
            let idx = target_idx % initial.len();
            let mut doc = String::from("[organization]\nname = \"acme\"\nurl = \"https://github.com/acme\"\n\n");
            for (i, &en) in initial.iter().enumerate() {
                doc.push_str(&format!(
                    "# comment for host-{i}\n[[hosts]]\nid = \"host-{i}\"\nplatform = \"linux-x64\"\nssh = \"host-{i}.example.ts.net\"\nroot = \"~/gh-runners/acme\"\nservice_mode = \"systemd\"\n"
                ));
                if !en {
                    doc.push_str("enabled = false # kept\n");
                }
                doc.push('\n');
            }
            let env = HashMap::new();
            let target_id = format!("host-{idx}");
            let once = set_host_enabled_in_toml(&doc, &target_id, next, &env).unwrap();
            let twice = set_host_enabled_in_toml(&once, &target_id, next, &env).unwrap();
            prop_assert_eq!(&once, &twice);
            let parsed = parse_inventory(&once, &env).unwrap();
            for (i, &en) in initial.iter().enumerate() {
                let want = if i == idx { next } else { en };
                prop_assert_eq!(parsed.hosts[i].enabled, want);
                let comment = format!("# comment for host-{i}");
                prop_assert!(once.contains(&comment));
            }
        }
    }
}
