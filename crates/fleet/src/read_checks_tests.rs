use proptest::prelude::*;
use serde_json::json;

use super::*;

const WORDS: [&str; 8] = [
    "healthy",
    "fault",
    "match",
    "drift",
    "unknown",
    "stale",
    "denied",
    "unavailable",
];

fn document(check: &str, row: &serde_json::Value) -> String {
    json!({"schema": SCHEMA, "at": "2026-03-01T10:00:00Z", "replies": ["private"], "machines": {"east": {check: row}}})
        .to_string()
}

fn only(text: &str) -> Result<MachineChecks, String> {
    parse(text).map(|(_, mut machines)| machines.remove(0))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// Only `healthy` and `match` ever read clean, each only for its own check.
    #[test]
    fn nothing_but_a_clean_word_reads_clean(health in any::<bool>(), word in prop::sample::select(WORDS.to_vec()), unread in 0u32..3, only_unread in any::<bool>(), ended in any::<bool>()) {
        let check = if health { "health" } else { "config" };
        let row = json!({"state": word, "detail": "why", "unread": unread, "only_unread": only_unread, "at": ended.then_some("2026-03-01T09:00:00Z")});
        let foreign = if health { ["match", "drift"] } else { ["healthy", "fault"] };
        let read = only(&document(check, &row));
        if foreign.contains(&word) {
            prop_assert!(read.is_err());
            return Ok(());
        }
        let read = read.unwrap();
        let result = if health { read.health } else { read.config }.unwrap();
        let whole = unread == 0 && !only_unread && ended;
        prop_assert_eq!(result.state == CheckState::Clean, matches!(word, "healthy" | "match") && whole);
        prop_assert_eq!(result.state == CheckState::Found, matches!(word, "fault" | "drift"));
        prop_assert_eq!(result.state == CheckState::PartlyRead, !health && word == "unknown" && only_unread && unread > 0);
        let contradicts = matches!(word, "healthy" | "match") && !whole;
        prop_assert_eq!(result.state == CheckState::Unknown && result.detail != "why", contradicts);
    }

    /// A file cut off while it was being written is an error, never a shorter fleet.
    #[test]
    fn a_cut_off_answer_is_refused(cut in 0usize..200) {
        let text = document("health", &json!({"state": "healthy"}));
        prop_assume!(cut < text.len());
        prop_assert!(parse(&text[..cut]).is_err());
    }
}

#[test]
fn a_result_without_an_end_carries_the_time_it_was_asked_then_the_answers() {
    let asked = only(&document(
        "health",
        &json!({"state": "denied", "asked": "2026-03-01T09:30:00Z"}),
    ));
    assert_eq!(
        asked.unwrap().health.unwrap().at.to_rfc3339(),
        "2026-03-01T09:30:00+00:00"
    );
    let never = only(&document(
        "health",
        &json!({"state": "unknown", "detail": "never asked"}),
    ));
    assert_eq!(
        never.unwrap().health.unwrap().at.to_rfc3339(),
        "2026-03-01T10:00:00+00:00"
    );
}

#[test]
fn a_missing_file_is_missing_and_a_damaged_or_foreign_one_is_an_error() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE_NAME);
    assert!(matches!(read_view(&path), Ok(ChecksView::Missing { .. })));
    for text in [
        "",
        "{}",
        r#"{"schema": "other/v1", "at": "2026-03-01T10:00:00Z", "machines": {}}"#,
    ] {
        std::fs::write(&path, text).unwrap();
        assert!(read_view(&path).unwrap_err().contains("can't be used"));
    }
}

#[test]
fn nothing_private_from_the_file_leaves_the_parser() {
    let row =
        json!({"state": "healthy", "ran": "bun /private/path", "on": "private-host", "at": "2026-03-01T09:00:00Z"});
    let shown = serde_json::to_string(&only(&document("health", &row)).unwrap()).unwrap();
    assert!(!shown.contains("private"), "{shown}");
}

/// The page drops an answer whose number is not the one on screen, so demo and live results never mix.
#[test]
fn an_answer_carries_the_settings_it_was_read_under() {
    let folder = tempfile::tempdir().unwrap();
    let engine = crate::engine::Engine::load(
        folder.path().join("config.json"),
        std::sync::Arc::new(crate::engine::MemorySecrets::default()),
    )
    .unwrap();
    engine.set_demo_mode(true).unwrap();
    let read = engine.read_checks().unwrap();
    assert_eq!(read.settings_revision, engine.view().settings_revision);
    assert!(matches!(read.view, ChecksView::Read { .. }));
}
