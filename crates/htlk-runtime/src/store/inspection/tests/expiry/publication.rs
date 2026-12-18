use super::*;
use crate::{identity::ValueDigest, records::ManifestEntry};
use htlk_executable::Port;

fn alias(artifact: &PreparedArtifact, case: &str) -> InputManifest {
    let limits = Limits::default();
    let meta = artifact.metadata();
    let name = htlk_executable::Identifier::new("seed".into()).unwrap();
    let ports = PortTable::new(
        vec![(name.clone(), Port::new(meta.value_type().clone(), true))],
        &limits,
    )
    .unwrap();
    let content_digest = if case == "digest" {
        ValueDigest::new(meta.value_type(), &Value::Text("other".into()), &limits).unwrap()
    } else {
        meta.content_digest()
    };
    let security_labels = if case == "labels" {
        SecurityLabels::new(vec!["other".into()], &limits).unwrap()
    } else {
        meta.security_labels().clone()
    };
    let entry = ManifestEntry::Value {
        artifact_id: meta.artifact_id(),
        content_digest,
        security_labels,
    };
    InputManifest::freeze(
        &ports,
        vec![(name, entry)],
        SecurityLabels::default(),
        &limits,
    )
    .unwrap()
}

#[actix::test]
async fn publication_rechecks_aliases_under_the_commit_lock_before_exposing_a_retention_root() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let (run, admitted) = initialize(&store).await;
    let artifact = publish(&store, &run, &admitted).await;
    let next = store.reserve_run_id().await.unwrap();
    for (case, error) in [
        ("digest", StoreError::Corrupt),
        ("labels", StoreError::Corrupt),
        ("retention", StoreError::Invalid),
        ("graph", StoreError::Missing),
        ("duplicate", StoreError::Conflict),
        ("provisional", StoreError::Corrupt),
        ("missing", StoreError::Corrupt),
        ("expired", StoreError::Expired),
    ] {
        let (mut prepared, mut request) = prepare(&admitted, next.clone());
        prepared.inputs = alias(&artifact, case);
        request.key = "new-root".into();
        let mut retention = 100;
        match case {
            "retention"=>retention=0,
            "graph"=>prepared.fingerprint=Digest::from_bytes([42;32]),
            "duplicate"=>prepared.run_id=run.clone(),
            "provisional"=>set_final(&store,0).await,
            "missing"=>store.connection.call(|db|db.execute_batch("CREATE TEMP TABLE saved AS SELECT * FROM value_blobs; DELETE FROM value_blobs;")).await.unwrap(),
            "expired"=>{
                let retained=store.open_inspection_snapshot(&run,None).await.unwrap();
                expire(&store,&run,&artifact,&retained).await;
            }
            _=>{}
        }
        let pin = store.inspection_position().await.unwrap();
        let notices = store.pending_outbox(100).await.unwrap();
        let result = store
            .initialize_run(
                prepared,
                request,
                runs::AdmissionTime::Relative(21),
                retention,
            )
            .await;
        assert_eq!(result, Err(error), "{case}");
        assert_eq!(store.run_header(&next).await, Err(StoreError::Missing));
        let (_, mut lookup) = prepare(&admitted, next.clone());
        lookup.key = "new-root".into();
        assert!(store.host_receipt(&lookup, 21).await.unwrap().is_none());
        assert_eq!(store.pending_outbox(100).await.unwrap(), notices);
        assert_eq!(store.inspection_position().await.unwrap(), pin);
        restore(&store, case).await;
    }
}

async fn restore(store: &Store, case: &str) {
    match case {
        "provisional" => set_final(store, 1).await,
        "missing" => store
            .connection
            .call(|db| db.execute_batch("INSERT INTO value_blobs SELECT * FROM saved"))
            .await
            .unwrap(),
        _ => {},
    }
}

async fn set_final(store: &Store, flag: i64) {
    store
        .connection
        .call(move |db| {
            db.execute(
                "UPDATE record_heads SET final=?1 WHERE family='artifact'",
                [flag],
            )
        })
        .await
        .unwrap();
}
