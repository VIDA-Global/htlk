use super::*;
use crate::store::registration::tests::executable;
use htlk_executable::digest::hash_bytes;

fn id(value: &Value) -> Digest {
    hash_bytes(&cbor::encode(value, &Limits::default()).unwrap())
}

#[actix::test]
async fn detached_provenance_requires_a_registered_graph_and_exact_immutable_bytes() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let (graph, bytes) = executable();
    let fingerprint = graph.fingerprint();
    let source = Value::Text("source".into());
    let attach = || store.attach_provenance(fingerprint, id(&source), &source);
    assert_eq!(attach().await, Err(StoreError::Missing));
    store.store_graph(&graph, &bytes, &source).await.unwrap();
    attach().await.unwrap();
    assert_eq!(
        store
            .attach_provenance(fingerprint, id(&source), &Value::Null)
            .await,
        Err(StoreError::Corrupt)
    );
    let page = || store.provenance(fingerprint, None, 1);
    assert_eq!(page().await.unwrap(), [(id(&source), source.clone())]);
    store
        .connection
        .call(|db| db.execute("UPDATE graph_provenance SET payload=x'f6'", []))
        .await
        .unwrap();
    assert_eq!(page().await, Err(StoreError::Corrupt));
    assert_eq!(attach().await, Err(StoreError::Corrupt));
    assert_eq!(page().await, Err(StoreError::Corrupt));
    assert_eq!(store.graph_bytes(fingerprint).await.unwrap(), bytes);
}

#[actix::test]
async fn byte_limited_pages_resume_at_the_last_returned_digest_without_skipping_a_row() {
    let mut store = SqliteStore::in_memory(StoreConfig {
        max_page_size: 2,
        ..Default::default()
    })
    .await
    .unwrap();
    let (graph, bytes) = executable();
    let fingerprint = graph.fingerprint();
    let mut expected = vec![];
    for name in ["a", "b"] {
        let value = Value::Text(name.repeat(1024));
        store.store_graph(&graph, &bytes, &value).await.unwrap();
        expected.push((id(&value), value));
    }
    expected.sort_by_key(|row| row.0);
    assert_eq!(
        store.provenance(fingerprint, None, 2).await.unwrap(),
        expected
    );
    for size in [0, 3] {
        assert_eq!(
            store.provenance(fingerprint, None, size).await,
            Err(StoreError::Invalid)
        );
    }
    store.config.limits.max_document_bytes = bytes.len();
    assert_eq!(store.graph_bytes(fingerprint).await.unwrap(), bytes);
    store.config.limits.max_document_bytes -= 1;
    assert_eq!(
        store.graph_bytes(fingerprint).await,
        Err(StoreError::Invalid)
    );
    store.config.limits.max_document_bytes = 1200;
    let first = store.provenance(fingerprint, None, 2).await.unwrap();
    assert_eq!(first, expected[..1]);
    assert_eq!(
        store
            .provenance(fingerprint, Some(first[0].0), 2)
            .await
            .unwrap(),
        expected[1..]
    );
    // The CBOR value fits on its own; the digest plus value does not.
    store.config.limits.max_document_bytes = 1050;
    assert_eq!(
        store.provenance(fingerprint, None, 2).await,
        Err(StoreError::Invalid)
    );
}
