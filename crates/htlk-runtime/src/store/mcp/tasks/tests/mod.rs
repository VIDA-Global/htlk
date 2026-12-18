use super::*;
mod cancellation;
mod controls;
mod limits;
mod receiver;

struct Fixture {
    store: SqliteStore,
    owner: McpOwner,
    source: McpReceiverSession,
}

impl Fixture {
    async fn new() -> Self {
        let store = SqliteStore::in_memory(Default::default()).await.unwrap();
        let actor = HostContext::new("receiver".into(), &Limits::default()).unwrap();
        let owner = store
            .acquire_mcp_owner(&actor, "tasks", 1, 1000)
            .await
            .unwrap();
        let server = Digest::from_bytes([9; 32]);
        let session = store.open_mcp_epoch(&owner, server, 2).await.unwrap().id;
        Self {
            store,
            owner,
            source: McpReceiverSession { server, session },
        }
    }

    async fn receive(&self, id: i64, method: &str) -> Digest {
        let request = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{{"message":"Continue?","requestedSchema":{{"type":"object","properties":{{}}}},"task":{{}}}}}}"#
        );
        let ingress = McpInteractionIngress {
            session: self.source.session,
            request: request.into_bytes(),
            labels: Default::default(),
            deadline_ms: 900,
            now_ms: 10,
            maximum_records: 8,
        };
        self.store
            .receive_mcp_interaction(&self.owner, ingress)
            .await
            .unwrap()
            .id
    }

    async fn create(&self, id: Digest) -> Result<McpReceivedTask, StoreError> {
        self.create_with_capacity(id, 2).await
    }

    async fn create_with_capacity(
        &self,
        id: Digest,
        count: usize,
    ) -> Result<McpReceivedTask, StoreError> {
        let timing = McpReceivedTaskTiming {
            default_ttl_ms: 100,
            maximum_ttl_ms: 500,
            poll_interval_ms: 10,
        };
        let bytes = self.store.config.limits.max_document_bytes / 8 + 256;
        let budget =
            McpReceivedTaskLimits::new(count, count, timing, bytes, count * (bytes + 1024))?;
        self.store
            .create_mcp_received_task(&self.owner, self.source, id, 10, budget)
            .await
    }

    async fn task(&self, id: i64) -> McpReceivedTask {
        self.create(self.receive(id, "elicitation/create").await)
            .await
            .unwrap()
    }
}

#[actix::test]
async fn rejected_augmentation_does_not_reserve_a_task_slot() {
    let mut f = Fixture::new().await;
    let roots = f.receive(1, "roots/list").await;
    assert!(matches!(f.create(roots).await, Err(StoreError::Invalid)));
    let id = f.receive(2, "elicitation/create").await;
    let depth = f.store.config.limits.max_depth;
    f.store.config.limits.max_depth = 3;
    assert!(matches!(f.create(id).await, Err(StoreError::Invalid)));
    f.store.config.limits.max_depth = depth;
    let first = f.create(id).await.unwrap();
    let second = f.task(3).await;
    assert_ne!(first.task_id(), second.task_id());
    assert_eq!(first.task_id(), f.create(id).await.unwrap().task_id());
}

#[test]
fn receiver_timestamps_preserve_milliseconds_and_gregorian_boundaries() {
    for (ms, expected) in [
        (0, "1970-01-01T00:00:00.000Z"),
        (951_782_400_001, "2000-02-29T00:00:00.001Z"),
        (4_107_542_400_000, "2100-03-01T00:00:00.000Z"),
        (253_402_300_799_999, "9999-12-31T23:59:59.999Z"),
    ] {
        assert_eq!(protocol_time(ms).unwrap(), expected);
    }
    for ms in [-1, 253_402_300_800_000] {
        assert_eq!(protocol_time(ms), Err(StoreError::Invalid));
    }
}
