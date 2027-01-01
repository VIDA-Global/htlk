event_id INTEGER REFERENCES journal(entry),
    event_sequence INTEGER,
    payload_start INTEGER,
    payload_size INTEGER,
    fallback TEXT GENERATED ALWAYS AS (CASE WHEN event_id IS NULL THEN payload_digest END) VIRTUAL
        REFERENCES checkpoint_payloads(payload_digest),
    CHECK((event_id IS NULL AND event_sequence IS NULL AND payload_start IS NULL AND payload_size IS NULL)
       OR (event_id IS NOT NULL AND event_sequence IS NOT NULL AND event_sequence>0
           AND payload_start IS NOT NULL AND payload_start>=0 AND payload_size IS NOT NULL AND payload_size>0))
