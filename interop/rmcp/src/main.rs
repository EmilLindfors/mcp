//! Exercise real stdio servers with the Rust MCP SDK: a light whose sensor
//! contradicts the command, and a heat pump nobody can observe. The same
//! client code reads both back. Every structured result is validated against
//! the output schema the server advertised for that tool, and every use of the
//! extension against `extension/device.schema.json`.

use std::{collections::HashMap, error::Error, ffi::OsString, process::Stdio, time::Duration};

use rmcp::{
    ClientHandler, RoleClient, ServiceError,
    model::{
        CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig,
        ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationCapability, ErrorCode,
        ErrorData, Implementation, ProtocolVersion, ReadResourceRequestParams, ReadResourceResult,
        ResourceContents, ResultType,
    },
    service::{ClientLifecycleMode, ClientServiceExt, RequestContext, RunningService},
    transport::{
        IntoTransport, StreamableHttpClientTransport, TokioChildProcess,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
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

fn extension_schema(definition: &str) -> jsonschema::Validator {
    let text = include_str!("../../../extension/device.schema.json");
    let mut schema: Value = serde_json::from_str(text).expect("extension schema");
    schema["$ref"] = format!("#/$defs/{definition}").into();
    jsonschema::validator_for(&schema).expect("valid extension schema")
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

struct Session {
    client: RunningService<RoleClient, SimulatorClient>,
    schemas: HashMap<String, jsonschema::Validator>,
    result_meta: jsonschema::Validator,
    device_state: jsonschema::Validator,
    state_uri: String,
    modern: bool,
}

impl Session {
    async fn start(
        mut command: Command,
        fault: (&str, &str),
        modern: bool,
    ) -> Result<Self, Box<dyn Error>> {
        command.env(fault.0, fault.1);
        Self::connect(TokioChildProcess::new(command)?, modern).await
    }

    async fn connect<E: Error + Send + Sync + 'static, A>(
        transport: impl IntoTransport<RoleClient, E, A>,
        modern: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let version = version(modern);
        let lifecycle = if modern {
            ClientLifecycleMode::Discover {
                preferred_versions: vec![version.clone()],
            }
        } else {
            ClientLifecycleMode::Initialize
        };
        let client = SimulatorClient
            .serve_with_lifecycle(transport, lifecycle)
            .await?;
        let peer = client.peer_info().expect("server information");
        assert_eq!(peer.protocol_version, version);
        assert!(peer.capabilities.resources.is_some());

        let mut schemas = HashMap::new();
        let tool_meta = extension_schema("ToolMeta");
        for tool in client.list_all_tools().await? {
            let meta = &tool.meta.as_ref().expect("tool metadata")[DEVICE];
            tool_meta.validate(meta).map_err(|e| e.to_string())?;
            let schema = tool.output_schema.as_ref().expect("output schema");
            let schema = Value::Object((**schema).clone());
            schemas.insert(tool.name.to_string(), jsonschema::validator_for(&schema)?);
        }

        assert!(client.list_all_resource_templates().await?.is_empty());
        let resources = client.list_all_resources().await?;
        let [state] = resources.as_slice() else {
            panic!("expected one resource: {resources:?}")
        };
        let state_uri = state.uri.to_string();
        if modern {
            let extensions = peer.capabilities.extensions.as_ref().unwrap();
            assert_eq!(
                extensions[DEVICE]["stateResource"].as_str(),
                Some(state_uri.as_str())
            );
        }
        Ok(Session {
            client,
            schemas,
            result_meta: extension_schema("ResultMeta"),
            device_state: extension_schema("State"),
            state_uri,
            modern,
        })
    }

    fn check(&self, tool: &str, value: &Value) {
        if let Err(e) = self.schemas[tool].validate(value) {
            panic!("{tool} violates its output schema: {e}\n{value}");
        }
        if let Err(e) = self.device_state.validate(value) {
            panic!("{tool} violates the extension's state schema: {e}\n{value}");
        }
    }

    /// Call a tool. A success must carry a result that satisfies its schema.
    async fn call(
        &self,
        name: &'static str,
        args: Value,
        controls: Value,
    ) -> Result<CallToolResult, ServiceError> {
        let result = self.client.call_tool(tool(name, args, controls)).await?;
        let meta = &result.meta.as_ref().expect("result metadata")[DEVICE];
        if let Err(e) = self.result_meta.validate(meta) {
            panic!("{name} violates the extension's result schema: {e}\n{meta}");
        }
        match &result.structured_content {
            Some(value) => self.check(name, value),
            None => assert_eq!(result.is_error, Some(true), "{name}: {result:?}"),
        }
        Ok(result)
    }

    async fn state(&self) -> Result<Value, ServiceError> {
        let request = ReadResourceRequestParams::new(self.state_uri.as_str());
        let result = self.client.read_resource(request).await?;
        let state = read_state(result, &self.state_uri, self.modern);
        self.check("read_state", &state);
        Ok(state)
    }

    /// Read back until the device has gathered the evidence it can. This
    /// uses only the state fields that the extension requires of every device.
    async fn settled(&self) -> Result<Value, Box<dyn Error>> {
        Ok(time::timeout(Duration::from_secs(3), async {
            loop {
                let state = self.state().await?;
                if state["verification"] != "pending" {
                    break Ok::<_, ServiceError>(state);
                }
                time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await??)
    }

    async fn finish(self, device: &str) -> Result<(), Box<dyn Error>> {
        let missing = self
            .client
            .read_resource(ReadResourceRequestParams::new("device://local/missing"))
            .await
            .expect_err("unknown resource");
        let expected = if self.modern {
            ErrorCode::INVALID_PARAMS
        } else {
            ErrorCode::RESOURCE_NOT_FOUND
        };
        assert!(
            matches!(&missing, ServiceError::McpError(error) if error.code == expected),
            "{missing}"
        );
        self.client.cancel().await?;
        println!("MCP {} passed with the {device}", version(self.modern));
        Ok(())
    }
}

fn version(modern: bool) -> ProtocolVersion {
    if modern {
        ProtocolVersion::V_2026_07_28
    } else {
        ProtocolVersion::V_2025_11_25
    }
}

/// The driver accepts commands, but the sensor sees no light.
async fn unplugged_light(s: Session) -> Result<(), Box<dyn Error>> {
    let modern = s.modern;
    assert_eq!(s.state().await?["on"], false);

    let args = json!({"brightness":100});
    let preview = s
        .call("set_light", args.clone(), json!({"dryRun":true}))
        .await?;
    assert_eq!(preview.result_type, modern.then_some(ResultType::COMPLETE));
    assert_eq!(preview.meta.unwrap()[DEVICE]["dryRun"], true);
    assert_eq!(
        preview.structured_content.unwrap()["preview"]["would_set"]["brightness"],
        100
    );
    assert_eq!(s.state().await?["on"], false);

    let key = json!({"idempotencyKey":"rmcp-light-1"});
    let action = s.call("set_light", args, key).await?;
    assert_eq!(action.is_error, Some(false));
    assert_eq!(action.meta.unwrap()[DEVICE]["outcome"], "applied");
    assert_eq!(
        action.structured_content.unwrap()["verification"],
        "pending"
    );
    assert_eq!(s.settled().await?["verification"], "mismatch");

    let strobe = s
        .call("strobe", json!({"rate_hz":5,"count":2}), Value::Null)
        .await?;
    if modern {
        assert_eq!(strobe.is_error, Some(false));
        assert_eq!(strobe.structured_content.unwrap()["effect"], "strobe");
    } else {
        assert_eq!(strobe.is_error, Some(true));
        assert_eq!(strobe.meta.unwrap()[DEVICE]["reason"], "needs_confirmation");
    }
    s.finish("unplugged light").await
}

/// The same light, as it is served by itself on a network.
async fn light_over_http(mut server: Command, modern: bool) -> Result<(), Box<dyn Error>> {
    let mut server = server
        .env("RGB_SIM_FAULT", "unplugged")
        .env("RGB_SIM_HTTP", "127.0.0.1:0")
        .env("RGB_SIM_TOKEN", "simulator")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut url = String::new();
    BufReader::new(server.stdout.take().expect("piped"))
        .read_line(&mut url)
        .await?;
    let config =
        |token: &str| StreamableHttpClientTransportConfig::with_uri(url.trim()).auth_header(token);
    let stranger = StreamableHttpClientTransport::from_config(config("wrong"));
    assert!(Session::connect(stranger, modern).await.is_err());
    let client = StreamableHttpClientTransport::from_config(config("simulator"));
    unplugged_light(Session::connect(client, modern).await?).await?;
    println!("  over HTTP");
    Ok(())
}

/// IR is sent but never arrives. The device can't know, and must not claim to.
async fn unreachable_heat_pump(server: Command, modern: bool) -> Result<(), Box<dyn Error>> {
    let s = Session::start(server, ("HEATPUMP_SIM_FAULT", "blocked"), modern).await?;
    let boot = s.state().await?;
    assert_eq!(boot["power"], false);
    assert_eq!(boot["source"], "estimated");

    let args = json!({"mode":"heat","target":22,"for_min":30});
    let preview = s
        .call("set_climate", args.clone(), json!({"dryRun":true}))
        .await?;
    assert_eq!(preview.meta.unwrap()[DEVICE]["dryRun"], true);
    assert_eq!(
        preview.structured_content.unwrap()["preview"]["would_set"]["target"],
        22
    );
    assert_eq!(s.state().await?["source"], "estimated", "nothing was sent");

    let key = json!({"idempotencyKey":"rmcp-heat-1"});
    for _ in 0..2 {
        // The second call is inside the rate limit, so only a replay passes.
        let action = s.call("set_climate", args.clone(), key.clone()).await?;
        assert_eq!(action.is_error, Some(false));
        assert_eq!(action.meta.unwrap()[DEVICE]["outcome"], "unknown");
    }
    let state = s.settled().await?;
    assert_eq!(state["power"], true);
    assert_eq!(state["source"], "commanded");
    assert_eq!(state["verification"], "unverified");
    s.finish("unreachable heat pump").await
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    // Overrides must point to simulators, since this test auto-approves
    // hazardous tools and starts the heat pump. Defaults are the examples.
    let mut args = std::env::args_os().skip(1);
    let mut server = |default: &str| args.next().unwrap_or_else(|| OsString::from(default));
    let light = server("target/debug/examples/sim_stdio");
    let heat_pump = server("target/debug/examples/heatpump_stdio");
    let limit = Duration::from_secs(10);
    for modern in [false, true] {
        time::timeout(limit, async {
            let unplugged = ("RGB_SIM_FAULT", "unplugged");
            let session = Session::start(Command::new(&light), unplugged, modern).await?;
            unplugged_light(session).await
        })
        .await??;
        time::timeout(limit, light_over_http(Command::new(&light), modern)).await??;
        time::timeout(
            limit,
            unreachable_heat_pump(Command::new(&heat_pump), modern),
        )
        .await??;
    }
    Ok(())
}
