use super::*;

fn state(created: &str, updated: &str, status: &str) -> Result<McpTaskState, McpTaskError> {
    let limits = &Limits::default();
    let raw = format!(
        r#"{{"taskId":"clock","createdAt":"{created}","lastUpdatedAt":"{updated}","status":"{status}","ttl":750,"pollInterval":10}}"#
    );
    McpTaskState::from_document(JsonDocument::new(raw.as_bytes(), limits).unwrap(), limits)
}

#[test]
fn retention_is_anchored_to_utc_creation_and_never_extended_by_polling_or_clock_skew() {
    for (created, epoch_ms) in [
        ("1970-01-01T00:00:00Z", 0),
        ("1969-12-31T18:30:00-05:30", 0),
        ("1970-01-01T23:59:00+23:59", 0),
        ("2000-02-29T00:00:00.123456789Z", 951_782_400_123),
        ("2000-02-29T23:59:59.999Z", 951_868_799_999),
        ("2038-01-19T03:14:08Z", 2_147_483_648_000),
        ("2100-03-01T00:00:00Z", 4_107_542_400_000),
    ] {
        let task = state(created, created, "working").unwrap();
        assert_eq!(task.poll_interval_ms(), Some(10));
        for (elapsed, left) in [(-1, 750), (0, 750), (1, 749), (749, 1), (750, 0), (751, 0)] {
            assert_eq!(
                task.remaining_ttl_ms(epoch_ms + elapsed),
                Some(left),
                "{created}"
            );
        }
    }
}

#[test]
fn equal_wire_instants_allow_status_changes_but_subnanosecond_regression_does_not() {
    let start = "2024-02-29T23:59:59.9Z";
    let local = "2024-03-01T05:29:59.900+05:30";
    let first = state(start, start, "working").unwrap();
    let pending = state(local, local, "input_required").unwrap();
    first.validate_successor(&pending).unwrap();
    let last = state(local, "2024-02-29T23:59:59.9000000001Z", "completed").unwrap();
    pending.validate_successor(&last).unwrap();
    let older = state(start, start, "completed").unwrap();
    assert_eq!(
        last.validate_successor(&older),
        Err(McpTaskError::InvalidTransition)
    );
    for status in ["completed", "failed", "cancelled"] {
        let final_task = state(start, start, status).unwrap();
        final_task.validate_successor(&final_task).unwrap();
        assert_eq!(
            final_task.validate_successor(&first),
            Err(McpTaskError::InvalidTransition)
        );
    }
}

#[test]
fn task_updates_can_change_polling_but_not_creation_identity_or_retention() {
    let limits = &Limits::default();
    let original = r#"{"taskId":"opaque-secret","status":"working","statusMessage":"private-message","createdAt":"2024-01-01T00:00:00Z","lastUpdatedAt":"2024-01-01T00:00:01Z","ttl":null,"pollInterval":0}"#;
    let decode = |text: &str| {
        McpTaskState::from_document(JsonDocument::new(text.as_bytes(), limits).unwrap(), limits)
    };
    let task = decode(original).unwrap();
    assert_eq!(task.remaining_ttl_ms(i64::MAX), None);
    assert_eq!(task.poll_interval_ms(), Some(0));
    let debug = format!("{task:?}");
    assert!(debug.contains("Working"));
    assert!(!debug.contains("opaque-secret") && !debug.contains("private-message"));
    let updated = decode(&original.replace("Interval\":0", "Interval\":12")).unwrap();
    task.validate_successor(&updated).unwrap();
    assert_eq!(updated.poll_interval_ms(), Some(12));
    for change in [
        original.replace("opaque-secret", "different"),
        original.replace("00:00:00Z", "00:00:00.1Z"),
        original.replace("null", "0"),
        original.replace("00:00:01Z", "00:00:00.9Z"),
    ] {
        let next = decode(&change).unwrap();
        assert_eq!(
            task.validate_successor(&next),
            Err(McpTaskError::InvalidTransition)
        );
    }
    for invalid in [
        original.replace("00:00:01Z", "00:00:00+00:01"),
        original.replace("null", "-1"),
        original.replace("Interval\":0", "Interval\":-1"),
    ] {
        assert_eq!(decode(&invalid).unwrap_err(), McpTaskError::InvalidResponse);
    }
}

#[test]
fn calendar_boundaries_and_zone_syntax_are_checked_before_a_task_can_be_retained() {
    for (year, month, last) in [
        (1900, 2, 28),
        (2000, 2, 29),
        (2001, 2, 28),
        (2024, 2, 29),
        (2024, 4, 30),
        (2024, 6, 30),
        (2024, 9, 30),
        (2024, 11, 30),
        (2024, 12, 31),
    ] {
        let date = |day| format!("{year}-{month:02}-{day:02}T23:59:59Z");
        let valid = date(last);
        state(&valid, &valid, "working").unwrap();
        assert_eq!(
            state(&valid, &date(last + 1), "working").unwrap_err(),
            McpTaskError::InvalidResponse
        );
    }
    let valid = "2024-01-01T00:00:00Z";
    for (at, replacement) in [
        (0, "x"),
        (4, "/"),
        (5, "13"),
        (7, "/"),
        (8, "00"),
        (10, " "),
        (11, "24"),
        (13, "-"),
        (14, "60"),
        (16, "-"),
        (17, "61"),
        (19, "."),
        (19, ".Z"),
        (19, "é"),
        (19, "+24:00"),
        (19, "-00:60"),
        (19, "+0000"),
    ] {
        let mut invalid = valid.to_owned();
        invalid.replace_range(at..(at + replacement.len()).min(valid.len()), replacement);
        assert_eq!(
            state(&invalid, &invalid, "working").unwrap_err(),
            McpTaskError::InvalidResponse,
            "{invalid}"
        );
    }
}
