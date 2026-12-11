use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::fs::OFlags;
use serde_json::{Value, json};

use super::lsp::{CodeIntelligence, CodeQuery, Position};
use super::patch::{PatchChange, PatchJournal, PatchPreview, preview_patch};
use super::policy::{
    ApprovedAction, Decision, ToolAction, WorkspaceAccess, WorkspacePolicy, denied, evaluate_action,
};
use super::sandbox::WorkspaceSandbox;
use super::workspace::{GitReview, ReviewTarget, read_text};
use super::{ParsedFunctionCall, truncate_inline};
use crate::error::CremlynError;

pub(super) enum PreparedAction {
    Shell(ToolAction),
    Patch(Box<PatchPreview>),
    Mcp(Box<super::runtime_extensions::McpInvocation>),
}

pub(super) fn workspace_tools(declarations: &Value, write: bool, extensions: bool) -> Value {
    let mut tools: Vec<_> = declarations
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            matches!(
                item["name"].as_str(),
                Some("list_directory" | "read_file" | "search_files")
            )
        })
        .cloned()
        .collect();
    tools.push(json!({"type":"function","name":"git_review","description":"Read a local Git diff. Supply target working, commit, or base and a revision for commit/base.",
        "parameters":{"type":"object","properties":{"target":{"type":"string"},"revision":{"type":"string"}},"required":["target"]}}));
    tools.push(json!({"type":"function","name":"code_query","description":"Read language-server definitions, references, symbols or diagnostics in an authorized workspace file. Positions are zero based.",
        "parameters":{"type":"object","properties":{"path":{"type":"string"},"query":{"type":"string"},"line":{"type":"integer"},"character":{"type":"integer"}},"required":["path","query"]}}));
    if extensions {
        tools.push(json!({
            "type":"function", "name":"delegate",
            "description":"Assign one to three independent read-only repository questions to Explorer or Reviewer subagents. One batch per turn.",
            "parameters":{"type":"object","properties":{"tasks":{"type":"array","items":{
                "type":"object","properties":{"role":{"type":"string","enum":["explorer","reviewer"]},"question":{"type":"string"}},
                "required":["role","question"]
            }}},"required":["tasks"]}
        }));
        tools.push(json!({"type":"function","name":"mcp_tools","description":"List tools from a configured workspace MCP server. Supply its configured name.",
        "parameters":{"type":"object","properties":{"server":{"type":"string"}},"required":["server"]}}));
        tools.push(json!({"type":"function","name":"mcp_resource","description":"Read an explicitly allowed resource on a named workspace MCP server.",
        "parameters":{"type":"object","properties":{"server":{"type":"string"},"uri":{"type":"string"}},"required":["server","uri"]}}));
    }
    if write {
        if extensions {
            tools.push(json!({"type":"function","name":"mcp_call","description":"Request approval to call a named tool on an enabled workspace MCP server.",
            "parameters":{"type":"object","properties":{"server":{"type":"string"},"tool":{"type":"string"},"arguments":{"type":"object"}},"required":["server","tool","arguments"]}}));
        }
        tools.extend(
            declarations
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| item["name"] == "run_command")
                .cloned(),
        );
        tools.push(json!({"type":"function","name":"apply_patch","description":"Stage scoped file edits for explicit approval. Each change gives a path and proposed text or null to delete.",
            "parameters":{"type":"object","properties":{"changes":{"type":"array","items":{"type":"object","properties":{"path":{"type":"string"},"content":{"type":["string","null"]}},"required":["path","content"]}}},"required":["changes"]}}));
    }
    Value::Array(tools)
}

