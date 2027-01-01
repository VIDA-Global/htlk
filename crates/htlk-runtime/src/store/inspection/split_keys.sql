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
CREATE INDEX inspection_record_page ON record_heads(run_id,family,record_number);
CREATE TRIGGER stable_record_identity
BEFORE UPDATE OF record_number,run_id,family,record_id ON record_heads
BEGIN
    SELECT RAISE(ABORT, 'immutable record identity');
END;
-- Historical contents always come from inspection_changes. Only the key
-- is shared. The indexed first version supplies the original creation pin.
CREATE VIEW inspection_record_keys AS
    SELECT h.record_number,h.run_id,h.family,h.record_id,
           (SELECT c.position FROM inspection_changes c
            WHERE c.record_number=h.record_number ORDER BY c.position LIMIT 1) AS created_position
    FROM record_heads h;
