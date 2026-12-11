use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

use rustix::{fs::OFlags, process::geteuid};
use serde::Deserialize;
use serde_json::{Value, json};

use super::extensions::{HookConfig, HookEvent, SkillSpec};
use super::mcp::{McpAction, McpHttpsClient, McpServerConfig, McpTransport, validate_servers};
use super::policy::{Decision, ToolAction, WorkspacePolicy, denied, evaluate_action};
use super::sandbox::WorkspaceSandbox;
use super::{default_config_cremlyn_dir, redact_secrets};
use crate::error::CremlynError;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct UserExtensions {
    mcp: Vec<ConfiguredServer>,
    hooks: Vec<ConfiguredHook>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredServer {
    workspace: PathBuf,
    server: McpServerConfig,
    token_env: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredHook {
    workspace: PathBuf,
    hook: HookConfig,
}

fn load() -> Result<UserExtensions, CremlynError> {
    let path = default_config_cremlyn_dir().join("ai-extensions.json");
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(UserExtensions::default()),
        Err(err) => return Err(err.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
        || metadata.len() > 256 * 1024
    {
        return Err(CremlynError::Ai(String::from(
            "AI extensions require a user-owned private configuration file",
        )));
    }
    let config: UserExtensions = serde_json::from_reader(file.take(256 * 1024 + 1))
        .map_err(|_| CremlynError::Ai(String::from("invalid AI extensions configuration")))?;
    if config.mcp.len() > 24 || config.hooks.len() > 32 {
        return Err(CremlynError::Ai(String::from(
            "AI extensions configuration exceeds the entry limit",
        )));
    }
    for entry in &config.mcp {
        if !entry.workspace.is_absolute()
            || entry.token_env.as_ref().is_some_and(|name| {
                name.is_empty()
                    || name.len() > 80
                    || !name
                        .bytes()
                        .all(|b| b == b'_' || b.is_ascii_uppercase() || b.is_ascii_digit())
            })
        {
            return Err(denied());
        }
    }
    for entry in &config.hooks {
        if !entry.workspace.is_absolute() {
            return Err(denied());
        }
        entry.hook.validate()?;
    }
    Ok(config)
}

pub fn list_mcp_servers(policy: &WorkspacePolicy) -> Result<Vec<String>, CremlynError> {
    let found = load()?
        .mcp
        .into_iter()
        .filter(|entry| entry.workspace == policy.root() && entry.server.enabled)
        .map(|entry| entry.server)
        .collect::<Vec<_>>();
    validate_servers(&found)?;
    Ok(found.into_iter().map(|server| server.name).collect())
}

pub fn list_skills(
    policy: Option<&WorkspacePolicy>,
) -> Result<Vec<(String, String)>, CremlynError> {
    let mut skills = std::collections::BTreeMap::new();
    let user = default_config_cremlyn_dir().join("skills");
    let workspace = policy.map(|policy| policy.root().join(".cremlyn-skills"));
    for directory in std::iter::once(user).chain(workspace) {
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries.take(128).flatten() {
            let file = entry.path();
            if file.extension().and_then(|ext| ext.to_str()) == Some("md")
                && let Some(name) = file.file_stem().and_then(|name| name.to_str())
                && let Ok(skill) = load_skill(policy, name)
            {
                skills.insert(skill.name().to_owned(), skill.description().to_owned());
            }
        }
    }
    Ok(skills.into_iter().collect())
}

pub fn load_skill(policy: Option<&WorkspacePolicy>, name: &str) -> Result<SkillSpec, CremlynError> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte == b'-' || byte.is_ascii_lowercase() || byte.is_ascii_digit())
    {
        return Err(CremlynError::Ai(String::from(
            "skill names may contain lowercase letters, digits and hyphens",
        )));
    }
    let filename = format!("{name}.md");
    if let Some(policy) = policy {
        let path = policy.root().join(".cremlyn-skills").join(&filename);
        if path.exists() {
            policy.resolve(&path, super::policy::WorkspaceAccess::Read)?;
            return SkillSpec::load_workspace(&path, policy.root());
        }
    }
    SkillSpec::load_user(&default_config_cremlyn_dir().join("skills").join(filename))
}

pub(super) fn run_hooks(
    policy: &WorkspacePolicy,
    event: HookEvent,
    cancelled: impl Fn() -> bool,
) -> Result<Vec<String>, CremlynError> {
    let mut results = Vec::new();
    for entry in load()?
        .hooks
        .into_iter()
        .filter(|entry| entry.workspace == policy.root() && entry.hook.event == event)
    {
        if cancelled() {
            break;
        }
        let timeout = entry.hook.validate()?;
        let output = WorkspaceSandbox::discover()?.run_fixed_program(
            policy,
            &entry.hook.program,
            &entry.hook.args,
            timeout,
            &cancelled,
        )?;
        let name = entry
            .hook
            .program
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let message = redact_secrets(&format!(
            "{name}: exit {}\n{}\n{}",
            output.status.code().unwrap_or(-1),
            output.stdout,
            output.stderr
        ))
        .text;
        if !output.status.success() {
            return Err(CremlynError::Ai(format!(
                "workspace hook failed: {}",
                super::truncate_inline(&message, 1200)
            )));
        }
        results.push(super::truncate_inline(&message, 1200));
    }
    Ok(results)
}

fn server_for(policy: &WorkspacePolicy, name: &str) -> Result<ConfiguredServer, CremlynError> {
    let entries: Vec<_> = load()?
        .mcp
        .into_iter()
        .filter(|entry| entry.workspace == policy.root() && entry.server.enabled)
        .collect();
    validate_servers(
        &entries
            .iter()
            .map(|entry| entry.server.clone())
            .collect::<Vec<_>>(),
    )?;
    entries
        .into_iter()
        .find(|entry| entry.server.name == name)
        .ok_or_else(|| {
            CremlynError::Ai(String::from("MCP server is not enabled for this workspace"))
        })
}

#[derive(Clone)]
pub(super) struct McpInvocation {
    entry: ConfiguredServer,
    tool: String,
    arguments: Value,
}

pub(super) fn prepare_mcp_call(
    policy: &WorkspacePolicy,
    args: &Value,
) -> Result<McpInvocation, CremlynError> {
    let name = args["server"].as_str().ok_or_else(denied)?;
    let tool = args["tool"].as_str().ok_or_else(denied)?;
    let arguments = args["arguments"]
        .as_object()
        .map(|value| Value::Object(value.clone()))
        .ok_or_else(denied)?;
    let raw = arguments.to_string();
    if raw.len() > 64 * 1024 || redact_secrets(&raw).text != raw {
        return Err(CremlynError::Ai(String::from(
            "MCP arguments contain protected data or exceed the approved size",
        )));
    }
    let entry = server_for(policy, name)?;
    entry
        .server
        .authorize(McpAction::CallTool(tool), |_, _| Ok(()))?;
    Ok(McpInvocation {
        entry,
        tool: tool.to_owned(),
        arguments,
    })
}

impl McpInvocation {
    pub(super) fn preview(&self) -> String {
        format!(
            "Server {}\nTool {}\n{}",
            self.entry.server.name,
            self.tool,
            serde_json::to_string_pretty(&self.arguments).unwrap_or_default()
        )
    }

    pub(super) fn run(
        self,
        policy: &WorkspacePolicy,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String, CremlynError> {
        let tool = self.tool;
        operate(
            policy,
            self.entry,
            McpOperation::Call(&tool, &self.arguments),
            cancelled,
        )
    }
}

enum McpOperation<'a> {
    List,
    Resource(&'a str),
    Call(&'a str, &'a Value),
}

pub(super) fn mcp_read(
    policy: &WorkspacePolicy,
    name: &str,
    args: &Value,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, CremlynError> {
    let server = args["server"].as_str().ok_or_else(denied)?;
    let entry = server_for(policy, server)?;
    let operation = if name == "mcp_tools" {
        McpOperation::List
    } else {
        McpOperation::Resource(args["uri"].as_str().ok_or_else(denied)?)
    };
    operate(policy, entry, operation, cancelled)
}

fn operate(
    policy: &WorkspacePolicy,
    entry: ConfiguredServer,
    operation: McpOperation<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, CremlynError> {
    let transport = entry.server.transport.clone();
    let gate = |_: &str, action: McpAction<'_>, _: &Value| {
        if cancelled()
            || (matches!(action, McpAction::CallTool(_))
                && !matches!(&operation, McpOperation::Call(_, _)))
        {
            return Err(denied());
        }
        match &transport {
            McpTransport::Https { url } => {
                let action = ToolAction::network(policy, url.clone());
                if evaluate_action(policy, &action) != Decision::Allow {
                    return Err(denied());
                }
                policy.record_decision(&action, Decision::Allow)
            }
            McpTransport::Stdio { .. } => Ok(()),
        }
    };
    macro_rules! run {
        ($client:expr) => {{
            let mut client = $client?;
            match &operation {
                McpOperation::List => {
                    let (tools, _) = client.list_tools(None, gate)?;
                    Ok(json!(tools.into_iter().map(|tool| json!({
                        "name": tool.tool_name, "description": tool.description, "input_schema": tool.input_schema
                    })).collect::<Vec<_>>()).to_string())
                }
                McpOperation::Resource(uri) => client.read_resource(uri, gate),
                McpOperation::Call(tool, arguments) => client.call_tool(tool, arguments, gate),
            }
        }};
    }
    match &transport {
        McpTransport::Https { .. } => {
            let token = entry
                .token_env
                .as_deref()
                .map(std::env::var)
                .transpose()
                .map_err(|_| {
                    CremlynError::Ai(String::from("MCP authentication variable is missing"))
                })?;
            let result = run!(McpHttpsClient::connect(
                entry.server,
                token.as_deref(),
                gate
            ));
            result.map(
                |result| match token.as_deref().filter(|token| !token.is_empty()) {
                    Some(token) => result.replace(token, "[REDACTED]"),
                    None => result,
                },
            )
        }
        McpTransport::Stdio { .. } => {
            let sandbox = WorkspaceSandbox::discover()?;
            run!(super::mcp::McpStdioClient::connect(
                entry.server,
                &sandbox,
                policy,
                cancelled,
                gate
            ))
        }
    }
}
