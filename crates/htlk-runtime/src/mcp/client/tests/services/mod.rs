use super::*;
use crate::mcp::McpEndpoint;
use htlk_executable::McpTransport;
mod catalog;
#[cfg(feature = "sqlite")]
mod subscriptions;
mod tasks;

const PEER: &str = r#"
let active = false;
let acknowledge, observed;
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
    const {id, method, params} = JSON.parse(line);
    const send = result => console.log(JSON.stringify({jsonrpc:'2.0', id, result}));
    if (method === 'initialize') {
        send({protocolVersion:'2025-11-25', capabilities:{completions:{},resources:{subscribe:true},tools:{},tasks:{list:{},requests:{tools:{call:{}}}}}, serverInfo:{name:'docs',version:'1'}});
    } else if (method === 'tools/list') {
        const tool = {name:'read',inputSchema:{type:'object'}};
        switch (params.cursor) {
            case undefined: send({tools:[tool],nextCursor:''}); break;
            case '': send({tools:[],nextCursor:'π%2F'}); break;
            case 'π%2F': send({tools:[tool],nextCursor:''}); break;
            case 'end': send({tools:[tool,tool]}); break;
            case 'overflow': send({tools:[tool,tool,tool]}); break;
            default: process.exit(43);
        }
    } else if (method === 'tasks/list') {
        const cursors = [undefined, '', 'π%2F'];
        const index = cursors.indexOf(params.cursor);
        if (index < 0) process.exit(42);
        const date = '2026-01-01T00:00:00Z';
        const task = {taskId:`remote-${index}`,status:'working',createdAt:date,lastUpdatedAt:date,ttl:null};
        send({tasks:[task],nextCursor:index === 1 ? 'π%2F' : ''});
    } else if (method === 'resources/subscribe' || method === 'resources/unsubscribe') {
        const desired = method === 'resources/subscribe';
        if (!['file:///a%2Fb','file:///held'].includes(params.uri) || active === desired) process.exit(41);
        active = desired;
        if (params.uri === 'file:///held' && desired) {
            acknowledge = send;
            if (observed) observed({});
        } else send({});
    } else if (method === 'ping') {
        if (params.release) {
            acknowledge({});
            send({});
        } else if (acknowledge) send({});
        else observed = send;
    } else if (method === 'completion/complete') {
        const values = Array.from({length:100}, (_,i) => `π${99-i}`);
        const choices = {
            unknown: {values:[]},
            exact: {values,total:100,hasMore:false},
            partial: {values:['b','a'],total:9,hasMore:true},
            excess: {values:[...values,'extra']},
            short: {values,total:99},
            wrong: {values:['ok',false]},
            malformed: {values:[],hasMore:0},
        };
        send({completion:choices[params.argument.value]});
    }
});
"#;

async fn peer(persistence: Option<McpClientPersistence>) -> (NativeMcpClient, McpClientSession) {
    bounded_peer(persistence, McpClientLimits::default()).await
}

async fn bounded_peer(
    persistence: Option<McpClientPersistence>,
    mut bounds: McpClientLimits,
) -> (NativeMcpClient, McpClientSession) {
    let limits = Limits::default();
    bounds.timeout_ms = 2000;
    let mut config = McpClientConfig::new(bounds, BTreeMap::new(), None).unwrap();
    let host = HostContext::new("host".into(), &limits).unwrap();
    let owner = if let Some(store) = persistence {
        let owner = store.acquire_owner(&host, "monitor", 30_000).await.unwrap();
        config = config.with_persistence(store);
        owner
    } else {
        McpOwner::new(host, McpOwnerScope::Host("completion".into()), 1, &limits).unwrap()
    };
    let client = NativeMcpClient::new(config).unwrap();
    let server = ServerIdentity::new(
        "docs".into(),
        McpTransport::Stdio,
        "docs".into(),
        "1".into(),
        &limits,
    )
    .unwrap();
    let endpoint = McpEndpoint::Stdio {
        program: "node".into(),
        arguments: vec!["-e".into(), PEER.into()],
        environment: BTreeMap::new(),
    };
    let session = client
        .open(
            owner,
            server,
            endpoint,
            limits,
            Arc::new(McpCancellation::new()),
        )
        .await
        .unwrap();
    (client, session)
}

#[actix::test]
async fn inventory_follows_empty_and_unicode_cursors_but_stops_on_a_cycle() {
    let (client, session) = peer(None).await;
    for (items, count, stop) in [
        (2, 2, McpTaskError::Limit),
        (3, 3, McpTaskError::InvalidResponse),
    ] {
        let limits = McpTaskLimits::new(4096, 2000, 4, items, 16384, 10).unwrap();
        let inventory = session
            .list_remote_tasks(limits, Arc::new(McpCancellation::new()))
            .await
            .unwrap();
        assert!(!inventory.complete);
        assert_eq!(inventory.stop, Some(stop));
        let ids = inventory
            .tasks
            .iter()
            .map(|task| task.task_id())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["remote-0", "remote-1", "remote-2"][..count]);
        let last = inventory.last_reply.unwrap().value.unwrap().unwrap();
        assert_eq!(last.next_cursor.as_deref(), Some(""));
        assert_eq!(last.tasks[0].task_id(), "remote-2");
    }
    session.close().await.unwrap();
    client.shutdown().await.unwrap();
}

async fn complete(
    session: &McpClientSession,
    prefix: &str,
) -> Result<McpCompletion, McpServiceError> {
    let request = McpCompletionRequest::new(
        McpCompletionReference::Prompt("lookup".into()),
        "name".into(),
        prefix.into(),
        None,
        &Limits::default(),
    )?;
    session
        .complete(
            &request,
            McpServiceLimits::new(16384, 2000)?,
            Arc::new(McpCancellation::new()),
        )
        .await
}

#[actix::test]
async fn completions_preserve_server_order_and_unknown_hints_without_truncating_invalid_pages() {
    let (client, session) = peer(None).await;
    let empty = complete(&session, "unknown").await.unwrap();
    assert!(empty.values().is_empty());
    assert_eq!((empty.total(), empty.has_more()), (None, None));
    let exact = complete(&session, "exact").await.unwrap();
    let expected: Vec<_> = (0..100).rev().map(|i| format!("π{i}")).collect();
    assert_eq!(exact.values(), expected);
    assert_eq!((exact.total(), exact.has_more()), (Some(100), Some(false)));
    let partial = complete(&session, "partial").await.unwrap();
    assert_eq!(partial.values(), ["b", "a"]);
    assert_eq!((partial.total(), partial.has_more()), (Some(9), Some(true)));
    for case in ["short", "excess", "wrong", "malformed"] {
        assert!(
            matches!(
                complete(&session, case).await,
                Err(McpServiceError::InvalidResponse)
            ),
            "{case}"
        );
    }
    session.close().await.unwrap();
    client.shutdown().await.unwrap();
}
