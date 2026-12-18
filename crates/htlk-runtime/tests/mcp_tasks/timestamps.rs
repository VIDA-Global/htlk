use super::*;

fn observation(created: &str, updated: &str) -> Result<McpTaskState, McpTaskError> {
    let raw = format!(
        r#"{{"taskId":"clock","status":"working","createdAt":"{created}","lastUpdatedAt":"{updated}","ttl":100}}"#
    );
    McpTaskState::from_document(document(&raw), &Limits::default())
}

#[test]
fn ordering_normalizes_offsets_and_preserves_subnanosecond_differences() {
    let start = "2024-03-01T00:00:00.1Z";
    let earlier = observation(start, "2024-03-01T00:00:00.1000000001Z").unwrap();
    let later = observation(
        "2024-02-29T18:30:00.100-05:30",
        "2024-03-01T05:30:00.1000000002+05:30",
    )
    .unwrap();
    earlier.validate_successor(&later).unwrap();
    assert_eq!(
        later.validate_successor(&earlier),
        Err(McpTaskError::InvalidTransition)
    );
    assert_eq!(
        observation(start, "2024-03-01T00:00:00.0999999999Z").unwrap_err(),
        McpTaskError::InvalidResponse
    );
}

#[test]
fn invalid_calendar_layout_and_zone_fields_cannot_be_observed_as_task_time() {
    let valid = "2000-02-29T23:59:59Z";
    observation(valid, valid).unwrap();
    for invalid in [
        "2000-02-29T23:59:59é",
        "2000-02-29",
        "2000/02-29T23:59:59Z",
        "2000-02/29T23:59:59Z",
        "2000-02-29 23:59:59Z",
        "2000-02-29T23-59:59Z",
        "2000-02-29T23:59-59Z",
        "200x-02-29T23:59:59Z",
        "1900-02-29T23:59:59Z",
        "2000-02-29T23:60:00Z",
        "2000-02-29T23:59:61Z",
        "2000-02-29T23:59:59.Z",
        "2000-02-29T23:59:59-00:60",
        "2000-02-29T23:59:59+24:00",
    ] {
        assert_eq!(
            observation(invalid, invalid).unwrap_err(),
            McpTaskError::InvalidResponse,
            "{invalid}"
        );
    }
}
