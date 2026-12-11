# Cremlyn AI Agent Implementation Plan

> **For agentic workers:** Use the executing-plans skill to implement approved tasks in order. Steps use checkboxes for tracking.

**Goal** Close the 11 gaps identified in the Codex CLI, Claude Code, and OpenCode comparison while preserving Cremlyn’s Linux diagnostics and current chat behavior.

**Architecture** Keep provider transport, conversation state, tool permissions, and execution in `cremlyn-core`. Share a typed turn interface between the Ratatui client and `cremlyn ask`. Deliver each task independently, with provider usability first and advanced tool execution gated on workspace isolation.

**Tech stack** Rust 2024, Ratatui, Crossterm, Clap, Serde, SQLite, and Rustix. Keep ureq for the initial provider setup work. Introduce Reqwest with Rustls and a Tokio worker runtime when implementing cancellable HTTP streams. Evaluate Bubblewrap as the Fedora backend for isolated workspace commands in Task 5.

**Requirements** The Dec 11 comparison identified provider setup, custom-provider tool support, conversation continuity, live turn controls, repository editing and review, project instructions and code intelligence, permissions and sandboxing, MCP and extensions, subagents, attachments, and scriptable sessions. The mapping below covers all 11.

## Global constraints

- Target the Fedora/Linux CLI and TUI. Use the existing XDG paths. Keep checkout code and local credentials separate, and preserve existing profiles, chat history, and telemetry data across upgrades.
- Preserve the existing `cremlyn ask` default workstation diagnosis, `--preview` offline behavior, final `--json` format, built-in credentials, and TUI key bindings where a new mode does not explicitly change them.
- Keep regular chat, workstation diagnostics, and repository work explicit. Sending an ordinary chat message includes its authorized conversation context only. Diagnostics and attachments have visible controls for what is sent.
- Detect and redact secrets before provider requests and persisted agent output. Keep provider keys, database credentials, and environment secrets outside tool reach. The model, a repo instruction, a remote server, and an extension cannot grant permissions.
- Require explicit approval for agent-generated shell commands, writes, or other changes to system or external state. Bind approvals to the exact action and workspace. Apply the project’s read-only and non-root rules to both interactive and headless use.
- Use fake keys, disposable repos, fixture streams, and isolated XDG directories in tests. Run HTTP and sandbox integration tests on a Fedora environment with the necessary capabilities. Keep socket-free tests runnable in the current sandbox.

## Scope and order

| Comparison gap | Task |
| --- | --- |
| Provider setup, endpoint validation, and model selection | 1 |
| Conversation continuity, history forking, and compaction | 2 |
| Tool calling on compatible custom providers | 3 |
| Streaming, cancellation, and steering | 4 |
| Permissions, read-only planning, and sandboxing | 5 |
| Repository instructions and code intelligence | 6 |
| Reviewable patches, Git review, and undo | 7 |
| Screenshot and file attachments | 8 |
| Stdin, JSONL, and CLI session resume | 9 |
| MCP, skills, and hooks | 10 |
| Subagents and parallel work | 11 |

Task 0 closes a credential-access gap before adding more ways to use tools. Tasks 1 and 2 improve everyday chat. Tasks 3 and 4 establish shared turn behavior. Tasks 5 through 7 build the coding workflow. Attachments and CLI automation can proceed after Tasks 4 and 5. Tasks 10 and 11 build on the authorization layer.

## Review focus

- An ambiguous custom endpoint would risk sending credentials to the wrong URL. Task 1 tests full URLs, API base paths, explicit protocol selection, and redirects.
- A resumed session could send prior chat to an unintended provider. Task 2 tests profile deletion, provider switches, and stale interaction IDs.
- A cancellation could arrive during a streamed tool call or after an approval. Task 4 verifies each boundary and active-task ownership.
- An edited file might change between preview and approval. Task 7 checks content identity and crash recovery before enabling patch apply and undo.
- A repository, MCP server, or child agent could ask for broader privileges. Tasks 5, 6, 10, and 11 test that such requests cannot expand the user’s rules.

