//! MCP is a local adapter over existing, explicitly authorized FileMaster sessions.
//! It never pairs devices, starts unattended sessions, or opens a TCP listener.
pub mod ipc;
pub mod schema;
pub use ipc::{ClientConfig, ClientGrant, Dispatcher, GrantedClient, IpcServer, ServerHandle};
use rmcp::{
    model::*, service::RequestContext, ErrorData as McpError, RoleServer, ServerHandler, ServiceExt,
};
use serde_json::{json, Value};
use std::borrow::Cow;

#[derive(Clone)]
pub struct Adapter {
    config: ClientConfig,
}
impl Adapter {
    pub fn new(config: ClientConfig) -> Self {
        Self { config }
    }
    pub async fn run_stdio(self) -> anyhow::Result<()> {
        let service = self.serve(rmcp::transport::stdio()).await?;
        service.waiting().await?;
        Ok(())
    }
}
impl ServerHandler for Adapter {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::default();
        info.protocol_version = ProtocolVersion::V_2025_11_25;
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.server_info = Implementation::new("filemaster-mcp", env!("CARGO_PKG_VERSION"));
        info.instructions=Some("Operate only explicitly authorized FileMaster sessions. accepted/running are not effects. os_applied means input injection, not application verification. unknown means query by requestId before any new action. Never infer that a timeout prevented execution. This adapter cannot create authorization or unattended access.".into());
        info
    }
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Owned(vec![
            ProtocolVersion::V_2025_06_18,
            ProtocolVersion::V_2025_11_25,
        ])
    }
    fn get_tool(&self, name: &str) -> Option<Tool> {
        schema::tools().into_iter().find(|t| t.name == name)
    }
    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        if request.is_some_and(|p| p.cursor.is_some()) {
            return Err(McpError::invalid_params(
                "This complete tool list has no cursor",
                None,
            ));
        }
        let mut result = ListToolsResult::default();
        result.tools = schema::tools();
        Ok(result)
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.as_ref();
        if !schema::TOOL_NAMES.contains(&name) {
            return Err(McpError::invalid_params(
                "Unknown FileMaster tool",
                Some(json!({"tool":name})),
            ));
        }
        let args = Value::Object(request.arguments.unwrap_or_default());
        let output = match schema::validate(name, &args) {
            Err(e) => ipc::failure(&args, "invalid_argument", &e, "new_observation_required"),
            Ok(()) => match ipc::call(&self.config, name, args.clone()).await {
                Ok(v) => v,
                Err(_) => {
                    let mut value=ipc::failure(&args,"result_unknown","FileMaster IPC did not return a receipt. The action may have executed; query by requestId after restoring the connection.","query_first");
                    value["status"] = json!("unknown");
                    value
                }
            },
        };
        Ok(to_tool_result(output).into())
    }
}

pub fn to_tool_result(mut output: Value) -> CallToolResult {
    // Core results use the same envelope as desktop calls. Keep the actual image in
    // standard MCP content rather than duplicating megabytes in structuredContent.
    let image = output
        .get_mut("result")
        .and_then(Value::as_object_mut)
        .and_then(|r| r.remove("image"));
    let mut images = Vec::new();
    if let Some(image) = image {
        if let (Some(data), Some(mime)) = (image["data"].as_str(), image["mimeType"].as_str()) {
            if matches!(mime, "image/png" | "image/jpeg" | "image/webp") {
                images.push(ContentBlock::image(data, mime));
                if let Some(r) = output["result"].as_object_mut() {
                    r.insert("imageContentIncluded".into(), json!(true));
                }
            }
        }
    }
    let error = matches!(output["status"].as_str(), Some("failed" | "unknown"))
        || output.get("error").is_some_and(|error| !error.is_null());
    let mut result = if error {
        CallToolResult::structured_error(output)
    } else {
        CallToolResult::structured(output)
    };
    result.content.extend(images);
    result
}
