use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use cremlyn_core::ai::{
    AgentMode, apply_approved_workspace_patch, attachment_capabilities,
    attachments::{
        AttachmentPolicy, MAX_ATTACHMENT_BYTES, THUMBNAIL_HEIGHT, THUMBNAIL_WIDTH,
        attachment_thumbnail, prepare_attachment, prepare_clipboard_image,
    },
    patch::{PatchJournal, PatchPreview},
    policy::{WorkspaceMode, WorkspacePolicy},
    workspace::{GitReview, ReviewTarget, WorkspaceContext},
};
use cremlyn_core::{HistoryStore, PendingToolApproval, redact_secrets};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use super::chat::{ChatEntry, ChatRole};
use super::{App, Overlay, RightTab};

pub(super) fn open_project(app: &mut App, folder: PathBuf) {
    if app.chat_thinking {
        app.set_toast("Stop the current reply before changing projects", true);
        return;
    }
    let policy = match WorkspacePolicy::load(&folder, WorkspaceMode::Plan) {
        Ok(policy) => policy,
        Err(error) => {
            app.set_toast(error.to_string(), true);
            return;
        }
    };
    if app.chat_workspace.as_deref() != Some(policy.root()) {
        app.reset_provider_conversation();
        app.chat_workspace = Some(policy.root().to_owned());
        app.chat_active_path = None;
        app.chat_attachments.clear();
    }
    app.chat_mode = AgentMode::Plan;
    app.switch_right_tab(RightTab::AiChat, None);
    app.set_toast(format!("AI workspace: {}", policy.root().display()), false);
}

fn info(app: &mut App, message: impl Into<String>) {
    app.chat_messages.push(ChatEntry {
        role: ChatRole::System,
        text: message.into(),
    });
    app.chat_scroll_from_bottom = 0;
}

fn policy(app: &App, mode: WorkspaceMode) -> Result<WorkspacePolicy, String> {
    let path = app
        .chat_workspace
        .as_deref()
        .ok_or("Open a project for AI with [A] from the Projects tab")?;
    WorkspacePolicy::load(path, mode).map_err(|err| err.to_string())
}

fn approve_undo(app: &mut App, preview: PatchPreview) {
    app.chat_permission_scroll = 0;
    app.overlay = Overlay::ApproveTool(PendingToolApproval {
        call_id: String::from("local-undo"),
        tool_name: String::from("undo_patch"),
        action_title: String::from("Undo last AI edit"),
        impact_preview: preview.diff().to_owned(),
        model: String::new(),
        interaction_id: String::new(),
        arguments: serde_json::Value::Null,
        tools_so_far: Vec::new(),
        redactions_applied: 0,
        continuation_messages: None,
    });
    app.chat_undo = Some(preview);
}

pub(super) fn resolve_undo(app: &mut App, approved: bool) {
    let Some(preview) = app.chat_undo.take() else {
        return;
    };
    if approved {
        match policy(app, WorkspaceMode::Build).and_then(|policy| {
            apply_approved_workspace_patch(&policy, preview).map_err(|err| err.to_string())
        }) {
            Ok((summary, details)) => info(app, format!("{summary} · {details}")),
            Err(err) => app.set_toast(err, true),
        }
    }
}

fn attachment_list(app: &App) -> String {
    let items = app.chat_attachments.items();
    if items.is_empty() {
        return String::from("No attachments. Use /attach <path> or /attach-clipboard.");
    }
    let provider = app
        .custom_chat_provider
        .as_ref()
        .map_or(app.chat_model.as_str(), |profile| profile.name.as_str());
    let mut lines = vec![format!(
        "Attachments for {provider} (send a prompt to submit)"
    )];
    for (index, attachment) in items.iter().enumerate() {
        let image = attachment
            .image_dimensions()
            .map_or(String::new(), |(w, h)| format!(" · {w}×{h}"));
        lines.push(format!(
            "{}. {} · {} bytes{image}",
            index + 1,
            attachment.name(),
            attachment.payload_size()
        ));
    }
    lines.push(String::from(
        "Use /detach <number> to remove an attachment.",
    ));
    lines.join("\n")
}