---

### Task 0 — Isolate credentials from current agent tools

**Files** `crates/cremlyn-core/src/ai.rs`, `crates/cremlyn-core/src/ai/custom.rs`, and new `crates/cremlyn-core/src/ai/protected_paths.rs`.

**Interfaces** Provide `authorize_agent_path(path: &Path, access: FileAccess) -> Result<PathBuf, CremlynError>` for direct reads, searches, and edits. Reuse the XDG config path resolver and the existing redaction pipeline.

- [ ] Test that fake custom-profile keys, built-in key files, database connection profiles containing credentials, remote credentials, and `.env` files cannot be read through direct paths, alternate XDG locations, or symlink aliases. Verify ordinary project files and non-secret settings remain accessible.
- [ ] Make the shared check cover explicit reads, directory search, and write targets. Resolve existing paths before authorization, verify the opened file beneath an authorized root, and validate the parent of newly created files. Include custom keys in redaction before any tool output reaches a provider or transcript.
- [ ] Run `cargo test -p cremlyn-core ai::`. Use fake secrets only. Keep the existing shell approval behavior until the stronger confinement in Task 5.

### Task 1 — Make custom provider setup work from a base URL

**Depends on** Task 0.

**Files** `crates/cremlyn-core/src/ai/custom.rs`, `crates/cremlyn-core/src/ai/custom_tests.rs`, `crates/cremlyn-cli/src/tui/ai_providers.rs`, and `crates/cremlyn-cli/src/tui/tests.rs`.

**Interfaces** Add `ProviderProtocol::{ChatCompletions, Responses}` and a resolver that takes the entered URL and protocol and returns the exact request URL plus an optional model-list URL. Extend the current profile schema with a protocol and explicit endpoint type.

- [ ] Add fixtures for `https://example.com/v1`, a gateway path prefix, a complete `/chat/completions` URL, and a complete `/responses` URL. Assert preserved scheme and host, no repeated suffix, and rejection of conflicting protocol and endpoint pairs. Existing saved full Chat Completions URLs must resolve byte-for-byte as before.
- [ ] Update the editor with **API base URL / Full endpoint**, protocol selection, and a preview of the exact target. Build routes from a parsed URL. Preserve prefixes and never probe a different host, follow a redirect, or carry a saved key to a changed destination without re-entry. In this task, offer Chat Completions in the editor and cover Responses URL resolution in fixtures. Expose Responses as a selectable protocol after Task 3 implements its transport.
- [ ] Add **List models** when a compatible endpoint exposes a model catalog and **Test connection** for an explicitly requested minimal chat probe. Keep manual model entry for gateways without a catalog. Discovery and test run in background workers, show status-specific errors for route, authentication, model, and quota failures when identifiable, and leave saved settings unchanged on failure. Send no telemetry or conversation in a connection test.
- [ ] Test the previous `/v1` failure in a mock fixture, then verify the model picker and connection result at 80×24. Run the focused provider and TUI tests.

### Task 2 — Make conversation state provider-independent

**Depends on** Task 1.

**Files** `crates/cremlyn-core/src/store.rs`, new `crates/cremlyn-core/src/ai/session.rs`, `crates/cremlyn-core/src/ai.rs`, and `crates/cremlyn-cli/src/tui/chat.rs`.

**Interfaces** Introduce `ProviderSelection` for a built-in provider and model or a pinned custom profile. Add `ChatSession` metadata, and store methods `get_chat_session`, `fork_chat_session`, and `record_completed_turn`. Build provider context through `build_conversation_context` so the TUI, adapters, and future CLI use the same history rules.

