//! The trusted host's saved response cannot repair inconsistent graph authority.
use super::*;
use htlk::runtime::mcp::client::McpRpcError;
use htlk_executable::digest::hash_bytes;

struct Takeover {
    root: String,
    config: PostgresConfig,
    runtime: Runtime,
    lease: RunLease,
    attempt: McpGraphAttempt,
    raw: Vec<u8>,
}

impl Takeover {
    async fn reject_response(&self, outcome: McpOutcome, protocol_error: Option<McpRpcError>) {
        let saved = McpSavedGraphResponse {
            attempt: self.attempt.clone(),
            outcome,
            protocol_error,
        };
        let error = self
            .runtime
            .recover_graph_mcp_response(&recovery_host(), &self.lease, saved)
            .await
            .unwrap_err();
        assert_eq!(error.code(), FailureCode::McpProtocol);
    }

    async fn check_delivery(&self) {
        for delivery in [McpDelivery::NotSent, McpDelivery::PossiblySent] {
            self.reject_response(
                McpOutcome {
                    delivery,
                    result: Ok(self.raw.clone()),
                },
                None,
            )
            .await;
        }
        let success = |raw| McpOutcome {
            delivery: McpDelivery::ResponseReceived,
            result: Ok(raw),
        };
        let limits = Limits::default();
        self.reject_response(success(vec![0; limits.max_document_bytes / 8 + 1]), None)
            .await;
        let error = McpRpcError::from_bytes(
            br#"{"code":-32000,"message":"conflicting evidence"}"#,
            &limits,
        )
        .unwrap();
        self.reject_response(success(self.raw.clone()), Some(error))
            .await;
        let mut raw = br#"{"code":-32001,"message":"oversized"}"#.to_vec();
        raw.resize(limits.max_document_bytes / 8 + 1, b' ');
        let oversized = McpRpcError::from_bytes(&raw, &limits).unwrap();
        let failure = McpOutcome {
            delivery: McpDelivery::ResponseReceived,
            result: Err(RuntimeFailure::new(FailureCode::McpProtocol)),
        };
        self.reject_response(failure, Some(oversized)).await;
    }

    async fn reject_change(&self, family: &'static str, name: &'static str, value: Value) {
        let config = self.config.clone();
        let origin = &self.attempt.origin;
        let id = match family {
            "invocation" => origin.invocation_id.to_string(),
            "scope" => self.root.clone(),
            _ => origin.attempt_id.to_string(),
        };
        let old = tokio::task::spawn_blocking({
            let id = id.clone();
            let config = config.clone();
            move || replace(&mut admin(&config), family, &id, name, value)
        })
        .await
        .unwrap();
        let result = submit(
            &self.runtime,
            &recovery_host(),
            &self.lease,
            &self.attempt,
            &self.raw,
        )
        .await;
        tokio::task::spawn_blocking(move || point(&mut admin(&config), family, &id, &old))
            .await
            .unwrap();
        let error = result.unwrap_err();
        match (family, name) {
            (_, "status") => assert!(matches!(error, RuntimeError::Storage(StoreError::Terminal))),
            ("reservation", _)
            | (
                _,
                "attempt_id"
                | "dispatch_protocol_key"
                | "dispatch_deduplication"
                | "dispatch_state",
            ) => {
                assert!(
                    matches!(error, RuntimeError::Storage(StoreError::Conflict)),
                    "{family}.{name}"
                );
            },
            _ => assert_eq!(error.code(), FailureCode::Digest, "{family}.{name}"),
        }
    }
}

fn point(db: &mut postgres::Client, family: &str, id: &str, digest: &str) {
    assert_eq!(
        db.execute(
            "UPDATE record_heads SET payload_digest=$3 WHERE family=$1 AND record_id=$2",
            &[&family, &id.as_bytes(), &digest]
        )
        .unwrap(),
        1
    );
}

fn replace(db: &mut postgres::Client, family: &str, id: &str, name: &str, value: Value) -> String {
    let row = db
        .query_one(
            "SELECT payload_digest,payload FROM records WHERE family=$1 AND record_id=$2",
            &[&family, &id.as_bytes()],
        )
        .unwrap();
    let original: Vec<u8> = row.get(1);
    let limits = Limits::default();
    let Value::Map(fields) = cbor::decode(&original, &limits).unwrap() else {
        panic!()
    };
    assert_ne!(fields.get(name).unwrap(), &value);
    let updated = cbor::Map::try_from_entries(fields.iter().map(|(k, v)| {
        (
            k.into(),
            if k == name {
                value.clone()
            } else {
                v.clone()
            },
        )
    }))
    .unwrap();
    let bytes = cbor::encode(&Value::Map(updated), &limits).unwrap();
    let digest = hash_bytes(&bytes).to_string();
    db.execute("INSERT INTO checkpoint_payloads(payload_digest,payload) VALUES($1,$2) ON CONFLICT DO NOTHING",
        &[&digest,&bytes]).unwrap();
    point(db, family, id, &digest);
    row.get(0)
}

#[test]
fn successor_requires_consistent_active_ancestry_reservation_request_and_delivery() {
    actix::System::new().block_on(async {
        let (config, store, peer, attempt, raw) = killed_worker().await;
        let run = attempt.origin.run_id.clone();
        let now = store.run_header(&run).await.unwrap().expires_at_ms.unwrap();
        let lease = store
            .acquire(&run, "integrity".into(), now, now + 100)
            .await
            .unwrap();
        let runtime = recovery_runtime(store.clone(), Arc::new(Clock(AtomicI64::new(now))));
        let before = store.run_header(&run).await.unwrap();
        let test = Takeover {
            root: before.root_scope.to_string(),
            config,
            runtime,
            lease,
            attempt,
            raw,
        };
        test.check_delivery().await;
        let digest = Value::Text(hash_bytes(b"foreign").to_string());
        for (family, name, value) in [
            ("invocation", "origin_executable", digest.clone()),
            ("invocation", "definition_digest", digest.clone()),
            ("invocation", "attempt_id", digest.clone()),
            ("invocation", "dispatch_protocol_key", digest.clone()),
            ("invocation", "dispatch_deduplication", digest.clone()),
            ("attempt", "invocation_id", digest.clone()),
            ("attempt", "number", Value::Integer(2)),
            ("attempt", "server_digest", digest.clone()),
            ("attempt", "input_hash", digest.clone()),
            ("attempt", "params", Value::Null),
            ("attempt", "dispatch_state", Value::Text("not_sent".into())),
            (
                "attempt",
                "requested_uri",
                Value::Text("test://other".into()),
            ),
            ("reservation", "state", Value::Text("released".into())),
            ("reservation", "invocation_id", digest),
            ("scope", "status", Value::Text("failed".into())),
            ("invocation", "status", Value::Text("failed".into())),
        ] {
            test.reject_change(family, name, value).await;
        }
        assert_eq!(store.run_header(&run).await.unwrap(), before);
        assert!(
            store
                .records(&run, RecordFamily::Response, None, 10)
                .await
                .unwrap()
                .is_empty()
        );
        submit(
            &test.runtime,
            &recovery_host(),
            &test.lease,
            &test.attempt,
            &test.raw,
        )
        .await
        .unwrap();
        assert_eq!(
            store
                .records(&run, RecordFamily::Response, None, 10)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(peer.calls().len(), 1);
    });
}
