//! A host composes typed waits without runtime-private imports or provider calls.
#[path = "host_input_wait/contract.rs"]
mod contract;
mod support;

use htlk::runtime::store::StoreConfig;
use std::time::{SystemTime, UNIX_EPOCH};
use support::store::{TestStore, remove_file};

#[actix::test]
async fn attached_input_survives_restart_and_lost_acknowledgements() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("htlk-input-{nonce}.db"));
    let (compiler, registry) = support::native_compiler();
    let graph = compiler
        .compile_source(contract::SOURCE, &support::catalogs())
        .unwrap();
    let store = TestStore::open(&path, StoreConfig::default())
        .await
        .unwrap();
    let pending = contract::start(store.into(), graph, registry).await;
    let store = TestStore::open(&path, StoreConfig::default())
        .await
        .unwrap();
    let (_, registry) = support::native_compiler();
    let receipt = contract::finish(store.into(), pending, registry).await;
    let store = TestStore::open(&path, StoreConfig::default())
        .await
        .unwrap();
    contract::reconcile(store.into(), receipt, support::native_compiler().1).await;
    remove_file(path).unwrap();
}