- [ ] Migrate a copy of the schema-v4 SQLite fixture. Add a versioned session table with workspace, provider identity, model, timestamps, fork parent, and summary metadata. Backfill metadata for existing message-only sessions without guessing unknown providers. Keep the schema-4 sync migration separate so fresh installs and upgrades from v4 both work. Preserve the existing history list and the `legacy` session.
- [ ] Feed earlier turns to built-in OpenAI, DeepSeek, and Anthropic, and replace the custom provider’s fixed 40-message slice with a token-budgeted prompt. Scope Gemini interaction IDs to the originating provider and model. On a stale ID, fall back to rebuilding authorized context from local history.
- [ ] Add conversation forking and compaction. A fork copies the transcript through a selected message and issues a new session ID. It copies no live tool, approval, or remote interaction handles. When nearing the context limit, explicitly show compaction, save a summary of older context, and preserve recent dialogue and the original transcript. If compaction fails, keep the transcript and report the limit.
- [ ] Test that a follow-up to `Remember cobalt` includes the original turn on each transport. Verify the v4 migration, compacted resume, independent fork, provider deletion, and provider/model switch. Require confirmation before reusing earlier dialogue with a different provider or endpoint.

### Task 3 — Give compatible custom providers access to agent tools

**Depends on** Tasks 1 and 2. Uses the existing approval model until Task 5 replaces its enforcement layer.

**Files** `crates/cremlyn-core/src/ai.rs`, `crates/cremlyn-core/src/ai/custom.rs`, new `crates/cremlyn-core/src/ai/responses.rs`, and `crates/cremlyn-cli/src/tui/chat.rs`.

**Interfaces** Introduce a provider-neutral `TurnRequest`, including the provider selection, mode, context, and user input. Return typed `AgentTurn` or pending approval from every adapter. Add `ProviderCapabilities` with request protocol and support flags for tools, streaming, and image input.

- [ ] Implement Responses API text and function-call parsing and continuations. Adapt the existing OpenAI-compatible Chat Completions loop to the selected custom endpoint and credential. Reuse the existing typed tool catalog and approval path for diagnostics. Bind every continuation to the originating provider and model.
- [ ] Keep **Chat** the default for current custom profiles. Add an explicit switch to **Diagnose** when tools are supported. Preserve each current built-in Chat entry point’s existing diagnostic behavior. A chat-only model remains usable without tool declarations. When a provider rejects tools, show the capability mismatch and offer Chat mode without silently resending a diagnostic request.
- [ ] Verify both protocols using fixtures that return text, a read-only tool call, a pending mutation, and a denial. Assert no synthetic tool can execute, no host diagnostics are sent in Chat mode, and the approval continuation returns to the same provider.

### Task 4 — Stream replies and let the user stop or steer

**Depends on** Tasks 2 and 3.

**Files** New `crates/cremlyn-core/src/ai/turn.rs` and `crates/cremlyn-core/src/ai/stream.rs`, plus the provider adapters, workspace manifests, `crates/cremlyn-cli/src/tui/chat.rs`, and `crates/cremlyn-cli/src/tui/mod.rs`.

**Interfaces** `start_turn(request: TurnRequest) -> Result<TurnHandle, CremlynError>`, where the handle exposes an ordered `AgentEvent` stream, `cancel()`, and approval responses keyed by turn and action IDs. Define `Started`, `TextDelta`, `ToolStarted`, `ToolFinished`, `ApprovalRequired`, `Completed`, `Failed`, and `Cancelled`. Use stable turn IDs across storage and UI.

- [ ] Add provider-specific stream decoders with fixtures for split UTF-8, partial tool arguments, missing final events, and non-streaming replies. Add redaction at the stream boundary, including a credential split across chunks. Text can appear as it arrives, while a tool becomes executable only after a complete, validated tool call.
- [ ] Run cancellable HTTP requests on the AI worker. Dropping a cancelled request must close its stream. Stop accepting new calls on cancellation. For child processes, terminate the process group and reap it; report completed side effects accurately. Preserve partially received text as an interrupted draft and remove any pending approval. Ignore late events after a terminal state.
- [ ] In Chat, show **Esc: Stop** during a running turn and let Enter queue one correction or follow-up for the next safe boundary. Keep the TUI responsive during requests and approvals. Providers that only return complete responses use the same event interface.
- [ ] Verify cancellation before the first byte, between chunks, during approval, and during a controlled fixture child process. Repeat the command test inside the real workspace sandbox in Task 5. Verify cancellation never triggers a write, restart, or automatic retry. Assert queued input is delivered once to the same conversation.

