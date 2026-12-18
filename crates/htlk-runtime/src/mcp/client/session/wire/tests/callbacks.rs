use super::*;
use crate::{clock::SystemClock, store::SqliteStore};
mod delivery;

const PEER: &str = r#"
const send = value => console.log(JSON.stringify({jsonrpc:"2.0", ...value}));
const ask = id => send({id, method:"roots/list", params:{}});
let parent;
require("node:readline").createInterface({input:process.stdin}).on("line", line => {
    const r = JSON.parse(line);
    if (r.method === "initialize") {
        send({id:r.id,result:{protocolVersion:"2025-11-25",serverInfo:{name:"peer",version:"1"},capabilities:{tools:{}}}});
    } else if (r.method === "tools/call") {
        parent=r.id;
        send({id:"ping",method:"ping"});
    } else if (r.id === "ping" && JSON.stringify(r.result) === "{}" && !r.error) {
        send({id:"bad",method:"ping",params:[]});
    } else if (r.id === "bad" && r.error?.code === -32602 && !r.result) {
        send({id:"unsupported",method:"tasks/list",params:{}});
    } else if (r.id === "unsupported" && r.error?.code === -32601 && !r.result) {
        ask(7);
    } else if (r.id === 7 && r.result?.roots?.length === 0) {
        ask("7");
    } else if (r.id === "7" && r.error?.code === -32603 && !line.includes("secret")) {
        send({id:parent,result:{content:[]}});
    } else if (r.method !== "notifications/initialized") process.exit(9);
});
"#;

fn doc(raw: &str) -> JsonDocument {
    JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap()
}

struct Roots(mpsc::UnboundedSender<Digest>);

impl McpClientAuthorizer for Roots {
    fn authorize(
        &self,
        _: &HostContext,
        _: McpClientAuthorization<'_>,
    ) -> Result<(), RuntimeFailure> {
        Ok(())
    }
}

impl McpClientHandler for Roots {
    fn handle<'a>(
        &'a self,
        context: &'a McpInteractionContext,
        _: &'a JsonDocument,
    ) -> McpServiceFuture<'a> {
        Box::pin(async move {
            self.0.send(context.interaction_id).unwrap();
            let result = match context.request_id {
                McpRequestId::Integer(7) => r#"{"roots":[]}"#,
                _ => r#"{"roots":"secret"}"#,
            };
            McpServiceOutcome::completed(doc(result))
        })
    }
}

fn callback_client(
    persistence: McpClientPersistence,
    send: mpsc::UnboundedSender<Digest>,
) -> NativeMcpClient {
    let roots = Arc::new(Roots(send));
    let services = BTreeMap::from([(
        McpClientService::Roots,
        roots.clone() as Arc<dyn McpClientHandler>,
    )]);
    let config = McpClientConfig::new(
        McpClientLimits {
            timeout_ms: 5000,
            ..Default::default()
        },
        services,
        None,
    )
    .unwrap()
    .with_persistence(persistence)
    .with_authorizer(roots);
    NativeMcpClient::new(config).unwrap()
}

#[actix::test]
async fn typed_callbacks_dispatch_independently_and_invalid_host_results_stay_private() {
    let limits = Limits::default();
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let persistence = McpClientPersistence::new(store.clone(), Arc::new(SystemClock));
    let caller = HostContext::new("alice".into(), &limits).unwrap();
    let owner = persistence
        .acquire_owner(&caller, "callbacks", 120_000)
        .await
        .unwrap();
    let (send, mut ids) = mpsc::unbounded_channel();
    let client = callback_client(persistence, send);
    let endpoint = McpEndpoint::Stdio {
        program: "node".into(),
        arguments: vec!["-e".into(), PEER.into()],
        environment: BTreeMap::new(),
    };
    let server = ServerIdentity::new(
        "peer".into(),
        McpTransport::Stdio,
        "peer".into(),
        "1".into(),
        &limits,
    )
    .unwrap();
    let session = client
        .open(
            owner.clone(),
            server,
            endpoint,
            limits,
            Arc::new(McpCancellation::new()),
        )
        .await
        .unwrap();
    let reply = session
        .request(
            "tools/call",
            doc(r#"{"name":"probe","arguments":{}}"#),
            Arc::new(McpCancellation::new()),
        )
        .await;
    assert_eq!(
        reply.result.unwrap().unwrap().digest(),
        doc(r#"{"content":[]}"#).digest()
    );
    let first = ids.try_recv().unwrap();
    let second = ids.try_recv().unwrap();
    assert_ne!(first, second);
    assert!(ids.try_recv().is_err());
    for (id, field) in [(first, "result"), (second, "error")] {
        let saved = store.mcp_interaction(&owner, id).await.unwrap();
        assert_eq!(saved.send_attempts, 1);
        assert!(!saved.transport_accepted);
        let raw = String::from_utf8(saved.reply.unwrap()).unwrap();
        assert!(!raw.contains("secret"));
        assert!(as_map(doc(&raw).value()).unwrap().get(field).is_some());
    }
    session.close().await.unwrap();
    client.shutdown().await.unwrap();
}
