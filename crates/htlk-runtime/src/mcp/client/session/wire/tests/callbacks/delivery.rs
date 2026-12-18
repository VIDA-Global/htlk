use super::*;
use tokio::io::{AsyncBufReadExt, BufReader};

const HTTP: &str = r#"
let parent, first, attempts = 0;
const server = require('node:http').createServer(async (req,res) => {
    if (req.method !== 'POST') return res.writeHead(405).end();
    let raw = '';
    for await (const chunk of req) raw += chunk;
    const {method,id,result} = JSON.parse(raw);
    if (method === 'initialize') {
        res.writeHead(200,{'content-type':'application/json'});
        return res.end(JSON.stringify({jsonrpc:'2.0',id,result:{protocolVersion:'2025-11-25',serverInfo:{name:'peer',version:'1'},capabilities:{tools:{}}}}));
    }
    if (method === 'notifications/initialized') return res.writeHead(202).end();
    if (method === 'tools/call') {
        parent = {id,res};
        res.writeHead(200,{'content-type':'text/event-stream'});
        return res.write('data: {"jsonrpc":"2.0","id":7,"method":"roots/list","params":{}}\n\n');
    }
    if (id !== 7 || result?.roots?.length !== 0 || (first && first !== raw)) process.exit(32);
    first = raw;
    const retry = process.argv[1] === 'retry';
    if (++attempts === 1 && retry) return res.writeHead(503).end();
    res.writeHead(retry ? 202 : 200).end();
    parent.res.end(`data: ${JSON.stringify({jsonrpc:'2.0',id:parent.id,result:{attempts}})}\n\n`);
});
server.listen(0,'127.0.0.1',()=>console.log(server.address().port));
"#;

#[test]
fn callback_receipts_distinguish_retryable_transport_failure_from_invalid_ack() {
    actix::System::new().block_on(async {
        for mode in ["retry", "invalid"] {
            tokio::time::timeout(Duration::from_secs(8), deliver(mode))
                .await
                .unwrap();
        }
    });
}

async fn start_peer(mode: &str) -> (tokio::process::Child, McpEndpoint) {
    let mut peer = tokio::process::Command::new("node")
        .args(["-e", HTTP, mode])
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    BufReader::new(peer.stdout.take().unwrap())
        .read_line(&mut port)
        .await
        .unwrap();
    let endpoint = McpEndpoint::Http {
        url: format!("http://127.0.0.1:{}/mcp", port.trim()),
        headers: BTreeMap::new(),
    };
    (peer, endpoint)
}

async fn deliver(mode: &str) {
    let (mut peer, endpoint) = start_peer(mode).await;
    let limits = Limits::default();
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let persistence = McpClientPersistence::new(store.clone(), Arc::new(SystemClock));
    let caller = HostContext::new("alice".into(), &limits).unwrap();
    let owner = persistence
        .acquire_owner(&caller, "http", 120_000)
        .await
        .unwrap();
    let (send, mut ids) = mpsc::unbounded_channel();
    let client = callback_client(persistence, send);
    let server = ServerIdentity::new(
        "peer".into(),
        McpTransport::StreamableHttp,
        "peer".into(),
        "1".into(),
        &limits,
    )
    .unwrap();
    let token = || Arc::new(McpCancellation::new());
    let session = client
        .open(owner.clone(), server, endpoint, limits, token())
        .await
        .unwrap();
    let reply = session
        .request("tools/call", doc(r#"{"name":"probe"}"#), token())
        .await;
    let retry = mode == "retry";
    let expected = if retry {
        r#"{"attempts":2}"#
    } else {
        r#"{"attempts":1}"#
    };
    assert_eq!(
        reply.result.unwrap().unwrap().value(),
        doc(expected).value()
    );
    let id = ids.try_recv().unwrap();
    // The parent SSE result can arrive before the separate POST acknowledgement.
    if retry {
        while !store
            .mcp_interaction(&owner, id)
            .await
            .unwrap()
            .transport_accepted
        {
            tokio::task::yield_now().await;
        }
    }
    client.shutdown().await.unwrap();
    assert!(ids.try_recv().is_err());
    verify(&store, &owner, id, retry).await;
    peer.kill().await.unwrap();
}

async fn verify(store: &SqliteStore, owner: &McpOwner, id: Digest, retry: bool) {
    let saved = store.mcp_interaction(owner, id).await.unwrap();
    assert_eq!(
        saved.send_attempts,
        if retry {
            2
        } else {
            1
        }
    );
    assert_eq!(saved.transport_accepted, retry);
    let history = store.mcp_journal(owner, 0, 32).await.unwrap();
    let events = history
        .iter()
        .filter(|fact| fact.interaction_id == Some(id) && fact.kind.starts_with("reply_"))
        .map(|fact| (fact.kind.as_str(), fact.payload.clone()))
        .collect::<Vec<_>>();
    let digest = htlk_executable::digest::hash_bytes(saved.reply.as_deref().unwrap());
    let mut expected = vec![
        (
            "reply_recorded",
            Value::Array(vec![
                Value::Text(digest.to_string()),
                Value::Text("completed".into()),
            ]),
        ),
        ("reply_send_attempted", Value::Integer(1)),
    ];
    if retry {
        expected.push(("reply_send_attempted", Value::Integer(2)));
        expected.push(("reply_transport_accepted", Value::Integer(2)));
    }
    assert_eq!(events, expected);
}
