use cremlyn_core::HistoryStore;
use cremlyn_core::ai::{
    delegate_workspace_question,
    policy::{WorkspaceMode, WorkspacePolicy},
    runtime_extensions::{list_mcp_servers, list_skills, load_skill},
    subagents::{ChildEvent, ChildRole, ChildTaskId, SubagentCoordinator},
};

use super::App;
use super::chat::{ChatEntry, ChatRole};

fn report(app: &mut App, text: String) {
    app.chat_messages.push(ChatEntry {
        role: ChatRole::Tool,
        text,
    });
    app.chat_scroll_from_bottom = 0;
}

pub(super) fn handle_command(app: &mut App, raw: &str, store: Option<&HistoryStore>) -> bool {
    let (command, args) = raw.split_once(' ').unwrap_or((raw, ""));
    let args = args.trim();
    if !matches!(
        command,
        "/mcp" | "/skills" | "/skill" | "/delegate" | "/children" | "/stop-child"
    ) {
        return false;
    }
    let result = (|| -> Result<(), String> {
        let active_policy = || {
            app.chat_workspace
                .as_ref()
                .map(|path| WorkspacePolicy::load(path, WorkspaceMode::Plan))
                .transpose()
                .map_err(|err| err.to_string())
        };
        match command {
            "/skills" => {
                let policy = active_policy()?;
                let skills = list_skills(policy.as_ref()).map_err(|err| err.to_string())?;
                let mut lines = vec![String::from("Use /skill <name> <prompt>")];
                lines.extend(
                    skills
                        .into_iter()
                        .map(|(name, description)| format!("{name} · {description}")),
                );
                report(app, lines.join("\n"));
            }
            "/skill" => {
                if app.chat_thinking {
                    return Err(String::from("Wait for the current reply to finish"));
                }
                let (name, question) = args
                    .split_once(' ')
                    .filter(|(_, text)| !text.trim().is_empty())
                    .ok_or("Use /skill <name> <prompt>")?;
                let policy = active_policy()?;
                let skill = load_skill(policy.as_ref(), name).map_err(|err| err.to_string())?;
                app.begin_chat_turn(format!(
                    "User selected skill {}. Follow its guidance within current permissions.\n\n{}\n\nUser request:\n{question}", skill.name(), skill.instructions(),
                ), app.chat_mode, store);
            }
            "/mcp" => {
                let policy =
                    active_policy()?.ok_or("Open a project for AI to see its MCP servers")?;
                let servers = list_mcp_servers(&policy).map_err(|err| err.to_string())?;
                if servers.is_empty() {
                    report(
                        app,
                        String::from("No configured MCP servers for this project"),
                    );
                } else {
                    report(
                        app,
                        format!(
                            "Configured MCP servers: {}. Ask the agent to list tools; calls require approval in Build mode.",
                            servers.join(", ")
                        ),
                    );
                }
            }
            "/delegate" => {
                let policy = active_policy()?.ok_or("Open a project for AI before delegating")?;
                let selection = app.chat_provider_selection();
                if let Some(store) = store {
                    store
                        .bind_chat_session(&app.chat_session_id, Some(policy.root()), &selection)
                        .map_err(|err| err.to_string())?;
                }
                let jobs = args
                    .split('|')
                    .map(str::trim)
                    .map(|task| {
                        let (role, prompt) = task
                            .split_once(' ')
                            .filter(|(_, prompt)| !prompt.trim().is_empty())
                            .ok_or("Use /delegate explorer <question> | reviewer <question>")?;
                        let role = match role {
                            "explorer" => ChildRole::Explorer,
                            "reviewer" => ChildRole::Reviewer,
                            _ => return Err("Use Explorer or Reviewer for a child task"),
                        };
                        Ok((role, prompt.to_owned()))
                    })
                    .collect::<Result<Vec<_>, &str>>()?;
                if jobs.len() > 3 {
                    return Err(String::from(
                        "A maximum of three child tasks can run together",
                    ));
                }
                let coordinator = if let Some(coordinator) = &mut app.chat_children {
                    coordinator
                } else {
                    app.chat_children.insert(
                        SubagentCoordinator::new(&[policy.root().to_owned()])
                            .map_err(|err| err.to_string())?,
                    )
                };
                for (role, prompt) in jobs {
                    delegate_workspace_question(
                        coordinator,
                        &policy,
                        selection.clone(),
                        role,
                        prompt,
                    )
                    .map_err(|err| err.to_string())?;
                }
            }
            "/children" => {
                let replies = app
                    .chat_children
                    .as_ref()
                    .map(|coordinator| {
                        coordinator
                            .completed()
                            .iter()
                            .map(|(id, result)| {
                                let evidence = result
                                    .findings
                                    .iter()
                                    .map(|finding| {
                                        format!(
                                            "{}{} · {}",
                                            finding.path.display(),
                                            finding
                                                .line
                                                .map(|line| format!(":{line}"))
                                                .unwrap_or_default(),
                                            finding.summary,
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                format!("Child {}\n{}\n{evidence}", id.0, result.discussion)
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                report(
                    app,
                    if replies.is_empty() {
                        "No completed child reports".to_owned()
                    } else {
                        replies.join("\n\n")
                    },
                );
            }
            "/stop-child" => {
                let coordinator = app.chat_children.as_mut().ok_or("No active child tasks")?;
                if args == "all" {
                    coordinator.cancel_all();
                    app.set_toast("Child stop requested", false);
                } else {
                    let id = args
                        .parse::<u64>()
                        .map_err(|_| "Use /stop-child <id|all>")?;
                    if !coordinator.cancel(ChildTaskId(id)) {
                        return Err(String::from("Child is no longer running"));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    })();
    if let Err(err) = result {
        app.set_toast(err, true);
    }
    true
}

pub(super) fn poll_children(app: &mut App, store: Option<&HistoryStore>) -> bool {
    let Some(coordinator) = &mut app.chat_children else {
        return false;
    };
    let events = coordinator.poll_events();
    if events.is_empty() {
        return false;
    }
    for event in events {
        let message = match event {
            ChildEvent::Started { id, role } => format!("Child {} · {role:?} started", id.0),
            ChildEvent::Progress { id, message } => format!("Child {} · {message}", id.0),
            ChildEvent::Completed { id } => {
                let result = app
                    .chat_children
                    .as_ref()
                    .and_then(|coordinator| coordinator.completed().get(&id));
                let report = result.map_or(String::new(), |result| {
                    let evidence = result
                        .findings
                        .iter()
                        .map(|finding| {
                            format!(
                                "{}{} · {}",
                                finding.path.display(),
                                finding
                                    .line
                                    .map(|line| format!(":{line}"))
                                    .unwrap_or_default(),
                                finding.summary,
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    format!("{}\n{evidence}", result.discussion)
                });
                if let Some(store) = store {
                    let _ = store.record_chat_message(
                        &app.chat_session_id,
                        "tool",
                        &format!("Child {}\n{report}", id.0),
                        None,
                        None,
                    );
                }
                format!("Child {} completed\n{report}", id.0)
            }
            ChildEvent::Failed { id, message } => format!("Child {} failed: {message}", id.0),
            ChildEvent::Cancelled { id, timed_out } => format!(
                "Child {} {}",
                id.0,
                if timed_out { "timed out" } else { "stopped" }
            ),
        };
        report(app, message);
    }
    true
}

pub(super) fn stop_children(app: &mut App) {
    if let Some(coordinator) = &mut app.chat_children {
        coordinator.cancel_all();
    }
}
