CREATE TABLE inspection_record_keys (
    record_number INTEGER PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    family TEXT NOT NULL,
    record_id TEXT NOT NULL,
    created_position INTEGER NOT NULL,
    UNIQUE(run_id,family,record_id)
) STRICT;
CREATE INDEX inspection_record_page ON inspection_record_keys(run_id,family,record_number);
