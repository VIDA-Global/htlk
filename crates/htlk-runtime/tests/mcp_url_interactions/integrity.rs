use super::*;
use rusqlite::params;

fn callback(fixture: &Fixture) -> Digest {
    actix::System::new().block_on(async {
        let store = SqliteStore::open(&fixture.path.0, StoreConfig::default())
            .await
            .unwrap();
        let url = request("consent");
        let params = std::str::from_utf8(url.params().as_bytes()).unwrap();
        let raw = format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"elicitation/create","params":{params}}}"#
        );
        let ingress = McpInteractionIngress {
            session: fixture.session,
            request: raw.into_bytes(),
            labels: labels("callback"),
            deadline_ms: 900,
            now_ms: 40,
            maximum_records: 16,
        };
        let record = store
            .receive_mcp_interaction(&fixture.owner, ingress)
            .await
            .unwrap();
        let address = McpUrlCallback {
            server: fixture.server,
            session: fixture.session,
            callback: record.id,
        };
        let id = store
            .track_mcp_url_callback(&fixture.owner, address, 41, 16)
            .await
            .unwrap();
        store.close().await.unwrap();
        id
    })
}

fn reply(db: &Db, raw: &str) {
    let bytes = raw.as_bytes();
    db.execute(
        "UPDATE mcp_interactions SET reply=?1,reply_digest=?2",
        params![bytes, hash_bytes(bytes).to_string()],
    )
    .unwrap();
}

fn corrupt(db: &Db, fixture: &Fixture, id: Digest) {
    assert!(matches!(
        state::inspect(db, fixture.scope(), id, &Limits::default()),
        Err(StoreError::Corrupt)
    ));
    assert!(matches!(inspect(fixture, id), Err(StoreError::Corrupt)));
}

fn inspect(fixture: &Fixture, id: Digest) -> Result<McpStoredUrlInteraction, StoreError> {
    actix::System::new().block_on(async {
        let store = SqliteStore::open(&fixture.path.0, StoreConfig::default())
            .await
            .unwrap();
        let result = store
            .mcp_url_interaction(&fixture.owner, fixture.server, fixture.session, id)
            .await;
        store.close().await.unwrap();
        result
    })
}

#[test]
fn neither_missing_nor_error_replies_can_borrow_an_independent_consent_receipt() {
    let fixture = Fixture::new();
    let id = callback(&fixture);
    let db = fixture.path.connect();
    db.pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    for error in [false, true] {
        if error {
            reply(
                &db,
                r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32603,"message":"failed"}}"#,
            );
        }
        let result = br#"{"action":"accept"}"#;
        db.execute(
            "UPDATE mcp_url_interactions SET consent='accept',result=?1,result_digest=?2",
            params![result.as_slice(), hash_bytes(result).to_string()],
        )
        .unwrap();
        corrupt(&db, &fixture, id);
        db.execute(
            "UPDATE mcp_url_interactions SET consent='pending',result=NULL,result_digest=NULL",
            [],
        )
        .unwrap();
        assert_eq!(
            inspect(&fixture, id).unwrap().consent,
            McpUrlConsent::Pending
        );
    }
}

#[test]
fn recomputed_digests_cannot_rebind_callback_parameters_or_reply_envelopes() {
    let fixture = Fixture::new();
    let id = callback(&fixture);
    let db = fixture.path.connect();
    db.pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    for raw in [
        "null",
        r#"{"id":7,"result":{"action":"accept"}}"#,
        r#"{"jsonrpc":"2.0","id":"7","result":{"action":"accept"}}"#,
        r#"{"jsonrpc":"2.0","id":7,"method":"other","result":{"action":"accept"}}"#,
        r#"{"jsonrpc":"2.0","id":7,"error":{},"result":{"action":"accept"}}"#,
        r#"{"jsonrpc":"2.0","id":7,"result":{"action":"accept","content":{}}}"#,
    ] {
        reply(&db, raw);
        corrupt(&db, &fixture, id);
    }
    reply(
        &db,
        r#"{"jsonrpc":"2.0","id":7,"result":{"action":"accept"}}"#,
    );
    db.execute_batch(
        "CREATE TEMP TABLE saved AS SELECT request,request_digest,raw_digest FROM mcp_interactions",
    )
    .unwrap();
    for raw in [
        "[]".to_owned(),
        r#"{"method":"roots/list"}"#.into(),
        format!(
            r#"{{"method":"elicitation/create","params":{}}}"#,
            std::str::from_utf8(request("different").params().as_bytes()).unwrap()
        ),
    ] {
        db.execute(
            "UPDATE mcp_interactions SET request=?1,request_digest=?2,raw_digest=?3",
            params![
                raw.as_bytes(),
                doc(&raw).digest().to_string(),
                hash_bytes(raw.as_bytes()).to_string()
            ],
        )
        .unwrap();
        corrupt(&db, &fixture, id);
    }
    db.execute_batch(
        "UPDATE mcp_interactions SET (request,request_digest,raw_digest)=(SELECT * FROM saved)",
    )
    .unwrap();
    assert_eq!(
        inspect(&fixture, id).unwrap().consent,
        McpUrlConsent::Accepted
    );
}

#[test]
fn stored_url_and_callback_evidence_requires_paired_bytes_and_exact_hashes() {
    let fixture = Fixture::new();
    let id = callback(&fixture);
    let db = fixture.path.connect();
    db.pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    db.execute_batch(
        "CREATE TEMP TABLE original AS SELECT raw_digest,request_digest FROM mcp_interactions;
        CREATE TEMP TABLE url AS SELECT params,params_digest FROM mcp_url_interactions",
    )
    .unwrap();
    for change in [
        "mcp_interactions SET raw_digest='bad'",
        "mcp_interactions SET request_digest='bad'",
        "mcp_interactions SET reply_digest='bad'",
        "mcp_interactions SET reply=x'00'",
        "mcp_url_interactions SET params_digest='bad'",
        "mcp_url_interactions SET result_digest='bad'",
        "mcp_url_interactions SET consent='accept'",
        "mcp_url_interactions SET result=x'00'",
    ] {
        db.execute(&format!("UPDATE {change}"), []).unwrap();
        corrupt(&db, &fixture, id);
        db.execute_batch("UPDATE mcp_interactions SET (raw_digest,request_digest)=(SELECT * FROM original),reply=NULL,reply_digest=NULL;
            UPDATE mcp_url_interactions SET params_digest=(SELECT params_digest FROM url),result=NULL,result_digest=NULL,consent='pending'").unwrap();
    }
    let other = request("other");
    db.execute(
        "UPDATE mcp_url_interactions SET params=?1,params_digest=?2",
        params![
            other.params().as_bytes(),
            other.params().digest().to_string()
        ],
    )
    .unwrap();
    corrupt(&db, &fixture, id);
    db.execute_batch("UPDATE mcp_url_interactions SET (params,params_digest)=(SELECT * FROM url)")
        .unwrap();
    let result = br#"{"action":"decline"}"#;
    db.execute(
        "UPDATE mcp_url_interactions SET result=?1,result_digest=?2,consent='accept'",
        params![result.as_slice(), hash_bytes(result).to_string()],
    )
    .unwrap();
    corrupt(&db, &fixture, id);
}