pub(super) fn prepare(
    policy: &WorkspacePolicy,
    name: &str,
    args: &Value,
) -> Result<(PreparedAction, String, String), CremlynError> {
    match name {
        "run_command" => {
            let command = required(args, "command")?;
            // A preview with hidden arguments cannot serve as approval for a shell invocation.
            if super::redact_secrets(command).text != command {
                return Err(denied());
            }
            let cwd = args["cwd"]
                .as_str()
                .filter(|cwd| !cwd.is_empty())
                .map(Path::new)
                .unwrap_or(policy.root());
            let action = ToolAction::shell(policy, cwd, command)?;
            if evaluate_action(policy, &action) != Decision::Ask {
                return Err(denied());
            }
            WorkspaceSandbox::discover()?;
            let (cwd, _) = action.shell_arguments().ok_or_else(denied)?;
            let preview = format!(
                "Directory: {}\n{command}",
                cwd.strip_prefix(policy.root()).unwrap_or(cwd).display()
            );
            Ok((
                PreparedAction::Shell(action),
                String::from("Run isolated workspace command"),
                preview,
            ))
        }
        "mcp_call" => {
            let action = super::runtime_extensions::prepare_mcp_call(policy, args)?;
            let preview = action.preview();
            Ok((
                PreparedAction::Mcp(Box::new(action)),
                String::from("Call configured MCP tool"),
                preview,
            ))
        }
        "write_file" | "apply_patch" => {
            let changes = if name == "write_file" {
                vec![PatchChange {
                    path: PathBuf::from(required(args, "path")?),
                    content: Some(required(args, "content")?.to_owned()),
                }]
            } else {
                args["changes"]
                    .as_array()
                    .ok_or_else(denied)?
                    .iter()
                    .map(|change| {
                        let path = PathBuf::from(required(change, "path")?);
                        let content = match change.get("content") {
                            Some(Value::Null) => None,
                            Some(Value::String(value)) => Some(value.to_owned()),
                            _ => return Err(denied()),
                        };
                        Ok(PatchChange { path, content })
                    })
                    .collect::<Result<Vec<_>, CremlynError>>()?
            };
            let preview = preview_patch(policy, changes)?;
            let diff = preview.diff().to_owned();
            Ok((
                PreparedAction::Patch(Box::new(preview)),
                String::from("Apply workspace patch"),
                diff,
            ))
        }
        _ => Err(denied()),
    }
}

pub(super) fn apply(
    policy: &WorkspacePolicy,
    prepared: PreparedAction,
    cancelled: impl Fn() -> bool,
) -> Result<(String, String), CremlynError> {
    if cancelled() {
        return Err(denied());
    }
    match prepared {
        PreparedAction::Shell(action) => {
            let approval = ApprovedAction::approve(policy, &action)?;
            policy.record_decision(&action, Decision::Allow)?;
            let result = WorkspaceSandbox::discover()?.run_shell(
                policy,
                &action,
                approval,
                Duration::from_secs(90),
                cancelled,
            )?;
            let summary = format!("Exit {}", result.status.code().unwrap_or(-1));
            let output = format!("{summary}\n{}\n{}", result.stdout, result.stderr);
            Ok((summary, truncate_inline(&output, 16_000)))
        }
        PreparedAction::Patch(preview) => apply_patch(policy, *preview),
        PreparedAction::Mcp(action) => action
            .run(policy, &cancelled)
            .map(|result| (String::from("MCP tool completed"), result)),
    }
}

pub fn apply_patch(
    policy: &WorkspacePolicy,
    preview: PatchPreview,
) -> Result<(String, String), CremlynError> {
    let approval = ApprovedAction::approve(policy, preview.action())?;
    policy.record_decision(preview.action(), Decision::Allow)?;
    let journal = PatchJournal::open_default(policy)?;
    let id = preview.id().to_owned();
    journal.apply_approved_patch(policy, preview, approval)?;
    Ok((
        String::from("Workspace patch applied"),
        format!("Checkpoint {id}"),
    ))
}

