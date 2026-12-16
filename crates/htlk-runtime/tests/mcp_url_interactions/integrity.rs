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
}

#[test]
fn neither_missing_nor_error_replies_can_borrow_an_independent_consent_receipt() {
    let fixture = Fixture::new();
    let id = callback(&fixture);
    let mut db = fixture.path.connect();
    db.pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    for error in [false, true] {
        if error {
            reply(
                &db,
                r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32603,"message":"failed"}}"#,
            );
        }
        let tx = db.transaction().unwrap();
        let result = br#"{"action":"accept"}"#;
        tx.execute(
            "UPDATE mcp_url_interactions SET consent='accept',result=?1,result_digest=?2",
            params![result.as_slice(), hash_bytes(result).to_string()],
        )
        .unwrap();
        corrupt(&tx, &fixture, id);
        tx.rollback().unwrap();
        assert_eq!(
            state::inspect(&db, fixture.scope(), id, &Limits::default())
                .unwrap()
                .consent,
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
    for raw in [
        "[]".to_owned(),
        r#"{"method":"roots/list"}"#.into(),
        format!(
            r#"{{"method":"elicitation/create","params":{}}}"#,
            std::str::from_utf8(request("different").params().as_bytes()).unwrap()
        ),
    ] {
        let tx = db.unchecked_transaction().unwrap();
        tx.execute(
            "UPDATE mcp_interactions SET request=?1,request_digest=?2,raw_digest=?3",
            params![
                raw.as_bytes(),
                doc(&raw).digest().to_string(),
                hash_bytes(raw.as_bytes()).to_string()
            ],
        )
        .unwrap();
        corrupt(&tx, &fixture, id);
    }
    assert_eq!(
        state::inspect(&db, fixture.scope(), id, &Limits::default())
            .unwrap()
            .consent,
        McpUrlConsent::Accepted
    );
}

#[test]
fn stored_url_and_callback_evidence_requires_paired_bytes_and_exact_hashes() {
    let fixture = Fixture::new();
    let id = callback(&fixture);
    let mut db = fixture.path.connect();
    db.pragma_update(None, "ignore_check_constraints", true)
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
        let tx = db.transaction().unwrap();
        tx.execute(&format!("UPDATE {change}"), []).unwrap();
        corrupt(&tx, &fixture, id);
    }
    let other = request("other");
    let tx = db.transaction().unwrap();
    tx.execute(
        "UPDATE mcp_url_interactions SET params=?1,params_digest=?2",
        params![
            other.params().as_bytes(),
            other.params().digest().to_string()
        ],
    )
    .unwrap();
    corrupt(&tx, &fixture, id);
    tx.rollback().unwrap();
    let result = br#"{"action":"decline"}"#;
    db.execute(
        "UPDATE mcp_url_interactions SET result=?1,result_digest=?2,consent='accept'",
        params![result.as_slice(), hash_bytes(result).to_string()],
    )
    .unwrap();
    corrupt(&db, &fixture, id);
}