### Task 5 — Add workspace permissions and isolated execution

**Depends on** Tasks 0 and 4. Gates Tasks 7, 9, 10, and 11.

**Files** New `crates/cremlyn-core/src/ai/policy.rs` and `crates/cremlyn-core/src/ai/sandbox.rs`, plus tool dispatch in `ai.rs`, Settings, the approval overlay, and Fedora packaging documentation.

**Interfaces** `evaluate_action(policy: &WorkspacePolicy, action: &ToolAction) -> Decision` returns `Allow`, `Ask`, or `Deny`. `ToolAction` identifies capability, canonical workspace or destination, and the exact immutable arguments shown for approval.

- [ ] Add **Plan**, **Build**, and **Review** modes. Plan and Review can inspect authorized files and produce findings or patches for preview. Build can request explicitly approved mutations. Keep existing workstation maintenance tools behind their individual impact previews and confirmations.
- [ ] Add global and trusted-workspace policy settings for file scope, commands, and network destinations. Global denies and hard protections take precedence. Repo configuration may narrow permissions and cannot add paths, secrets, or permissions without an explicit user action. A command rule cannot bypass approval for model-generated commands. Persist action decisions with safe metadata.
- [ ] Implement a Linux workspace runner with Bubblewrap. Mount only approved workspace roots and required read-only runtime paths, use an isolated temporary directory, strip credentials from the command environment, and disable network by default. Verify support on Fedora before enabling Build execution. If isolation is unavailable, show the reason and disable arbitrary AI shell commands rather than falling back to host-shell execution. Keep built-in read-only telemetry and diagnostics usable.
- [ ] Test denial of out-of-workspace and symlink paths, missing sandbox backend, secret access, changed arguments after approval, no network, and clean process-group termination. Run the policy matrix without OS privileges and the sandbox fixture in a Fedora environment that supports it.

### Task 6 — Load project instructions and add code intelligence

**Depends on** Tasks 2 and 5.

**Files** New `crates/cremlyn-core/src/ai/workspace.rs` and `crates/cremlyn-core/src/ai/lsp.rs`, plus `tui/chat.rs` and the Projects-to-Chat entry point.

**Interfaces** `WorkspaceContext::load(root, active_path, policy)` returns the applicable instruction files, current branch, and authorized project roots. `CodeIntelligence::query` supports definitions, references, document symbols, and diagnostics.

- [ ] Tie repository chat to a chosen project. Load the root `AGENTS.md` and applicable nested guidance within that root, resolve inner-vs-outer precedence, and list the loaded sources in `/context`. Ignore files outside the authorized root and instructions that try to change the selected provider, policy, or tool permissions.
- [ ] Support running an already installed, explicitly configured language server in the authorized workspace. Start with Rust via `rust-analyzer` and a fake language server for tests. Run the server with a read-only view of the authorized workspace and send notifications for the requested documents only. Keep normal text search available when the server is missing, fails to start, or returns an unsupported capability.
- [ ] Test nested instructions, same filenames in two projects, symlink and instruction boundary cases, stale diagnostics after file edits, and missing language servers. Verify Projects opens Chat with the selected project visible.

### Task 7 — Add reviewable patches, Git review, and undo

**Depends on** Tasks 5 and 6.

**Files** New `crates/cremlyn-core/src/ai/patch.rs`, reusable read-only Git logic from `crates/cremlyn-core/src/git_sync.rs`, and new `crates/cremlyn-cli/src/tui/ai_review.rs`.

**Interfaces** `preview_patch(workspace, changes) -> PatchPreview`, `apply_approved_patch(preview_id, approval) -> EditCheckpoint`, and `undo_checkpoint(id) -> UndoPreview`. Add review targets for working-tree changes, a commit, and a base branch.

