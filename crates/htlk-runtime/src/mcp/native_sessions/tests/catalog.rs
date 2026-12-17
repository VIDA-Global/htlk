use super::*;
use htlk_executable::{ServerIdentity, digest::hash_bytes};

const PEER: &str = r#"
const pages = {
    'tools/list':['tools',{name:'read',inputSchema:{type:'object'},execution:{taskSupport:'optional'}}],
    'prompts/list':['prompts',{name:'ask'}],
    'resources/list':['resources',{name:'file',uri:'file:///a%2Fb'}],
    'resources/templates/list':['resourceTemplates',{name:'template',uriTemplate:'file:///{id}'}],
};
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
    const {id,method,params} = JSON.parse(line);
    const send = result => console.log(JSON.stringify({jsonrpc:'2.0',id,result}));
    if (method === 'initialize') {
        send({protocolVersion:'2025-11-25',serverInfo:{name:'peer',version:'1'},
              capabilities:JSON.parse(process.argv[1])});
    } else if (method !== 'notifications/initialized') {
        const [field,descriptor] = pages[method];
        if (params.cursor === undefined) send({[field]:[],nextCursor:'π%2F'});
        else if (params.cursor === 'π%2F') send({[field]:[descriptor]});
        else process.exit(42);
    }
});
"#;

fn sessions(capabilities: &str) -> NativeSessions {
    let endpoint = McpEndpoint::Stdio {
        program: "node".into(),
        arguments: vec!["-e".into(), PEER.into(), capabilities.into()],
        environment: BTreeMap::new(),
    };
    NativeSessions::launch(BTreeMap::from([("local".into(), endpoint)]), 3000).unwrap()
}

#[actix::test]
async fn native_preparation_follows_each_catalog_and_requires_its_advertised_capability() {
    let limits = &Limits::default();
    let server = ServerIdentity::new(
        "local".into(),
        McpTransport::Stdio,
        "peer".into(),
        "1".into(),
        limits,
    )
    .unwrap();
    let run = McpRunContext {
        run_id: RunId::new("catalog".into(), limits).unwrap(),
        host: crate::HostContext::new("host".into(), limits).unwrap(),
        fence: 1,
        cancellation: Arc::new(McpCancellation::new()),
    };
    let mut enabled = sessions(r#"{"tools":{},"resources":{},"prompts":{}}"#);
    enabled.task_policy = Policy::Prefer { ttl_ms: 53 };
    let disabled = sessions("{}");
    let tool = McpBindingKind::Tool {
        name: "read".into(),
        input_schema: hash_bytes(br#"{"type":"object"}"#),
        output_schema: None,
        result_policy: Default::default(),
    };
    let seed = McpBinding::new(server.clone(), hash_bytes(b"read"), tool.clone(), limits).unwrap();
    let available = enabled.open(&seed, &run, limits).await.unwrap();
    let missing = disabled.open(&seed, &run, limits).await.unwrap();
    for (kind, key, expected) in cases(tool) {
        let binding = McpBinding::new(
            server.clone(),
            hash_bytes(expected.as_bytes()),
            kind,
            limits,
        )
        .unwrap();
        let (descriptor, mode) = enabled
            .prepare(&available, &binding, &run, limits)
            .await
            .unwrap();
        assert_eq!(
            as_map(descriptor.value()).unwrap().get(key),
            Some(&Value::Text(expected.into()))
        );
        assert_eq!(mode, Mode::Inline);
        let error = disabled
            .prepare(&missing, &binding, &run, limits)
            .await
            .err()
            .unwrap();
        assert_eq!(error.code(), FailureCode::McpDescriptor);
    }
    enabled.shutdown().await.unwrap();
    disabled.shutdown().await.unwrap();
}

fn cases(tool: McpBindingKind) -> [(McpBindingKind, &'static str, &'static str); 4] {
    [
        (tool, "name", "read"),
        (McpBindingKind::Prompt { name: "ask".into() }, "name", "ask"),
        (
            McpBindingKind::Resource {
                uri: "file:///a%2Fb".into(),
            },
            "uri",
            "file:///a%2Fb",
        ),
        (
            McpBindingKind::Template {
                uri_template: "file:///{id}".into(),
            },
            "uriTemplate",
            "file:///{id}",
        ),
    ]
}
