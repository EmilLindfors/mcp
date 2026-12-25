//! `mcp-serve` with the Rust MCP SDK as the client, in both of its eras.

use mcp_serve::{Access, Call, Caller, Info, Server, Tool, ToolResult, serve};
use rmcp::ServiceError;
use rmcp::model::{CallToolRequestParams, ErrorCode, ProtocolVersion};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};
use tokio::net::TcpListener;

const TOKEN: &str = "secret";

struct Greeter;

impl Server for Greeter {
    fn info(&self) -> Info {
        Info {
            name: "greeter".into(),
            version: "1.0.0".into(),
            title: Some("Greeter".into()),
            instructions: Some("Be polite.".into()),
        }
    }

    fn tools(&self, _: &Caller) -> Vec<Tool> {
        let input = json!({"properties": {"name": {"type": "string"}}, "required": ["name"]});
        let output = json!({"type": "object", "required": ["greeting"]});
        vec![
            Tool::new("greet", "Greet someone", input)
                .title("Greet")
                .read_only(true)
                .open_world(false)
                .output(output),
        ]
    }

    async fn call(&self, call: Call) -> Result<ToolResult, String> {
        let name = call.arguments.get("name").and_then(Value::as_str);
        let name = name.ok_or("who?")?;
        ToolResult::json(&json!({"greeting": format!("Hello, {name}")}))
    }
}

async fn visit(lifecycle: ClientLifecycleMode) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let access = Access::tokens([TOKEN]);
    tokio::spawn(serve(listener, Greeter, access, std::future::pending()));

    let mut config = StreamableHttpClientTransportConfig::with_uri(url.clone());
    config.auth_header = Some("wrong".into());
    let stranger = StreamableHttpClientTransport::from_config(config.clone());
    assert!(
        ().serve_with_lifecycle(stranger, lifecycle.clone())
            .await
            .is_err()
    );

    config.auth_header = Some(TOKEN.into());
    let transport = StreamableHttpClientTransport::from_config(config);
    let client = ().serve_with_lifecycle(transport, lifecycle).await.unwrap();
    let about = client.peer_info().unwrap();
    assert_eq!(about.server_info.as_ref().unwrap().name, "greeter");
    assert_eq!(about.instructions.as_deref(), Some("Be polite."));
    assert!(about.capabilities.tools.is_some());

    let tools = client.list_all_tools().await.unwrap();
    let hints = tools[0].annotations.as_ref().unwrap();
    assert_eq!(hints.read_only_hint, Some(true));
    assert_eq!(tools[0].title.as_deref(), Some("Greet"));

    let call = async |name: &str, arguments: Value| {
        let arguments = arguments.as_object().unwrap().clone();
        let params = CallToolRequestParams::new(name.to_string()).with_arguments(arguments);
        client.call_tool(params).await
    };
    let result = call("greet", json!({"name": "Åse"})).await.unwrap();
    assert_eq!(result.is_error, Some(false));
    let expected = json!({"greeting": "Hello, Åse"});
    assert_eq!(result.structured_content, Some(expected));
    let result = call("greet", json!({})).await.unwrap();
    assert_eq!(result.is_error, Some(true));
    match call("other", json!({})).await {
        Err(ServiceError::McpError(e)) => assert_eq!(e.code, ErrorCode::INVALID_PARAMS),
        other => panic!("{other:?}"),
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_current_client() {
    let preferred_versions = vec![ProtocolVersion::V_2026_07_28];
    visit(ClientLifecycleMode::Discover { preferred_versions }).await;
}

#[tokio::test]
async fn an_older_client() {
    visit(ClientLifecycleMode::Initialize).await;
}
