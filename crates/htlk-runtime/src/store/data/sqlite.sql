CREATE TABLE data_identity (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    namespace TEXT NOT NULL
) STRICT;
INSERT INTO data_identity VALUES(1,lower(hex(randomblob(16))));
CREATE TABLE start_assignments (
    address TEXT PRIMARY KEY,
    scope BLOB NOT NULL,
    owner TEXT NOT NULL
) STRICT;
CREATE TABLE report_offsets (
    owner TEXT PRIMARY KEY,
    through_change INTEGER NOT NULL CHECK(through_change>=0)
) STRICT;
CREATE TABLE run_summaries (
    run_id TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK(sequence>0),
    status TEXT NOT NULL CHECK(status IN ('running','succeeded','failed','cancelled'))
) STRICT;
