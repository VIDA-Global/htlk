CREATE TABLE journal (
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    sequence INTEGER NOT NULL CHECK(sequence >= 1),
    event_type TEXT NOT NULL,
    record_version TEXT NOT NULL CHECK(record_version = '0.1'),
    actor TEXT NOT NULL,
    timestamp_ms INTEGER NOT NULL CHECK(timestamp_ms >= 0),
    causation TEXT NOT NULL,
    command_id TEXT,
    payload BLOB NOT NULL,
    pure_receipt INTEGER NOT NULL DEFAULT 0 CHECK(pure_receipt IN (0,1) AND (pure_receipt=0 OR (event_type='records_committed' AND command_id IS NOT NULL))),
    PRIMARY KEY(run_id,sequence)
) STRICT;
CREATE VIEW records AS
    SELECT h.run_id,h.family,h.record_id,h.revision,h.final,p.payload,h.payload_digest
    FROM record_heads h LEFT JOIN checkpoint_payloads p USING(payload_digest);
