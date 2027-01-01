CREATE TABLE record_heads (
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    family TEXT NOT NULL,
    record_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision >= 1),
    final INTEGER NOT NULL CHECK(final IN (0,1)),
    payload_digest TEXT NOT NULL REFERENCES checkpoint_payloads(payload_digest),
    PRIMARY KEY(run_id,family,record_id)
) STRICT;
