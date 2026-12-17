use super::*;
use htlk_executable::Identifier;
use std::collections::BTreeMap;

fn partition(name: &str) -> Identifier {
    name.parse().unwrap()
}

#[actix::test]
async fn generated_run_numbers_are_positive_decimal_and_never_fall_back_to_another_store() {
    let local = SqliteStore::in_memory(Default::default()).await.unwrap();
    let run = local.reserve_run_id().await.unwrap();
    let prefix = run.as_str().rsplit_once(':').unwrap().0;
    let home = partition("home");
    let directory = StorePartitions::new(BTreeMap::from([(home.clone(), local)]))
        .await
        .unwrap();
    assert_eq!(directory.partition_for_run(&run), Ok(&home));
    let resolve = |value| {
        let id = RunId::new(value, &Limits::default()).unwrap();
        directory.partition_for_run(&id)
    };
    for suffix in ["0", "-1", "+1", "1:2", "9223372036854775808"] {
        assert_eq!(
            resolve(format!("{prefix}:{suffix}")),
            Err(StoreError::Invalid)
        );
    }
    assert_eq!(resolve(format!("{prefix}:{}", i64::MAX)), Ok(&home));
    assert_eq!(resolve("opaque".into()), Err(StoreError::Invalid));
    assert_eq!(resolve("run:unknown:1".into()), Err(StoreError::Missing));
    assert!(matches!(
        directory.store(&partition("other")),
        Err(StoreError::Missing)
    ));
}

#[actix::test]
async fn positions_fail_as_a_unit_if_a_store_is_replaced_or_duplicates_an_existing_namespace() {
    let db = TempDb::new();
    let first = SqliteStore::in_memory(Default::default()).await.unwrap();
    let second = SqliteStore::open(db.path(), Default::default())
        .await
        .unwrap();
    let stores = BTreeMap::from([(partition("a"), first), (partition("b"), second)]);
    let directory = StorePartitions::new(stores.clone()).await.unwrap();
    let before = directory.positions().await.unwrap();
    let connection = ::rusqlite::Connection::open(db.path()).unwrap();
    let set = |namespace: &str| {
        connection
            .execute(
                "UPDATE runtime_identity SET namespace=?1 WHERE singleton=1",
                [namespace],
            )
            .unwrap();
    };
    for replacement in [
        "0123456789abcdef0123456789abcdef",
        before[&partition("a")].namespace(),
    ] {
        set(replacement);
        assert_eq!(directory.positions().await, Err(StoreError::Conflict));
    }
    assert!(matches!(
        StorePartitions::new(stores).await,
        Err(StoreError::Invalid)
    ));
    set(before[&partition("b")].namespace());
    assert_eq!(directory.positions().await.unwrap(), before);
}

#[actix::test]
async fn directory_count_is_checked_before_opening_any_partition() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let oversized = (0..257)
        .map(|n| (partition(&format!("p{n}")), store.clone()))
        .collect();
    store.close().await.unwrap();
    for stores in [BTreeMap::new(), oversized] {
        assert!(matches!(
            StorePartitions::new(stores).await,
            Err(StoreError::Invalid)
        ));
    }
}