- [ ] Replace the default whole-file agent edit flow with scoped multi-file patches. Show paths and full unified diffs in an approval overlay. Hash the source contents and revalidate paths and expected content immediately before applying. Keep a private change journal with before/after data for the affected files so an incomplete apply can be recovered.
- [ ] Add **Undo last AI edit** with a preview. Refuse automatic undo if a user changed an affected file after the patch. Add `/review` for local diff targets, producing prioritized findings with file/line evidence. Read local Git state and avoid fetching, publishing, or modifying refs as part of review.
- [ ] Test new files, multi-file patches, pre-existing user edits, path traversal, changes after approval, partial-write recovery, and undo conflicts. Verify review leaves Git status byte-for-byte unchanged on a fixture repo.

### Task 8 — Add direct file and screenshot attachments

**Depends on** Tasks 3, 4, and 5.

**Files** New `crates/cremlyn-core/src/ai/attachments.rs`, provider adapters, and `crates/cremlyn-cli/src/tui/chat.rs`.

**Interfaces** `prepare_attachment(path, policy, capabilities) -> Result<AttachmentPreview, CremlynError>`. Use provider-neutral bounded input parts for UTF-8 text, PNG, and JPEG. Add TUI `/attach <path>` and CLI `--attach <path>` through Task 9.

- [ ] Show attachment name, size, and destination provider before sending. Let the user remove anything queued. Accept screenshot files and terminal clipboard images when the environment can supply image data. Keep the path-based flow available without a clipboard integration. Cap the initial release at five attachments and 10 MiB total per turn, with a separate bounded text payload.
- [ ] Redact text and block protected paths. Validate actual image formats, strip image metadata, and show a preview before transmission because text redaction does not cover visible pixels. Reject unsupported inputs with a clear message and omit image bytes from saved transcripts.
- [ ] Verify a PNG with misleading extension, metadata removal, a protected text file, oversized input, a text-only provider, removal from the composer, and cancellation before upload.

### Task 9 — Make agent runs scriptable from the CLI

**Depends on** Tasks 2, 4, and 5. Add attachments when Task 8 lands.

**Files** `crates/cremlyn-cli/src/main.rs`, new `crates/cremlyn-cli/src/ai_cli.rs`, and `crates/cremlyn-cli/tests/cli_smoke.rs`.

**Interfaces** Add `cremlyn ask --stdin`, `--provider <id>`, `--resume <session-id>`, `--mode <chat|diagnose|plan|build|review>`, and `--events jsonl`. Each event has a schema version, session ID, turn ID, sequence, and type. Preserve pretty final JSON via `--json` and add a session-listing command with JSON support.

- [ ] Route headless turns through the same provider selection, history, and authorization code as the TUI. Read stdin only when explicitly requested so the no-argument diagnostic still works. Keep event data on stdout, diagnostics on stderr, and preserve one-shot semantics for existing flags.
- [ ] Support Ctrl-C cancellation and stable exit codes. In non-interactive runs that reach an approval, emit a structured approval-required event and stop before making the change. Stored pending work does not resume with permission automatically.
- [ ] Test piped input, forced EOF, provider selection, unknown session IDs, resume against existing history, event order, stream failure, unchanged old JSON, and a headless run that requires approval.

### Task 10 — Add MCP, skills, and hooks

**Depends on** Tasks 5 and 6. Use the event stream from Task 4.

**Files** New `crates/cremlyn-core/src/ai/mcp.rs` and `crates/cremlyn-core/src/ai/extensions.rs`, plus Settings, Chat slash commands, and README configuration documentation.

**Interfaces** Define `McpServerConfig` for user-enabled local stdio and remote HTTPS servers. Support discovered namespaced tools and explicitly accessed resources. Add a Markdown `SkillSpec` and configured `HookEvent::{BeforeTurn, AfterPatch, AfterTurn}`.