pub(super) fn read(
    policy: &WorkspacePolicy,
    call: &ParsedFunctionCall,
) -> Result<(String, String), CremlynError> {
    let args = &call.arguments;
    match call.name.as_str() {
        "read_file" => {
            let path = Path::new(required(args, "path")?);
            let text = read_text(policy.open(path, OFlags::RDONLY)?, 2 * 1024 * 1024)?;
            let start = args["start_line"].as_u64().unwrap_or(1).saturating_sub(1) as usize;
            let end = args["end_line"]
                .as_u64()
                .map(|n| n as usize)
                .unwrap_or(start.saturating_add(200));
            let body = text
                .lines()
                .enumerate()
                .skip(start)
                .take(end.saturating_sub(start).min(249))
                .map(|(index, line)| format!("{}: {line}", index + 1))
                .collect::<Vec<_>>()
                .join("\n");
            let mut result = truncate_inline(&body, 10_000);
            let scoped =
                super::workspace::WorkspaceContext::load(policy.root(), Some(path), policy)?;
            if scoped
                .instructions
                .iter()
                .any(|guidance| guidance.path.parent() != Some(policy.root()))
            {
                result.push_str("\n\nApplicable project guidance:\n");
                result.push_str(&truncate_inline(&scoped.advisory_prompt(), 8_000));
            }
            Ok((String::from("Read workspace file"), result))
        }
        "list_directory" => {
            let path = policy.resolve(Path::new(required(args, "path")?), WorkspaceAccess::Read)?;
            let directory = policy.open(&path, OFlags::RDONLY | OFlags::DIRECTORY)?;
            let mut entries =
                std::fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))?
                    .filter_map(Result::ok)
                    .filter(|entry| {
                        policy
                            .resolve(&path.join(entry.file_name()), WorkspaceAccess::Read)
                            .is_ok()
                    })
                    .take(120)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect::<Vec<_>>();
            entries.sort();
            Ok((
                String::from("Listed workspace directory"),
                entries.join("\n"),
            ))
        }
        "search_files" => {
            let root = policy.resolve(Path::new(required(args, "path")?), WorkspaceAccess::Read)?;
            let substring = required(args, "pattern")?.to_ascii_lowercase();
            let mut pending = vec![(root, 0)];
            let mut found = Vec::new();
            let mut checked = 0;
            while let Some((dir, depth)) = pending.pop() {
                let Ok(dir) = policy.resolve(&dir, WorkspaceAccess::Read) else {
                    continue;
                };
                let Ok(directory) = policy.open(&dir, OFlags::RDONLY | OFlags::DIRECTORY) else {
                    continue;
                };
                let Ok(entries) =
                    std::fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))
                else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = dir.join(entry.file_name());
                    checked += 1;
                    if checked > 25_000 || found.len() >= 40 {
                        break;
                    }
                    if let Ok(kind) = entry.file_type() {
                        if kind.is_dir() && depth < 8 {
                            if !matches!(
                                entry.file_name().to_str(),
                                Some("node_modules" | "target" | "vendor")
                            ) {
                                pending.push((path.clone(), depth + 1));
                            }
                        } else if kind.is_file()
                            && let Ok(file) = policy.open(&path, OFlags::RDONLY)
                            && let Ok(text) = read_text(file, 512 * 1024)
                        {
                            for (index, line) in text
                                .lines()
                                .enumerate()
                                .filter(|(_, line)| line.to_ascii_lowercase().contains(&substring))
                            {
                                found.push(format!(
                                    "{}:{}: {}",
                                    path.strip_prefix(policy.root()).unwrap_or(&path).display(),
                                    index + 1,
                                    truncate_inline(line, 180)
                                ));
                                if found.len() >= 40 {
                                    break;
                                }
                            }
                        }
                    }
                }
                if checked > 25_000 || found.len() >= 40 {
                    break;
                }
            }
            Ok((format!("{} matches", found.len()), found.join("\n")))
        }
        "git_review" => {
            let target = match required(args, "target")? {
                "working" => ReviewTarget::WorkingTree,
                "commit" => ReviewTarget::Commit(required(args, "revision")?.to_owned()),
                "base" => ReviewTarget::BaseBranch(required(args, "revision")?.to_owned()),
                _ => return Err(denied()),
            };
            let review = GitReview::load(policy, target)?;
            Ok((
                format!("Reviewed {} file paths", review.paths.len()),
                review.diff,
            ))
        }
        "code_query" => {
            let path = Path::new(required(args, "path")?);
            let executable = std::env::var_os("CREMLYN_AI_LANGUAGE_SERVER")
                .map(PathBuf::from).ok_or_else(|| CremlynError::Ai(String::from("configure CREMLYN_AI_LANGUAGE_SERVER with an absolute path, or use text search")))?;
            let position = Position {
                line: args["line"]
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(0),
                character: args["character"]
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(0),
            };
            let query = match required(args, "query")? {
                "definition" => CodeQuery::Definitions(position),
                "references" => CodeQuery::References(position),
                "symbols" => CodeQuery::DocumentSymbols,
                "diagnostics" => CodeQuery::Diagnostics,
                _ => return Err(denied()),
            };
            let result =
                CodeIntelligence::new(executable, Vec::new()).query(policy, path, query)?;
            Ok((
                String::from("Queried code intelligence"),
                result.to_string(),
            ))
        }
        _ => Err(denied()),
    }
}

fn required<'a>(value: &'a Value, field: &str) -> Result<&'a str, CremlynError> {
    value[field].as_str().ok_or_else(denied)
}
