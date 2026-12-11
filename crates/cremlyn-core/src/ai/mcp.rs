//! MCP configuration and trust checks shared by protocol clients.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write as _};
use std::os::fd::AsFd as _;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ureq::http::{HeaderValue, Uri};

use super::extensions::{valid_extension_name, validate_fixed_command};
use super::policy::WorkspacePolicy;
use super::redact_secrets;
use super::sandbox::{self, PrivateDirectory, WorkspaceSandbox};
use crate::error::CremlynError;

const MAX_DISCOVERED_TOOLS: usize = 128;
const MAX_MCP_RESPONSE_BYTES: usize = 1024 * 1024;

fn invalid(message: &str) -> CremlynError {
    CremlynError::Ai(message.into())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpTransport {
    Stdio {
        program: PathBuf,
        #[serde(default)]
        args: Vec<String>,
    },
    Https {
        url: String,
    },
}

/// User-configured policy. Each remote operation requires an exact allowlist
/// entry plus authorization from the workspace action gate.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpServerPolicy {
    pub tools: Vec<String>,
    pub resources: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    pub transport: McpTransport,
    pub timeout_seconds: u64,
    pub max_output_bytes: usize,
    #[serde(default)]
    pub policy: McpServerPolicy,
}

/// Provider-neutral MCP action that the workspace gate must authorize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpAction<'a> {
    Connect,
    DiscoverTools,
    CallTool(&'a str),
    ReadResource(&'a str),
}

#[derive(Debug, Clone)]
pub struct McpTool {
    pub namespaced_name: String,
    pub server_name: String,
    pub tool_name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTool {
    name: String,
    #[serde(default)]
    description: String,
    input_schema: Value,
}

fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 96
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_resource_uri(uri: &str) -> bool {
    uri.len() <= 2048
        && uri.split_once(':').is_some_and(|(scheme, rest)| {
            !scheme.is_empty()
                && scheme.as_bytes()[0].is_ascii_alphabetic()
                && scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
                && !rest.is_empty()
        })
        && !uri.chars().any(|ch| ch.is_control() || ch.is_whitespace())
}

impl McpServerConfig {
    pub fn validate(&self) -> Result<Duration, CremlynError> {
        if !valid_extension_name(&self.name, 24)
            || !self.name.bytes().all(|byte| !byte.is_ascii_uppercase())
        {
            return Err(invalid(
                "MCP server name must be a lowercase letter, number, or hyphen identifier",
            ));
        }
        if !(1..=120).contains(&self.timeout_seconds)
            || !(1..=MAX_MCP_RESPONSE_BYTES).contains(&self.max_output_bytes)
        {
            return Err(invalid(
                "MCP server timeout or output limit is out of range",
            ));
        }
        if self.policy.tools.len() > MAX_DISCOVERED_TOOLS
            || self.policy.resources.len() > MAX_DISCOVERED_TOOLS
            || !self.policy.tools.iter().all(|name| valid_tool_name(name))
            || !self
                .policy
                .resources
                .iter()
                .all(|uri| valid_resource_uri(uri))
        {
            return Err(invalid("invalid MCP server policy"));
        }
        match &self.transport {
            McpTransport::Stdio { program, args } => validate_fixed_command(program, args)?,
            McpTransport::Https { url } => {
                let uri: Uri = url.parse().map_err(|_| invalid("invalid MCP server URL"))?;
                if uri.scheme_str() != Some("https")
                    || !uri
                        .authority()
                        .is_some_and(|authority| !authority.as_str().contains('@'))
                    || uri.host().is_none_or(str::is_empty)
                    || uri.query().is_some()
                    || url.contains('#')
                {
                    return Err(invalid(
                        "MCP URL must use HTTPS with a host and no embedded credentials, query, or fragment",
                    ));
                }
            }
        }
        Ok(Duration::from_secs(self.timeout_seconds))
    }

    fn ensure_enabled(&self) -> Result<(), CremlynError> {
        self.validate()?;
        if !self.enabled {
            return Err(invalid("MCP server is disabled"));
        }
        Ok(())
    }

    /// Resolve a tool or resource against local policy and the workspace gate.
    /// A transport must invoke this immediately before the corresponding request.
    pub fn authorize(
        &self,
        action: McpAction<'_>,
        gate: impl FnOnce(&str, McpAction<'_>) -> Result<(), CremlynError>,
    ) -> Result<(), CremlynError> {
        self.ensure_enabled()?;
        let permitted = match action {
            McpAction::Connect | McpAction::DiscoverTools => true,
            McpAction::CallTool(name) => self.policy.tools.iter().any(|allowed| allowed == name),
            McpAction::ReadResource(uri) => {
                self.policy.resources.iter().any(|allowed| allowed == uri)
            }
        };
        if !permitted {
            return Err(invalid("MCP action is outside the server allowlist"));
        }
        gate(&self.name, action)
    }

    /// Parse one already bounded `tools/list` result page returned by a client.
    /// The returned cursor belongs only to this server and is safe to use as data.
    pub fn parse_tools(
        &self,
        result: &[u8],
    ) -> Result<(Vec<McpTool>, Option<String>), CremlynError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ToolsPage {
            tools: Vec<WireTool>,
            next_cursor: Option<String>,
        }

        self.ensure_enabled()?;
        if result.len() > self.max_output_bytes {
            return Err(invalid("MCP discovery output exceeds the configured limit"));
        }
        let page: ToolsPage =
            serde_json::from_slice(result).map_err(|_| invalid("invalid MCP discovery result"))?;
        if page.tools.len() > MAX_DISCOVERED_TOOLS
            || page
                .next_cursor
                .as_ref()
                .is_some_and(|cursor| cursor.len() > 2048)
        {
            return Err(invalid(
                "MCP discovery returned too many tools or an oversized cursor",
            ));
        }
        let mut tools = BTreeMap::new();
        for tool in page.tools {
            if !valid_tool_name(&tool.name)
                || tool.description.len() > 4096
                || tool.input_schema.get("type") != Some(&Value::String("object".into()))
            {
                return Err(invalid(
                    "invalid MCP tool name, description, or input schema",
                ));
            }
            let namespaced_name = format!("mcp__{}__{}", self.name, tool.name);
            let description = redact_secrets(&tool.description).text;
            let schema = serde_json::to_string(&tool.input_schema)
                .map_err(|_| invalid("invalid MCP tool schema"))?;
            // Refuse schemas containing secrets rather than changing argument semantics.
            if redact_secrets(&schema).redactions > 0 {
                return Err(invalid("MCP tool schema contains redacted material"));
            }
            let tool = McpTool {
                namespaced_name: namespaced_name.clone(),
                server_name: self.name.clone(),
                tool_name: tool.name,
                description,
                input_schema: tool.input_schema,
            };
            if tools.insert(namespaced_name, tool).is_some() {
                return Err(invalid("duplicate MCP tool name"));
            }
        }
        Ok((tools.into_values().collect(), page.next_cursor))
    }

    /// Bound and redact a textual transport result before entering AI context.
    pub fn redact_output(&self, output: &[u8]) -> Result<String, CremlynError> {
        self.ensure_enabled()?;
        if output.len() > self.max_output_bytes {
            return Err(invalid("MCP output exceeds the configured limit"));
        }
        let text = std::str::from_utf8(output).map_err(|_| invalid("invalid MCP text output"))?;
        let clean = redact_secrets(text).text;
        if clean.len() > self.max_output_bytes {
            return Err(invalid("redacted MCP output exceeds the configured limit"));
        }
        Ok(clean)
    }
}

/// Validate all server entries and reject duplicate namespace owners.
pub fn validate_servers(configs: &[McpServerConfig]) -> Result<(), CremlynError> {
    let mut names = std::collections::BTreeSet::new();
    for server in configs {
        server.validate()?;
        if !names.insert(&server.name) {
            return Err(invalid("duplicate MCP server name"));
        }
    }
    Ok(())
}

const MCP_PROTOCOL_VERSION: &str = "2025-11-25";
const MAX_MCP_REQUEST_BYTES: usize = 64 * 1024;

/// A stateless Streamable HTTP MCP client with explicit bearer authentication.
/// The workspace supplies the bearer token separately from server settings.
/// Server-initiated requests, sessions, and SSE resumption are unsupported.
pub struct McpHttpsClient {
    config: McpServerConfig,
    agent: ureq::Agent,
    authorization: Option<HeaderValue>,
    protocol_version: String,
    next_id: u64,
    tools: bool,
    resources: bool,
}

impl McpHttpsClient {
    /// Negotiate the protocol and send the initialized notification. The gate
    /// must approve network access to the configured server.
    pub fn connect(
        config: McpServerConfig,
        bearer_token: Option<&str>,
        gate: impl FnOnce(&str, McpAction<'_>, &Value) -> Result<(), CremlynError>,
    ) -> Result<Self, CremlynError> {
        if !matches!(config.transport, McpTransport::Https { .. }) {
            return Err(invalid("HTTPS client requires an HTTPS MCP transport"));
        }
        let timeout = config.validate()?;
        let authorization = bearer_token
            .map(|token| {
                if token.is_empty()
                    || token.len() > 4096
                    || !token.bytes().all(|byte| byte.is_ascii_graphic())
                {
                    return Err(invalid("invalid MCP bearer credential"));
                }
                let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| invalid("invalid MCP bearer credential"))?;
                value.set_sensitive(true);
                Ok(value)
            })
            .transpose()?;
        let params = initialization_params();
        config.authorize(McpAction::Connect, |server, action| {
            gate(server, action, &params)
        })?;
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .proxy(None)
            .max_redirects(0)
            .build()
            .into();
        let mut client = Self {
            config,
            agent,
            authorization,
            protocol_version: String::new(),
            next_id: 1,
            tools: false,
            resources: false,
        };
        let result = client.request("initialize", params)?;
        let (version, tools, resources) = negotiated_capabilities(&result)?;
        client.protocol_version = version.to_owned();
        client.tools = tools;
        client.resources = resources;
        let response =
            client.post(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        if response.status().as_u16() != 202 {
            return Err(invalid("MCP server rejected the initialized notification"));
        }
        Ok(client)
    }

    pub fn list_tools(
        &mut self,
        cursor: Option<&str>,
        gate: impl FnOnce(&str, McpAction<'_>, &Value) -> Result<(), CremlynError>,
    ) -> Result<(Vec<McpTool>, Option<String>), CremlynError> {
        if !self.tools {
            return Err(invalid("MCP server does not advertise tools"));
        }
        let params = discovery_params(cursor)?;
        authorize_params(&self.config, McpAction::DiscoverTools, &params, gate)?;
        let result = self.request("tools/list", params)?;
        let result =
            serde_json::to_vec(&result).map_err(|_| invalid("invalid MCP discovery result"))?;
        self.config.parse_tools(&result)
    }

    pub fn call_tool(
        &mut self,
        name: &str,
        arguments: &Value,
        gate: impl FnOnce(&str, McpAction<'_>, &Value) -> Result<(), CremlynError>,
    ) -> Result<String, CremlynError> {
        if !self.tools || !arguments.is_object() {
            return Err(invalid(
                "MCP tool calls require server tool support and object arguments",
            ));
        }
        let params = json!({ "name": name, "arguments": arguments });
        self.authorized_result(
            McpAction::CallTool(name),
            "tools/call",
            params,
            "content",
            gate,
        )
    }

    pub fn read_resource(
        &mut self,
        uri: &str,
        gate: impl FnOnce(&str, McpAction<'_>, &Value) -> Result<(), CremlynError>,
    ) -> Result<String, CremlynError> {
        if !self.resources {
            return Err(invalid("MCP server does not advertise resources"));
        }
        let params = json!({ "uri": uri });
        self.authorized_result(
            McpAction::ReadResource(uri),
            "resources/read",
            params,
            "contents",
            gate,
        )
    }

    fn authorized_result(
        &mut self,
        action: McpAction<'_>,
        method: &str,
        params: Value,
        expected_field: &str,
        gate: impl FnOnce(&str, McpAction<'_>, &Value) -> Result<(), CremlynError>,
    ) -> Result<String, CremlynError> {
        authorize_params(&self.config, action, &params, gate)?;
        let result = self.request(method, params)?;
        operation_text(&self.config, &result, expected_field)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, CremlynError> {
        let (id, message) = request_message(&mut self.next_id, method, params)?;
        let mut response = self.post(&message)?;
        if response.status().as_u16() != 200 {
            return Err(invalid("MCP server rejected the request"));
        }
        let media_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim);
        let is_json =
            media_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json"));
        let is_stream =
            media_type.is_some_and(|value| value.eq_ignore_ascii_case("text/event-stream"));
        let body = response
            .body_mut()
            .with_config()
            .limit(self.config.max_output_bytes as u64);
        if is_json {
            let body = body
                .read_to_vec()
                .map_err(|_| invalid("could not read bounded MCP response"))?;
            let message =
                serde_json::from_slice(&body).map_err(|_| invalid("invalid JSON MCP response"))?;
            rpc_result(message, id)
        } else if is_stream {
            rpc_stream_result(BufReader::new(body.reader()), id)
        } else {
            Err(invalid("MCP server returned an unsupported content type"))
        }
    }

    fn post(&self, message: &Value) -> Result<ureq::http::Response<ureq::Body>, CremlynError> {
        let McpTransport::Https { url } = &self.config.transport else {
            return Err(invalid("invalid HTTPS MCP transport"));
        };
        let body = serde_json::to_vec(message).map_err(|_| invalid("invalid MCP request"))?;
        if body.len() > MAX_MCP_REQUEST_BYTES {
            return Err(invalid("MCP request is oversized"));
        }
        let mut request = self
            .agent
            .post(url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        if !self.protocol_version.is_empty() {
            request = request.header("MCP-Protocol-Version", &self.protocol_version);
        }
        if let Some(credential) = &self.authorization {
            request = request.header("Authorization", credential.clone());
        }
        let response = request
            .send(&body)
            .map_err(|_| invalid("HTTPS MCP request failed"))?;
        if response.headers().contains_key("MCP-Session-Id") {
            return Err(invalid("this MCP client supports stateless servers only"));
        }
        Ok(response)
    }
}

/// A newline-framed MCP session in the read-only workspace sandbox.
pub struct McpStdioClient<'a> {
    config: McpServerConfig,
    transport: StdioConnection,
    _workspace: Option<PrivateDirectory>,
    cancelled: &'a dyn Fn() -> bool,
    timeout: Duration,
    next_id: u64,
    tools: bool,
    resources: bool,
}

impl<'a> McpStdioClient<'a> {
    /// Authorize the configured program and negotiate a session inside the sandbox.
    ///
    /// # Errors
    ///
    /// Fails if the gate refuses the server, isolation is unavailable, or the
    /// configured server fails to complete the handshake within its limits.
    pub fn connect(
        config: McpServerConfig,
        sandbox: &WorkspaceSandbox,
        policy: &WorkspacePolicy,
        cancelled: &'a dyn Fn() -> bool,
        gate: impl FnOnce(&str, McpAction<'_>, &Value) -> Result<(), CremlynError>,
    ) -> Result<Self, CremlynError> {
        let McpTransport::Stdio { program, args } = &config.transport else {
            return Err(invalid("stdio client requires a stdio MCP transport"));
        };
        let timeout = config.validate()?;
        let params = initialization_params();
        check_stdio_deadline(cancelled, Instant::now() + timeout)?;
        config.authorize(McpAction::Connect, |server, action| {
            gate(server, action, &params)
        })?;
        let (command, workspace) = sandbox.workspace_program(policy, program, args, &cancelled)?;
        Self::initialize(config, command, Some(workspace), cancelled, timeout, params)
    }

    fn initialize(
        config: McpServerConfig,
        command: Command,
        workspace: Option<PrivateDirectory>,
        cancelled: &'a dyn Fn() -> bool,
        timeout: Duration,
        params: Value,
    ) -> Result<Self, CremlynError> {
        check_stdio_deadline(cancelled, Instant::now() + timeout)?;
        let mut client = Self {
            config,
            transport: StdioConnection::spawn(command)?,
            _workspace: workspace,
            cancelled,
            timeout,
            next_id: 1,
            tools: false,
            resources: false,
        };
        let result = client.request("initialize", params)?;
        let (_, tools, resources) = negotiated_capabilities(&result)?;
        client.tools = tools;
        client.resources = resources;
        client.transport.write_message(
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            Instant::now() + timeout,
            cancelled,
        )?;
        Ok(client)
    }

    /// Discover one page of tools, subject to the workspace gate.
    ///
    /// # Errors
    ///
    /// Fails on denial, unsupported capabilities, malformed data, or I/O errors.
    pub fn list_tools(
        &mut self,
        cursor: Option<&str>,
        gate: impl FnOnce(&str, McpAction<'_>, &Value) -> Result<(), CremlynError>,
    ) -> Result<(Vec<McpTool>, Option<String>), CremlynError> {
        self.ensure_active()?;
        if !self.tools {
            return Err(invalid("MCP server does not advertise tools"));
        }
        let params = discovery_params(cursor)?;
        authorize_params(&self.config, McpAction::DiscoverTools, &params, gate)?;
        let result = self.request("tools/list", params)?;
        let result =
            serde_json::to_vec(&result).map_err(|_| invalid("invalid MCP discovery result"))?;
        self.config.parse_tools(&result)
    }

    /// Call an allowlisted tool with the exact arguments seen by the gate.
    ///
    /// # Errors
    ///
    /// Fails on denial, invalid arguments, an invalid tool response, or I/O errors.
    pub fn call_tool(
        &mut self,
        name: &str,
        arguments: &Value,
        gate: impl FnOnce(&str, McpAction<'_>, &Value) -> Result<(), CremlynError>,
    ) -> Result<String, CremlynError> {
        self.ensure_active()?;
        if !self.tools || !arguments.is_object() {
            return Err(invalid(
                "MCP tool calls require server tool support and object arguments",
            ));
        }
        let params = json!({"name":name,"arguments":arguments});
        authorize_params(&self.config, McpAction::CallTool(name), &params, gate)?;
        let result = self.request("tools/call", params)?;
        operation_text(&self.config, &result, "content")
    }

    /// Read an allowlisted resource after checking the workspace gate.
    ///
    /// # Errors
    ///
    /// Fails on denial, unsupported capabilities, an invalid response, or I/O errors.
    pub fn read_resource(
        &mut self,
        uri: &str,
        gate: impl FnOnce(&str, McpAction<'_>, &Value) -> Result<(), CremlynError>,
    ) -> Result<String, CremlynError> {
        self.ensure_active()?;
        if !self.resources {
            return Err(invalid("MCP server does not advertise resources"));
        }
        let params = json!({"uri":uri});
        authorize_params(&self.config, McpAction::ReadResource(uri), &params, gate)?;
        let result = self.request("resources/read", params)?;
        operation_text(&self.config, &result, "contents")
    }

    fn ensure_active(&mut self) -> Result<(), CremlynError> {
        if (self.cancelled)() {
            self.transport.close();
            return Err(invalid("stdio MCP request cancelled"));
        }
        if self.transport.child.is_none() {
            return Err(invalid("stdio MCP session is closed"));
        }
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, CremlynError> {
        let (id, message) = request_message(&mut self.next_id, method, params)?;
        let result = self.transport.exchange(
            id,
            &message,
            self.config.max_output_bytes,
            Instant::now() + self.timeout,
            self.cancelled,
        );
        if result.is_err() {
            self.transport.close();
        }
        result
    }
}

struct StdioConnection {
    child: Option<Child>,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl StdioConnection {
    fn spawn(mut command: Command) -> Result<Self, CremlynError> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| invalid("could not start the confined MCP server"))?;
        let pipes = (|| {
            let input = child
                .stdin
                .take()
                .ok_or_else(|| invalid("missing MCP input pipe"))?;
            let output = child
                .stdout
                .take()
                .ok_or_else(|| invalid("missing MCP output pipe"))?;
            for pipe in [input.as_fd(), output.as_fd()] {
                let flags = fcntl_getfl(pipe).map_err(io::Error::from)?;
                fcntl_setfl(pipe, flags | OFlags::NONBLOCK).map_err(io::Error::from)?;
            }
            Ok::<_, CremlynError>((input, output))
        })();
        if let Ok((input, output)) = pipes {
            Ok(Self {
                child: Some(child),
                input: Some(input),
                output: BufReader::new(output),
            })
        } else {
            sandbox::stop(&mut child);
            Err(invalid("could not open confined MCP pipes"))
        }
    }

    fn close(&mut self) {
        self.input = None;
        if let Some(mut child) = self.child.take() {
            sandbox::stop(&mut child);
        }
    }

    fn exchange(
        &mut self,
        id: u64,
        message: &Value,
        mut budget: usize,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value, CremlynError> {
        self.write_message(message, deadline, cancelled)?;
        loop {
            let message = self.read_message(&mut budget, deadline, cancelled)?;
            if message.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
                && let Some(method) = message.get("method").and_then(Value::as_str)
            {
                if let Some(id) = message
                    .get("id")
                    .filter(|id| id.is_string() || id.is_i64() || id.is_u64())
                {
                    let response = if method == "ping" {
                        json!({"jsonrpc":"2.0","id":id,"result":{}})
                    } else {
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not supported"}})
                    };
                    self.write_message(&response, deadline, cancelled)?;
                    continue;
                }
                if method.starts_with("notifications/") && message.get("id").is_none() {
                    continue;
                }
            }
            return rpc_result(message, id);
        }
    }

    fn write_message(
        &mut self,
        message: &Value,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), CremlynError> {
        let mut bytes = serde_json::to_vec(message).map_err(|_| invalid("invalid MCP request"))?;
        bytes.push(b'\n');
        if bytes.len() > MAX_MCP_REQUEST_BYTES {
            return Err(invalid("MCP request is oversized"));
        }
        let input = self
            .input
            .as_mut()
            .ok_or_else(|| invalid("stdio MCP session is closed"))?;
        let mut remaining = bytes.as_slice();
        while !remaining.is_empty() {
            check_stdio_deadline(cancelled, deadline)?;
            match input.write(remaining) {
                Ok(0) => return Err(invalid("stdio MCP server stopped reading requests")),
                Ok(written) => remaining = &remaining[written..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(STDIO_POLL)
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err(invalid("could not send stdio MCP request")),
            }
        }
        Ok(())
    }

    fn read_message(
        &mut self,
        budget: &mut usize,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value, CremlynError> {
        let mut frame = Vec::new();
        loop {
            check_stdio_deadline(cancelled, deadline)?;
            let bytes = match self.output.fill_buf() {
                Ok([]) => return Err(invalid("stdio MCP server ended before its response")),
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(STDIO_POLL);
                    continue;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(invalid("could not read stdio MCP response")),
            };
            let newline = bytes.iter().position(|byte| *byte == b'\n');
            let count = newline.map_or(bytes.len(), |index| index + 1);
            *budget = budget
                .checked_sub(count)
                .ok_or_else(|| invalid("stdio MCP response exceeds the configured limit"))?;
            frame.extend_from_slice(&bytes[..count]);
            self.output.consume(count);
            if newline.is_some() {
                return serde_json::from_slice(&frame)
                    .map_err(|_| invalid("invalid stdio MCP response"));
            }
        }
    }
}

impl Drop for StdioConnection {
    fn drop(&mut self) {
        self.close();
    }
}

const STDIO_POLL: Duration = Duration::from_millis(15);

fn check_stdio_deadline(
    cancelled: &dyn Fn() -> bool,
    deadline: Instant,
) -> Result<(), CremlynError> {
    if cancelled() {
        return Err(invalid("stdio MCP request cancelled"));
    }
    if Instant::now() >= deadline {
        return Err(invalid("stdio MCP request timed out"));
    }
    Ok(())
}

fn initialization_params() -> Value {
    json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": {"name": "cremlyn", "version": env!("CARGO_PKG_VERSION")}
    })
}

fn negotiated_capabilities(result: &Value) -> Result<(&str, bool, bool), CremlynError> {
    let version = result
        .get("protocolVersion")
        .and_then(Value::as_str)
        .filter(|version| matches!(*version, MCP_PROTOCOL_VERSION | "2025-06-18" | "2025-03-26"))
        .ok_or_else(|| invalid("unsupported MCP protocol version"))?;
    let capabilities = result
        .get("capabilities")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("MCP initialization omitted server capabilities"))?;
    Ok((
        version,
        capabilities.get("tools").is_some_and(Value::is_object),
        capabilities.get("resources").is_some_and(Value::is_object),
    ))
}

fn discovery_params(cursor: Option<&str>) -> Result<Value, CremlynError> {
    if cursor.is_some_and(|cursor| cursor.len() > 2048) {
        return Err(invalid("MCP discovery cursor is oversized"));
    }
    Ok(cursor.map_or_else(|| json!({}), |cursor| json!({ "cursor": cursor })))
}

fn authorize_params(
    config: &McpServerConfig,
    action: McpAction<'_>,
    params: &Value,
    gate: impl FnOnce(&str, McpAction<'_>, &Value) -> Result<(), CremlynError>,
) -> Result<(), CremlynError> {
    let serialized =
        serde_json::to_string(params).map_err(|_| invalid("invalid MCP request parameters"))?;
    if serialized.len() > MAX_MCP_REQUEST_BYTES || redact_secrets(&serialized).redactions > 0 {
        return Err(invalid(
            "MCP request parameters are oversized or contain redacted material",
        ));
    }
    config.authorize(action, |server, action| gate(server, action, params))
}

fn operation_text(
    config: &McpServerConfig,
    result: &Value,
    expected_field: &str,
) -> Result<String, CremlynError> {
    let content = result
        .get(expected_field)
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("invalid MCP operation result"))?;
    let text = content
        .iter()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() && !content.is_empty() {
        return Err(invalid(
            "MCP operation returned no supported textual content",
        ));
    }
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Err(invalid("MCP tool reported an operation error"));
    }
    config.redact_output(text.as_bytes())
}

fn request_message(
    next_id: &mut u64,
    method: &str,
    params: Value,
) -> Result<(u64, Value), CremlynError> {
    let id = *next_id;
    *next_id = id
        .checked_add(1)
        .ok_or_else(|| invalid("MCP request ID exhausted"))?;
    Ok((
        id,
        json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}),
    ))
}

fn rpc_result(mut message: Value, id: u64) -> Result<Value, CremlynError> {
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || message.get("id").and_then(Value::as_u64) != Some(id)
        || message.get("error").is_some()
        || message.get("method").is_some()
    {
        return Err(invalid("invalid or failed MCP JSON-RPC response"));
    }
    message
        .as_object_mut()
        .and_then(|object| object.remove("result"))
        .filter(Value::is_object)
        .ok_or_else(|| invalid("MCP JSON-RPC response omitted its result object"))
}

fn rpc_stream_result(mut reader: impl BufRead, id: u64) -> Result<Value, CremlynError> {
    let mut data = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        let count = reader
            .read_line(&mut line)
            .map_err(|_| invalid("could not read bounded MCP event"))?;
        if count == 0 {
            return Err(invalid("MCP event stream ended before the response"));
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() && !data.is_empty() {
            if data.trim().is_empty() {
                data.clear();
                continue;
            }
            let message: Value =
                serde_json::from_str(&data).map_err(|_| invalid("invalid MCP JSON event"))?;
            data.clear();
            if message.get("method").is_some() && message.get("id").is_none() {
                // Server notifications do not authorize any local application action.
                continue;
            }
            return rpc_result(message, id);
        }
        if let Some(value) = line.strip_prefix("data:") {
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
            data.push('\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::os::unix::process::CommandExt as _;

    fn stdio_fixture<'a>(
        script: &str,
        max_output_bytes: usize,
        cancelled: &'a dyn Fn() -> bool,
    ) -> Result<McpStdioClient<'a>, CremlynError> {
        let mut config = server("https://unused.invalid");
        config.transport = McpTransport::Stdio {
            program: "/usr/bin/sh".into(),
            args: Vec::new(),
        };
        config
            .policy
            .resources
            .push(String::from("fixture:available"));
        config.max_output_bytes = max_output_bytes;
        let mut command = Command::new("/usr/bin/sh");
        command.args(["-c", script]).env_clear().process_group(0);
        McpStdioClient::initialize(
            config,
            command,
            None,
            cancelled,
            Duration::from_secs(2),
            initialization_params(),
        )
    }

    #[test]
    fn stdio_negotiates_and_checks_exact_actions_before_sending() -> Result<(), CremlynError> {
        let script = r#"
            IFS= read -r request || exit 1
            case "$request" in *'"method":"initialize"'*) ;; *) exit 2;; esac
            printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{},"resources":{}}}}'
            IFS= read -r request || exit 3
            case "$request" in *'"method":"notifications/initialized"'*) ;; *) exit 4;; esac
            IFS= read -r request || exit 5
            case "$request" in *'"method":"tools/list"'*) ;; *) exit 6;; esac
            printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/message"}' '{"jsonrpc":"2.0","id":"probe","method":"ping"}'
            IFS= read -r request || exit 7
            case "$request" in *'"id":"probe"'*'"result":{}'*) ;; *) exit 8;; esac
            printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"lookup","inputSchema":{"type":"object"}}],"nextCursor":"more"}}'
            IFS= read -r request || exit 9
            case "$request" in *'"method":"tools/call"'*'"name":"lookup"'*) ;; *) exit 10;; esac
            printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"Bearer fixture-secret"}]}}'
            IFS= read -r request || exit 11
            case "$request" in *'"method":"resources/read"'*'"uri":"fixture:available"'*) ;; *) exit 12;; esac
            printf '%s\n' '{"jsonrpc":"2.0","id":4,"result":{"contents":[{"uri":"fixture:available","text":"resource text"}]}}'
        "#;
        let cancelled = || false;
        let mut client = stdio_fixture(script, 1024, &cancelled)?;
        let (tools, cursor) = client.list_tools(Some("first"), |server, action, params| {
            assert_eq!(server, "catalog");
            assert_eq!(action, McpAction::DiscoverTools);
            assert_eq!(*params, json!({"cursor":"first"}));
            Ok(())
        })?;
        assert_eq!(tools[0].namespaced_name, "mcp__catalog__lookup");
        assert_eq!(cursor.as_deref(), Some("more"));
        assert!(
            client
                .call_tool("unlisted", &json!({}), |_, _, _| panic!(
                    "invalid tool reached gate"
                ))
                .is_err()
        );
        let params = json!({"query":"test"});
        assert!(
            client
                .call_tool("lookup", &params, |_, _, _| Err(invalid(
                    "denied by fixture"
                )))
                .is_err()
        );
        let text = client.call_tool("lookup", &params, |_, action, approved| {
            assert_eq!(action, McpAction::CallTool("lookup"));
            assert_eq!(approved["arguments"], params);
            Ok(())
        })?;
        assert_eq!(text, "Bearer [REDACTED_TOKEN]");
        assert_eq!(
            client.read_resource("fixture:available", |_, action, params| {
                assert_eq!(action, McpAction::ReadResource("fixture:available"));
                assert_eq!(params["uri"], "fixture:available");
                Ok(())
            })?,
            "resource text"
        );
        Ok(())
    }

    #[test]
    fn stdio_correlates_responses_and_bounds_all_bytes() -> Result<(), CremlynError> {
        let cancelled = || false;
        let scripts = [
            (
                r#"IFS= read -r request
                printf '%s\n' '{"jsonrpc":"2.0","id":99,"result":{}}'"#,
                "JSON-RPC response",
            ),
            (
                r#"IFS= read -r request
                printf '%0128d' 0
                exec /usr/bin/sleep 60"#,
                "configured limit",
            ),
        ];
        for (script, message) in scripts {
            let result = stdio_fixture(script, 64, &cancelled);
            let Err(error) = result else {
                panic!("invalid response accepted")
            };
            assert!(error.to_string().contains(message));
        }
        Ok(())
    }

    #[test]
    fn stdio_cancellation_closes_the_session_and_reaps_the_child() -> Result<(), CremlynError> {
        let script = r#"
            IFS= read -r request
            printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}}}}'
            IFS= read -r request
            IFS= read -r request
            exec /usr/bin/sleep 60
        "#;
        let poll_count = Cell::new(0);
        let check_cancelled = Cell::new(false);
        let cancelled = || {
            if !check_cancelled.get() {
                return false;
            }
            poll_count.set(poll_count.get() + 1);
            poll_count.get() > 2
        };
        let mut client = stdio_fixture(script, 1024, &cancelled)?;
        let child = client
            .transport
            .child
            .as_ref()
            .ok_or_else(|| invalid("fixture child missing"))?;
        let pid = rustix::process::Pid::from_child(child);
        check_cancelled.set(true);
        assert!(client.list_tools(None, |_, _, _| Ok(())).is_err());
        assert!(client.transport.child.is_none());
        assert_eq!(
            rustix::process::test_kill_process(pid),
            Err(rustix::io::Errno::SRCH)
        );
        Ok(())
    }

    fn server(url: &str) -> McpServerConfig {
        McpServerConfig {
            name: "catalog".into(),
            enabled: true,
            transport: McpTransport::Https { url: url.into() },
            timeout_seconds: 10,
            max_output_bytes: 1024,
            policy: McpServerPolicy {
                tools: vec!["lookup".into()],
                resources: vec![],
            },
        }
    }

    #[test]
    fn requires_secure_transport_and_explicit_server_and_workspace_policy() {
        let mut server = server("https://example.com/mcp");
        assert!(server.validate().is_ok());
        assert!(validate_servers(&[server.clone(), server.clone()]).is_err());
        assert!(
            server
                .authorize(McpAction::CallTool("lookup"), |name, _| {
                    assert_eq!(name, "catalog");
                    Err(invalid("workspace policy denied"))
                })
                .is_err()
        );
        assert!(
            server
                .authorize(McpAction::CallTool("undeclared"), |_, _| Ok(()))
                .is_err()
        );
        assert!(
            server
                .authorize(McpAction::CallTool("lookup"), |_, _| Ok(()))
                .is_ok()
        );
        server.enabled = false;
        assert!(
            server
                .authorize(McpAction::CallTool("lookup"), |_, _| Ok(()))
                .is_err()
        );
        server.transport = McpTransport::Https {
            url: "https://secret@example.com/mcp".into(),
        };
        assert!(server.validate().is_err());
    }

    #[test]
    fn connection_checks_workspace_gate_before_opening_https() {
        let mut gated = false;
        let result = McpHttpsClient::connect(
            server("https://example.com/mcp"),
            None,
            |name, action, parameters| {
                gated = true;
                assert_eq!(name, "catalog");
                assert_eq!(action, McpAction::Connect);
                assert_eq!(parameters["protocolVersion"], MCP_PROTOCOL_VERSION);
                Err(invalid("fixture denied"))
            },
        );
        assert!(gated);
        assert!(result.is_err());
    }

    #[test]
    fn parses_direct_sse_and_requires_correlated_rpc_results() -> Result<(), CremlynError> {
        let stream = concat!(
            ": keepalive\r\n\r\n",
            "id: start\ndata:\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":5,\n",
            "data: \"result\":{\"tools\":[]}}\n\n",
        );
        let result = rpc_stream_result(stream.as_bytes(), 5)?;
        assert_eq!(result, json!({"tools":[]}));
        assert!(rpc_stream_result(stream.as_bytes(), 6).is_err());
        assert!(rpc_stream_result(b"data: {\"jsonrpc\":\"2.0\",\"id\":5}".as_slice(), 5).is_err());
        assert!(rpc_result(json!({"jsonrpc":"2.0","id":5,"error":{},"result":{}}), 5).is_err());
        Ok(())
    }

    #[test]
    fn discovers_namespaces_and_ignores_claimed_permissions() -> Result<(), CremlynError> {
        let server = server("https://example.com/mcp");
        let tool = r#"{"name":"unlisted","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}"#;
        let page = format!(r#"{{"tools":[{tool}],"nextCursor":"cursor"}}"#);
        let (tools, cursor) = server.parse_tools(page.as_bytes())?;
        assert_eq!(tools[0].namespaced_name, "mcp__catalog__unlisted");
        assert_eq!(cursor.as_deref(), Some("cursor"));
        assert!(
            server
                .authorize(McpAction::CallTool("unlisted"), |_, _| Ok(()))
                .is_err()
        );
        let duplicate = format!(r#"{{"tools":[{tool},{tool}]}}"#);
        assert!(server.parse_tools(duplicate.as_bytes()).is_err());
        assert!(server.parse_tools(br#"{"tools":"oops"}"#).is_err());
        Ok(())
    }
}