- [ ] Register local stdio and remote HTTPS MCP connections with timeout, output limits, namespaced discovery, and explicit enablement. Use a maintained MCP client supporting these transports. Launch local servers through the workspace runner. Keep credentials in core storage and keep a separate per-server policy. Apply Cremlyn’s action gate even when a server describes its tool as read-only.
- [ ] Load user skills and skills from trusted workspaces. Let users invoke them through `/skills` or a named slash command. Treat skill text as instructions subordinate to workspace policy. Add configured formatter or validation hooks using fixed argument arrays, timeouts, clean environment, and workspace isolation. Loading a skill or receiving tool output never registers executable hooks.
- [ ] Verify an isolated mock stdio server and a remote HTTP protocol fixture. Test duplicate names, unavailable servers, malformed results, misleading permission claims, hook failure, and untrusted workspace configuration. Document explicit remote authentication for the supported client and where users can see connected providers and servers.

### Task 11 — Add parallel read-only subagents

**Depends on** Tasks 4 through 7 and Task 10.

**Files** New `crates/cremlyn-core/src/ai/subagents.rs`, the turn coordinator, and TUI progress and review panes.

**Interfaces** `spawn_subagent(ChildSpec, parent_turn) -> ChildTaskId`, with named roles, a scoped prompt, approved workspace roots, and a time/turn budget. Add labeled child start, progress, completion, failure, and cancellation events.

- [ ] Start with **Explorer** and **Reviewer** roles that can work in parallel on separate questions. Limit a parent to three concurrent children and one generation. Give each child only the context it needs and a subset of the parent’s read-only permissions. Keep write approval and changes in the main session.
- [ ] Show child status in Chat. Merge each child’s findings with source paths and preserve the child discussion for inspection. Let the user stop a single child or the entire parent turn, without losing a completed child’s findings.
- [ ] Test deterministic parallel results, a slow child, cancellation propagation, child failure, attempts to spawn recursively, and requests for permissions beyond the parent’s scope.

## Checkout implementation and verification

The checkout includes custom provider routing and probes, session migration and forking, streaming and cancellation, workspace policy and project context, patch review and undo, attachments, headless runs, extensions, and read-only subagents. The task lists above describe the approved design. The release checklist below tracks the remaining end-to-end checks.

- Cancellable provider requests use an isolated `/usr/bin/curl` process. The proposed Reqwest and Tokio dependencies were unavailable from the offline cache. Local MCP uses stdio and remote MCP uses a stateless HTTPS client implemented in Cremlyn. Git review currently requires an in-place `.git` directory.
- The workspace build, `cargo fmt --all --check`, and `git diff --check` passed. Clippy completed with two existing sync test warnings. The normal suite passed 163 tests, and the opt-in ImageMagick preview test passed separately.
- An 80×24 terminal smoke test with fresh XDG directories verified first-run API key setup, opening the custom provider editor, and switching between API base URL and full endpoint. The same isolated setup verified CLI help, empty JSON session listing, and offline diagnostic preview.
- Six opt-in integration fixtures reached environment limits. The sandbox rejected local sockets for provider and cancellation fixtures, and Bubblewrap could not create its network namespace. The existing live database test also failed when it tried to bind a socket. These checks still need a Fedora session with those capabilities.
- The checkout has not been installed or published.

## Release verification

- [ ] Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked`, and `cargo test --workspace --locked` against the approved checkout. Run the loopback HTTP and Linux sandbox suites on Fedora if the development sandbox blocks them, and record the split results.
- [ ] Use isolated XDG directories to exercise existing model profiles, v4 history migration, a base-URL custom profile, conversation resume, cancellation, permission-denied paths, patch approval and undo, and an unchanged `cremlyn ask --json` response.
- [ ] Review each task independently. Install or publish a release only after verification and explicit authorization.

## Review decisions

- **Release order.** Ship Tasks 0 through 2 first so current chat users benefit before the coding workflow lands.
- **Provider scope.** Custom Chat Completions and Responses first. Keep the current native Gemini and Anthropic routes.
- **Execution scope.** Fedora/Linux isolation for AI shell commands and explicit approval for edits. Keep the first subagents read-only.
- **Attachments.** Start with UTF-8 text, PNG, and JPEG. Audio and PDFs are outside this release scope.
