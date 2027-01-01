use super::*;

async fn fixture() -> Store {
    shared_keys::layout_fixture(schema::Layout::Ranges).await
}

#[actix::test]
async fn ranges_preserve_receipts_snapshots_expiry_and_atomic_batch_abort() {
    frozen_contract(&fixture().await).await;
    initialization_and_expiry(&fixture().await).await;
    batch_abort_contract(&fixture().await).await;
}

#[actix::test]
async fn ranges_match_every_value_across_cbor_widths_and_vacuum() {
    let store = fixture().await;
    let run = seed("widths");
    store.create_run(run.clone()).await.unwrap();
    let lease = store
        .acquire(&run.run_id, "ø".repeat(128), 1, 1000)
        .await
        .unwrap();
    let writes = (0..=255)
        .map(|n| {
            let mut w = write(&format!("{n:03}{}", "x".repeat(n)), None, n as i64);
            w.payload = Value::Bytes(vec![0x81; n]);
            w
        })
        .collect::<Vec<_>>();
    store
        .commit(&lease, transition("large", writes.clone(), 2))
        .await
        .unwrap();
    let first = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    let key = writes[0].key.clone();
    for revision in 1..=25 {
        let next = write(&key.id, Some(revision), revision);
        store
            .commit(
                &lease,
                transition(&format!("next-{revision}"), vec![next], revision + 2),
            )
            .await
            .unwrap();
    }
    store.connection.call(|db|{
        let counts=db.query_row("SELECT (SELECT count(*) FROM checkpoint_payloads),(SELECT count(*) FROM record_heads WHERE event_id IS NOT NULL),(SELECT count(*) FROM inspection_changes WHERE event_id IS NOT NULL)",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?)))?;
        assert_eq!(counts,(0,256,281));
        assert!(db.execute("DELETE FROM journal WHERE entry IN (SELECT event_id FROM record_heads)",[]).is_err());
        db.execute_batch("VACUUM")?;
        Ok::<_,StoreError>(())
    }).await.unwrap();
    for w in writes {
        assert_eq!(
            store
                .inspection_record(&first, &w.key)
                .await
                .unwrap()
                .payload,
            w.payload
        );
    }
    assert_eq!(
        store.record(&run.run_id, &key).await.unwrap().payload,
        Value::Integer(25)
    );
}

#[actix::test]
async fn ranges_reject_bad_locations_and_cross_run_reads() {
    let store = fixture().await;
    for name in ["one", "two"] {
        let run = seed(name);
        store.create_run(run.clone()).await.unwrap();
        let lease = store
            .acquire(&run.run_id, "owner".into(), 1, 100)
            .await
            .unwrap();
        store
            .commit(
                &lease,
                transition("values", vec![write("a", None, 5), write("b", None, 6)], 2),
            )
            .await
            .unwrap();
    }
    let run = seed("one");
    let pin = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    let key = write("a", None, 0).key;
    store.connection.call(|db|{
        db.execute_batch("UPDATE record_heads SET event_id=(SELECT event_id FROM record_heads WHERE run_id='two' AND record_id='a') WHERE run_id='one' AND record_id='a';
           UPDATE inspection_changes SET payload_start=(SELECT payload_start FROM record_heads WHERE run_id='one' AND record_id='b')
           WHERE record_number=(SELECT record_number FROM record_heads WHERE run_id='one' AND record_id='a')")?;
        Ok::<_,StoreError>(())
    }).await.unwrap();
    assert!(store.record(&run.run_id, &key).await.is_err());
    assert!(store.inspection_record(&pin, &key).await.is_err());
    store.connection.call(|db|{
        db.execute_batch("UPDATE record_heads SET payload_start=9223372036854775807 WHERE run_id='two' AND record_id='a'")?;
        Ok::<_,StoreError>(())
    }).await.unwrap();
    assert!(store.record(&seed("two").run_id, &key).await.is_err());
}
