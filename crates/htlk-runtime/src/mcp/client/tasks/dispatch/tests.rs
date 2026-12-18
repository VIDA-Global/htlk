use super::*;
mod results;
mod retention;
use crate::{
    HostContext,
    mcp::{
        McpEndpoint,
        client::{McpClientConfig, McpClientLimits, McpOwner, McpOwnerScope, NativeMcpClient},
    },
};
use htlk_executable::{McpTransport, ServerIdentity};

const PEER: &str = r#"
const sent=new Set();
require('node:readline').createInterface({input:process.stdin}).on('line',line=>{
    const {method,id,params}=JSON.parse(line);
    const send=result=>console.log(JSON.stringify({jsonrpc:'2.0',id,result}));
    if(method==='initialize'){
        send({protocolVersion:'2025-11-25',serverInfo:{name:'worker',version:'1'},
            capabilities:{tools:{},tasks:{list:{},cancel:{},requests:{tools:{call:{}}}}}});
    }else if(method==='tasks/list'){
        const cursor='private'.repeat(24);
        if(params?.cursor===undefined)return send({tasks:[],nextCursor:cursor});
        if(params.cursor===cursor)return send({tasks:[],nextCursor:'',_meta:{note:'opaque'}});
        if(params.cursor==='')return send({tasks:[]});
        process.exit(43);
    }else if(method==='tasks/result'){
        const key=params.taskId;
        const taskId=key==='unrelated'?'other':key;
        const _meta={'io.modelcontextprotocol/related-task':{taskId}};
        if(key.startsWith('rpc')||key==='unrelated'){
            const message=sent.has(key)?'changed':'original';
            sent.add(key);
            return console.log(JSON.stringify({jsonrpc:'2.0',id,error:{code:-32603,message,data:null,_meta}}));
        }
        send({content:[],isError:key==='failure',_meta});
    }else if(method==='tasks/cancel'||method==='tasks/get'){
        const taskId=params.taskId;
        if(taskId==='missing')return console.log(JSON.stringify({jsonrpc:'2.0',id,error:{code:-32602,message:'unknown'}}));
        const at='2026-01-01T00:00:00Z';
        send({taskId,createdAt:at,lastUpdatedAt:at,ttl:null,status:method==='tasks/cancel'?'cancelled':'working'});
    }else if(method==='tools/call'){
        const mode=params.arguments.mode;
        if(sent.has(mode))process.exit(41);
        sent.add(mode);
        if(!params.task)return send({content:[]});
        if(params.task.ttl!==5000)process.exit(42);
        const at=new Date().toISOString();
        const task={taskId:mode,status:mode==='terminal'?'completed':'working',ttl:5000,createdAt:at,lastUpdatedAt:at};
        if(mode==='mixed')return send({task,content:[]});
        send({task,_meta:{'io.modelcontextprotocol/related-task':{taskId:mode==='wrong'?'other':mode}}});
    }
});
"#;

fn doc(raw: &str) -> JsonDocument {
    JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap()
}

fn local_client() -> NativeMcpClient {
    let limits = McpClientLimits {
        timeout_ms: 2_000,
        ..Default::default()
    };
    let config = McpClientConfig::new(limits, Default::default(), None).unwrap();
    NativeMcpClient::new(config).unwrap()
}

async fn open(client: &NativeMcpClient) -> McpClientSession {
    let limits = Limits::default();
    let owner = McpOwner::new(
        HostContext::new("alice".into(), &limits).unwrap(),
        McpOwnerScope::Host("tasks".into()),
        1,
        &limits,
    )
    .unwrap();
    let server = ServerIdentity::new(
        "worker".into(),
        McpTransport::Stdio,
        "worker".into(),
        "1".into(),
        &limits,
    )
    .unwrap();
    let endpoint = McpEndpoint::Stdio {
        program: "node".into(),
        arguments: vec!["-e".into(), PEER.into()],
        environment: Default::default(),
    };
    client
        .open(
            owner,
            server,
            endpoint,
            limits,
            Arc::new(McpCancellation::new()),
        )
        .await
        .unwrap()
}

#[actix::test]
async fn task_creation_requires_a_single_working_identity_and_never_returns_inline_content() {
    let client = local_client();
    let session = open(&client).await;
    let descriptor = doc(
        r#"{"name":"work","inputSchema":{"type":"object"},"execution":{"taskSupport":"optional"}}"#,
    );
    let task = McpToolTaskMode::Task { ttl_ms: Some(5000) };
    for raw in [
        r#"{"name":"work","_meta":[]}"#,
        r#"{"name":"work","task":{}}"#,
        r#"{"name":"work","_meta":{"progressToken":false}}"#,
    ] {
        assert_eq!(
            session
                .prepare_tool_task_call(&descriptor, doc(raw), task)
                .unwrap_err(),
            McpTaskError::InvalidInput
        );
    }
    for mode in ["inline", "good", "wrong", "mixed", "terminal"] {
        let params = doc(&format!(
            r#"{{"name":"work","arguments":{{"mode":"{mode}"}}}}"#
        ));
        let selected = if mode == "inline" {
            McpToolTaskMode::Inline
        } else {
            task
        };
        let prepared = session
            .prepare_tool_task_call(&descriptor, params, selected)
            .unwrap();
        let summary = format!("{prepared:?}");
        assert!(summary.contains("epoch") && !summary.contains("arguments"));
        let limits = McpTaskLimits::new(16384, 5000, 8, 8, 65536, 10).unwrap();
        let result = prepared
            .dispatch(limits, Arc::new(McpCancellation::new()))
            .await
            .unwrap();
        assert!(matches!(result.reply.result, Ok(Ok(_))));
        match (mode, result.value) {
            ("inline", Ok(Some(McpToolTaskAcceptance::Inline))) => {},
            ("good", Ok(Some(McpToolTaskAcceptance::Accepted(task)))) => {
                assert_eq!(task.state().task_id(), "good")
            },
            ("mixed" | "wrong", Err(McpTaskError::InvalidResponse)) => {},
            ("terminal", Err(McpTaskError::InvalidTransition)) => {},
            _ => panic!("unexpected acceptance for {mode}"),
        }
    }
    client.shutdown().await.unwrap();
}
