use super::*;
use crate::identity::RunId;

#[actix::test]
async fn retries_use_the_earliest_future_nonterminal_deadline_across_pages() {
    let (runtime, _, lease, _) = tests::waiting_run().await;
    let writes = [
        (999, false),
        (1000, false),
        (1001, true),
        (1050, false),
        (1020, false),
    ]
    .into_iter()
    .map(|(due, terminal)| {
        insert(
            RecordFamily::Invocation,
            format!("retry-{due}"),
            object([("retry_at", Value::Integer(due))]).unwrap(),
            terminal,
        )
    })
    .collect();
    commit(&runtime, &lease, "retry-page".into(), writes, None)
        .await
        .unwrap();
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    for (now, initial, expected) in [
        (1000, 2000, Some(1020)),
        (1000, 1010, Some(1010)),
        (1020, 2000, Some(1050)),
        (1050, 2000, None),
    ] {
        let tick = Tick {
            runtime: &runtime,
            lease: &lease,
            sequence: header.sequence,
            now,
            pure_batch_steps: 1,
            started: std::time::Instant::now(),
        };
        let mut wake = initial;
        let blocked = tick.retries(&mut wake).await.unwrap();
        assert_eq!(blocked.then_some(wake), expected);
        assert_eq!(wake, expected.unwrap_or(initial));
    }
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        header
    );
}

#[actix::test]
async fn refreshing_a_full_quiescence_cache_does_not_evict_an_unrelated_run() {
    let (mut runtime, _, lease, _) = tests::waiting_run().await;
    Arc::get_mut(&mut runtime)
        .unwrap()
        .options
        .max_quiescent_runs = 4096;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let tick = Tick {
        runtime: &runtime,
        lease: &lease,
        sequence: header.sequence,
        now: 1000,
        pure_batch_steps: 1,
        started: std::time::Instant::now(),
    };
    let limits = &runtime.config.limits;
    let oldest = RunId::new("cached-0000".into(), limits).unwrap();
    {
        let mut entries = runtime.quiescent.lock().unwrap();
        entries.clear();
        for i in 0..4096 {
            entries.insert(
                RunId::new(format!("cached-{i:04}"), limits).unwrap(),
                (1, 1500),
            );
        }
    }
    for wake in [1200, 1100] {
        assert!(
            matches!(tick.confirm(true,wake).await.unwrap(),Progress::Quiescent{sequence,wake_at} if sequence==header.sequence && wake_at==wake)
        );
        let entries = runtime.quiescent.lock().unwrap();
        assert_eq!(entries.len(), 4096);
        assert!(!entries.contains_key(&oldest));
        assert_eq!(entries.get(lease.run_id()), Some(&(header.sequence, wake)));
    }
}
