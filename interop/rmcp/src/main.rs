//! Exercise the real stdio server with the Rust MCP SDK and an unplugged light.

use std::{error::Error, path::Path, time::Duration};

use rmcp::{
    ClientHandler, RoleClient, ServiceError,
    model::{
        CallToolRequestParams, ClientCapabilities, ClientConfig, ElicitRequestParams, ElicitResult,
        ElicitationAction, ElicitationCapability, ErrorCode, ErrorData, Implementation,
        ProtocolVersion, ReadResourceRequestParams, ReadResourceResult, ResourceContents,
        ResultType,
    },
    service::{ClientLifecycleMode, ClientServiceExt, RequestContext},
    transport::TokioChildProcess,
};
use serde_json::{Value, json};
use tokio::{process::Command, time};

const DEVICE: &str = "no.lindfors/device";

struct SimulatorClient;

impl ClientHandler for SimulatorClient {
    fn get_info(&self) -> ClientConfig {
        let mut capabilities = ClientCapabilities::default();
        capabilities.elicitation = Some(ElicitationCapability::new());
        ClientConfig::new(
            capabilities,
            Implementation::new("device-rmcp-interop", env!("CARGO_PKG_VERSION")),
        )
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        // This subprocess runs the RGB simulator with no physical hardware.
        assert!(matches!(
            request,
            ElicitRequestParams::FormElicitationParams { .. }
        ));
        Ok(ElicitResult::new(ElicitationAction::Accept).with_content(json!({"approve":true})))
    }
}

fn read_state(result: ReadResourceResult, uri: &str, modern: bool) -> Value {
    assert_eq!(result.ttl_ms, modern.then_some(0));
    let [
        ResourceContents::TextResourceContents {
            uri: returned_uri,
            mime_type,
            text,
            ..
        },
    ] = result.contents.as_slice()
    else {
        panic!("expected one JSON resource: {:?}", result.contents);
    };
    assert_eq!(returned_uri, uri);
    assert_eq!(mime_type.as_deref(), Some("application/json"));
    serde_json::from_str(text).expect("state JSON")
}

fn tool(name: &'static str, args: Value, controls: Value) -> CallToolRequestParams {
    let mut request =
        CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    if !controls.is_null() {
        request
            .meta
            .get_or_insert_default()
            .insert(DEVICE.into(), controls);
    }
    request
}

async fn exercise(server: &Path, modern: bool) -> Result<(), Box<dyn Error>> {
    let version = if modern {
        ProtocolVersion::V_2026_07_28
    } else {
        ProtocolVersion::V_2025_11_25
    };
    let lifecycle = if modern {
        ClientLifecycleMode::Discover {
            preferred_versions: vec![version.clone()],
        }
    } else {
        ClientLifecycleMode::Initialize
    };
    let mut command = Command::new(server);
    command.env("RGB_SIM_FAULT", "unplugged");
    let client = SimulatorClient
        .serve_with_lifecycle(TokioChildProcess::new(command)?, lifecycle)
        .await?;
    let peer = client.peer_info().expect("server information");
    assert_eq!(peer.protocol_version, version);
    assert!(peer.capabilities.resources.is_some());

    let tools = client.list_all_tools().await?;
    let set = tools
        .iter()
        .find(|t| t.name == "set_light")
        .expect("set_light");
    assert_eq!(set.meta.as_ref().unwrap()[DEVICE]["dryRun"], true);

    assert!(client.list_all_resource_templates().await?.is_empty());
    let resources = client.list_all_resources().await?;
    let [state] = resources.as_slice() else {
        panic!("expected one resource: {resources:?}")
    };
    let uri = &state.uri;
    if modern {
        let extensions = peer.capabilities.extensions.as_ref().unwrap();
        assert_eq!(
            extensions[DEVICE]["stateResource"].as_str(),
            Some(uri.as_str())
        );
    }
    let read = || client.read_resource(ReadResourceRequestParams::new(uri.as_str()));
    assert_eq!(read_state(read().await?, uri, modern)["on"], false);

    let preview = client
        .call_tool(tool(
            "set_light",
            json!({"brightness":100}),
            json!({"dryRun":true}),
        ))
        .await?;
    assert_eq!(preview.result_type, modern.then_some(ResultType::COMPLETE));
    assert_eq!(preview.meta.as_ref().unwrap()[DEVICE]["dryRun"], true);
    assert_eq!(
        preview.structured_content.unwrap()["would_set"]["brightness"],
        100
    );
    assert_eq!(read_state(read().await?, uri, modern)["on"], false);

    let action = client
        .call_tool(tool(
            "set_light",
            json!({"brightness":100}),
            json!({"idempotencyKey":"rmcp-light-1"}),
        ))
        .await?;
    assert_eq!(action.is_error, Some(false));
    assert_eq!(action.meta.unwrap()[DEVICE]["outcome"], "applied");
    assert_eq!(
        action.structured_content.unwrap()["verification"],
        "pending"
    );

    let last = time::timeout(Duration::from_secs(3), async {
        loop {
            let state = read_state(read().await?, uri, modern);
            if state["verification"] != "pending" {
                break Ok::<_, ServiceError>(state);
            }
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    assert_eq!(last["verification"], "mismatch");

    let strobe = client
        .call_tool(tool("strobe", json!({"rate_hz":5,"count":2}), Value::Null))
        .await?;
    if modern {
        assert_eq!(strobe.is_error, Some(false));
        assert_eq!(strobe.structured_content.unwrap()["effect"], "strobe");
    } else {
        assert_eq!(strobe.is_error, Some(true));
        assert_eq!(strobe.meta.unwrap()[DEVICE]["reason"], "needs_confirmation");
    }

    let missing = client
        .read_resource(ReadResourceRequestParams::new("device://local/missing"))
        .await
        .expect_err("unknown resource");
    let expected = if modern {
        ErrorCode::INVALID_PARAMS
    } else {
        ErrorCode::RESOURCE_NOT_FOUND
    };
    assert!(
        matches!(&missing, ServiceError::McpError(error) if error.code == expected),
        "{version}: {missing}"
    );

    client.cancel().await?;
    println!(
        "MCP {version} passed tool discovery, preview, live read-back and confirmation checks"
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    // An override must point to a simulator since this test auto-approves its
    // simulated hazardous tool. Use the repository example by default.
    let server = std::env::args_os()
        .nth(1)
        .unwrap_or_else(|| "target/debug/examples/sim_stdio".into());
    let server = Path::new(&server);
    for modern in [false, true] {
        time::timeout(Duration::from_secs(10), exercise(server, modern)).await??;
    }
    Ok(())
}
