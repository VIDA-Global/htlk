-- Layout 22. Journal ordinals remain stable when SQLite rebuilds a file.
CREATE TABLE journal (
    entry INTEGER PRIMARY KEY,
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
    UNIQUE(run_id,sequence)
) STRICT;
CREATE TABLE record_heads (
    record_number INTEGER PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    family TEXT NOT NULL,
    record_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision >= 1),
    final INTEGER NOT NULL CHECK(final IN (0,1)),
    payload_digest TEXT NOT NULL,
    {location},
    UNIQUE(run_id,family,record_id)
) STRICT;

-- Each subquery runs only when its value is selected. A missing or foreign
-- event cannot turn into an unrelated checkpoint with the same digest.
CREATE VIEW records AS
    SELECT h.run_id,h.family,h.record_id,h.revision,h.final,
           CASE WHEN h.event_id IS NULL THEN
             (SELECT payload FROM checkpoint_payloads p WHERE p.payload_digest=h.payload_digest)
           ELSE
             (SELECT htlk_checkpoint(j.payload,h.payload_start,h.payload_size,h.payload_digest)
              FROM journal j WHERE j.entry=h.event_id AND j.run_id=h.run_id
              AND j.sequence=h.event_sequence AND j.event_type='records_committed')
           END AS payload,h.payload_digest
    FROM record_heads h;

CREATE VIEW pinned_values AS
    SELECT c.record_number,c.position,c.revision,c.final,
           CASE WHEN c.event_id IS NULL THEN
             (SELECT payload FROM checkpoint_payloads p WHERE p.payload_digest=c.payload_digest)
           ELSE
             (SELECT htlk_checkpoint(j.payload,c.payload_start,c.payload_size,c.payload_digest)
              FROM journal j JOIN record_heads h ON h.record_number=c.record_number
              WHERE j.entry=c.event_id AND j.run_id=h.run_id AND j.sequence=c.event_sequence
              AND j.sequence<=c.sequence AND j.event_type='records_committed')
           END AS payload
    FROM inspection_changes c;