fn review_target(args: &str) -> Result<ReviewTarget, String> {
    if args.is_empty() || args == "working" {
        return Ok(ReviewTarget::WorkingTree);
    }
    if let Some(revision) = args.strip_prefix("commit ").filter(|r| !r.is_empty()) {
        return Ok(ReviewTarget::Commit(revision.to_owned()));
    }
    if let Some(revision) = args.strip_prefix("base ").filter(|r| !r.is_empty()) {
        return Ok(ReviewTarget::BaseBranch(revision.to_owned()));
    }
    Err(String::from(
        "Use /review [working | commit <ref> | base <ref>]",
    ))
}

pub(super) fn draw_attachment_preview(
    frame: &mut Frame<'_>,
    area: Rect,
    name: &str,
    pixels: &[[u8; 3]],
) {
    let popup = super::centered_fixed_rect(58, 16, area);
    frame.render_widget(Clear, popup);
    let block = super::card_block(Line::raw(format!(
        " Image preview · {} ",
        super::truncate(name, 35)
    )))
    .title_bottom(Line::raw(" [Enter] attach · [Esc] discard "));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let pixel_color = |x: usize, y: usize| {
        pixels
            .get(y * THUMBNAIL_WIDTH + x)
            .map_or(Color::Black, |&[r, g, b]| Color::Rgb(r, g, b))
    };
    let mut lines = vec![Line::raw(
        " Review the pixels before sending this attachment.",
    )];
    for pair in 0..THUMBNAIL_HEIGHT / 2 {
        let row = (0..THUMBNAIL_WIDTH)
            .map(|x| {
                Span::styled(
                    "▀",
                    Style::default()
                        .fg(pixel_color(x, pair * 2))
                        .bg(pixel_color(x, pair * 2 + 1)),
                )
            })
            .collect::<Vec<_>>();
        lines.push(Line::from(row).centered());
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

pub(super) fn finish_attachment_preview(app: &mut App, add: bool) {
    app.overlay = Overlay::None;
    let Some(attachment) = app.chat_pending_attachment.take() else {
        return;
    };
    if add {
        match app.chat_attachments.push(attachment) {
            Ok(()) => info(app, attachment_list(app)),
            Err(err) => app.set_toast(err.to_string(), true),
        }
    }
}

pub(super) fn handle_command(app: &mut App, raw: &str, store: Option<&HistoryStore>) -> bool {
    let (command, args) = raw.split_once(' ').unwrap_or((raw, ""));
    let args = args.trim();
    let workspace_command = matches!(
        command,
        "/project" | "/context" | "/review" | "/undo" | "/recover-edit"
    );
    let attachment_command = matches!(
        command,
        "/attach" | "/attach-clipboard" | "/attachments" | "/detach"
    );
    if !workspace_command && !attachment_command {
        return false;
    }
    if app.chat_thinking && command != "/attachments" {
        app.set_toast("Wait for the current reply to finish", true);
        return true;
    }
    let result = (|| -> Result<(), String> {
        match command {
            "/project" => {
                if args.is_empty() {
                    let name = app.chat_workspace.as_deref().map_or(
                        String::from("No AI project selected. Open one with [A] in Projects."),
                        |path| path.display().to_string(),
                    );
                    info(app, name);
                } else {
                    let path = cremlyn_core::expand_tilde(args);
                    if !path.is_dir() {
                        return Err(String::from("Enter an existing project directory"));
                    }
                    open_project(app, path);
                }
            }
            "/context" => {
                let policy = policy(app, WorkspaceMode::Plan)?;
                let path = (!args.is_empty()).then(|| Path::new(args));
                let context = WorkspaceContext::load(policy.root(), path, &policy)
                    .map_err(|err| err.to_string())?;
                if let Some(path) = path {
                    app.chat_active_path = Some(
                        policy
                            .resolve(path, cremlyn_core::ai::policy::WorkspaceAccess::Read)
                            .map_err(|err| err.to_string())?,
                    );
                } else {
                    app.chat_active_path = None;
                }
                let mut lines = vec![format!("Workspace {}", context.root.display())];
                if let Some(branch) = context.branch {
                    lines.push(format!("Branch {branch}"));
                }
                for item in context.instructions {
                    lines.push(format!("Guidance {}", item.path.display()));
                }
                info(app, lines.join("\n"));
            }
            "/review" => {
                let policy = policy(app, WorkspaceMode::Review)?;
                let target = review_target(args)?;
                let review = GitReview::load(&policy, target).map_err(|err| err.to_string())?;
                if review.diff.trim().is_empty() {
                    info(app, "No tracked changes in that review target.");
                } else {
                    app.begin_chat_turn(
                        format!("Review this local diff. Return prioritized findings with exact file and line evidence.\n\n{}", redact_secrets(&review.diff).text),
                        AgentMode::Review, store,
                    );
                }
            }
            "/undo" => {
                let policy = policy(app, WorkspaceMode::Build)?;
                let journal = PatchJournal::open_default(&policy).map_err(|err| err.to_string())?;
                let preview = journal.undo_last(&policy).map_err(|err| err.to_string())?;
                approve_undo(app, preview);
            }
            "/recover-edit" if args == "confirm" => {
                let policy = policy(app, WorkspaceMode::Build)?;
                let journal = PatchJournal::open_default(&policy).map_err(|err| err.to_string())?;
                let recovered = journal
                    .recover_pending(&policy)
                    .map_err(|err| err.to_string())?;
                info(
                    app,
                    if recovered {
                        "Interrupted AI edit rolled back."
                    } else {
                        "No interrupted AI edit."
                    },
                );
            }
            "/recover-edit" => info(
                app,
                "Use /recover-edit confirm to roll back an interrupted AI edit if its affected files still match.",
            ),
            "/attachments" => info(app, attachment_list(app)),
            "/attach" | "/attach-clipboard" => {
                let capabilities = attachment_capabilities(&app.chat_provider_selection());
                let attachment = if command == "/attach-clipboard" {
                    let bytes = clipboard_image()?;
                    prepare_clipboard_image(&bytes, capabilities)
                } else {
                    if args.is_empty() {
                        return Err(String::from("Use /attach <path>"));
                    }
                    let restrictions = if let Some(workspace) = &app.chat_workspace {
                        let policy = policy(app, WorkspaceMode::Plan)?;
                        policy
                            .resolve(
                                &cremlyn_core::expand_tilde(args),
                                cremlyn_core::ai::policy::WorkspaceAccess::Read,
                            )
                            .map_err(|err| err.to_string())?;
                        AttachmentPolicy::restricted_to(std::slice::from_ref(workspace))
                            .map_err(|err| err.to_string())?
                    } else {
                        AttachmentPolicy::default()
                    };
                    let path = cremlyn_core::expand_tilde(args);
                    let path = if path.is_relative() {
                        app.chat_workspace
                            .as_ref()
                            .map_or_else(|| path.clone(), |root| root.join(&path))
                    } else {
                        path
                    };
                    prepare_attachment(&path, &restrictions, capabilities)
                }
                .map_err(|err| err.to_string())?;
                if attachment.image_dimensions().is_some() {
                    let thumbnail =
                        attachment_thumbnail(&attachment).map_err(|err| err.to_string())?;
                    app.overlay = Overlay::ChatAttachment {
                        name: attachment.name().to_owned(),
                        thumbnail,
                    };
                    app.chat_pending_attachment = Some(attachment);
                } else {
                    app.chat_attachments
                        .push(attachment)
                        .map_err(|err| err.to_string())?;
                    info(app, attachment_list(app));
                }
            }
            "/detach" => {
                let index = args
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .ok_or("Use /detach <number>")?;
                if app.chat_attachments.remove(index).is_none() {
                    return Err(String::from("Attachment number does not exist"));
                }
                info(app, attachment_list(app));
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

fn clipboard_image() -> Result<Vec<u8>, String> {
    let (program, args): (&str, &[&str]) = if Path::new("/usr/bin/wl-paste").is_file() {
        (
            "/usr/bin/wl-paste",
            &["--no-newline", "--type", "image/png"],
        )
    } else if Path::new("/usr/bin/xclip").is_file() {
        (
            "/usr/bin/xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        )
    } else {
        return Err(String::from(
            "Image clipboard needs wl-paste or xclip. Use /attach with a screenshot file.",
        ));
    };
    let mut child = Command::new("/usr/bin/timeout")
        .args(["-k", "1", "2", program])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    let result = child
        .stdout
        .take()
        .ok_or("Clipboard output unavailable")
        .and_then(|output| {
            output
                .take(MAX_ATTACHMENT_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| "Cannot read clipboard")
        });
    if bytes.len() > MAX_ATTACHMENT_BYTES || result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    result?;
    if !status.success() || bytes.is_empty() || bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err(String::from(
            "Unable to read a supported image from the clipboard",
        ));
    }
    Ok(bytes)
}
