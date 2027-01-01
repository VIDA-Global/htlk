-- Split SQLite layout 21. Allocate the ordinal on the first write, in the
-- same transaction as journal publication. Revisions only update the payload
-- and flags. The explicit integer primary key also survives VACUUM.
CREATE TABLE record_heads (
    record_number INTEGER PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    family TEXT NOT NULL,
    record_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision >= 1),
    final INTEGER NOT NULL CHECK(final IN (0,1)),
    payload_digest TEXT NOT NULL REFERENCES checkpoint_payloads(payload_digest),
    UNIQUE(run_id,family,record_id)
) STRICT;
