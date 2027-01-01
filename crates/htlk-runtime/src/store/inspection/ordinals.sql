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
