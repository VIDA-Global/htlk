use super::sse::{Decoder, Event};
use super::*;

fn decode(input: &[u8], maximum: usize) -> Result<Vec<Event>, RuntimeFailure> {
    let mut decoder = Decoder::new(maximum);
    let mut events = Vec::new();
    for &byte in input {
        if let Some(event) = decoder.byte(byte)? {
            events.push(event);
        }
    }
    decoder.finish()?;
    Ok(events)
}

#[test]
fn malformed_resume_fields_do_not_replace_valid_event_metadata() {
    let stream = concat!(
        "\u{feff}id: cursor\r\nretry: 007\r\n: comment\r\n",
        "id: skip\0me\nretry:\nretry: +30\nretry: 90s\n",
        "data: first\rdata:  second\r\r",
        "id:\nretry: 0\ndata: next\n\n",
        "data: unfinished\n",
    );
    let events = decode(stream.as_bytes(), stream.len()).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].id.as_deref(), Some("cursor"));
    assert_eq!(events[0].retry, Some(7));
    assert_eq!(events[0].data, b"first\n second");
    assert_eq!(events[1].id.as_deref(), Some(""));
    assert_eq!(events[1].retry, Some(0));
    assert_eq!(events[1].data, b"next");
}

#[test]
fn frame_budget_resets_only_at_the_event_boundary_and_counts_utf8_bytes() {
    let frame = "data: π\n\n";
    let events = decode(frame.repeat(3).as_bytes(), frame.len()).unwrap();
    assert_eq!(events.len(), 3);
    assert!(events.iter().all(|event| event.data == "π".as_bytes()));
    for (bytes, maximum) in [
        (frame.as_bytes(), frame.len() - 1),
        (b"retry: 18446744073709551616\n\n", 64),
        (b"data: \xff\n\n", 64),
        (b"data: \xff", 64),
    ] {
        assert_eq!(
            decode(bytes, maximum).err().unwrap().code(),
            FailureCode::McpProtocol
        );
    }
    assert!(decode(b"data: \xcf", 64).unwrap().is_empty());
}
