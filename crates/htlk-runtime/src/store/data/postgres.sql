CREATE TABLE htlk_metadata (
    singleton BIGINT PRIMARY KEY CHECK(singleton=1),
    application TEXT NOT NULL,
    version BIGINT NOT NULL,
    layout_digest TEXT NOT NULL
);
-- Reject oversized projected fields before they reach the client.
CREATE FUNCTION htlk_field(value BYTEA, maximum BIGINT) RETURNS BYTEA
LANGUAGE plpgsql IMMUTABLE STRICT AS $$ BEGIN
    IF octet_length(value)>maximum THEN RAISE EXCEPTION 'oversized data field' USING ERRCODE='22001'; END IF;
    RETURN value;
END $$;
CREATE FUNCTION htlk_field(value TEXT, maximum BIGINT) RETURNS TEXT
LANGUAGE plpgsql IMMUTABLE STRICT AS $$ BEGIN
    IF octet_length(value)>maximum THEN RAISE EXCEPTION 'oversized data field' USING ERRCODE='22001'; END IF;
    RETURN value;
END $$;
CREATE FUNCTION htlk_field(value BIGINT, maximum BIGINT) RETURNS BIGINT
LANGUAGE sql IMMUTABLE STRICT AS $$ SELECT value $$;
CREATE TABLE data_identity (
    singleton BIGINT PRIMARY KEY CHECK(singleton=1),
    namespace TEXT NOT NULL
);
INSERT INTO data_identity VALUES(1,replace(gen_random_uuid()::text,'-',''));
CREATE TABLE graphs (
    fingerprint TEXT COLLATE "C" PRIMARY KEY,
    graph_id BYTEA NOT NULL,
    envelope BYTEA NOT NULL
);
CREATE TABLE graph_provenance (
    fingerprint TEXT COLLATE "C" NOT NULL REFERENCES graphs(fingerprint),
    provenance_digest TEXT COLLATE "C" NOT NULL,
    payload BYTEA NOT NULL,
    PRIMARY KEY(fingerprint,provenance_digest)
);
CREATE TABLE start_assignments (
    address TEXT COLLATE "C" PRIMARY KEY,
    scope BYTEA NOT NULL,
    owner TEXT COLLATE "C" NOT NULL
);
CREATE TABLE report_offsets (
    owner TEXT COLLATE "C" PRIMARY KEY,
    through_change BIGINT NOT NULL CHECK(through_change>=0)
);
CREATE TABLE run_summaries (
    run_id TEXT COLLATE "C" PRIMARY KEY,
    owner TEXT COLLATE "C" NOT NULL,
    sequence BIGINT NOT NULL CHECK(sequence>0),
    status TEXT NOT NULL CHECK(status IN ('running','succeeded','failed','cancelled'))
);
