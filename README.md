<p align="center">
  <img src="docs/cremlyn-logo.svg" alt="CREMLYN" width="640" />
</p>

<p align="center">
  <strong>CLI-first Linux System Observatory &amp; Personal Dev Environment Manager</strong><br />
  Built in Rust 2024 for Fedora Workstation, CachyOS / Arch / EndeavourOS, and Ubuntu / Debian
</p>

<p align="center">
  <img src="docs/screenshots/dashboard.png" alt="Cremlyn interactive TUI dashboard" width="100%" />
</p>

Cremlyn pairs a high-craft interactive TUI (`cremlyn`) with scriptable `--json` subcommands—combining real-time telemetry, kernel PSI bottleneck detection, an in-memory "Why Did It Freeze?" flight recorder, project/container awareness, SFTP/FTPS/Git sync, build-artifact cleanup, local SQLite history, and secret-redacted AI diagnostics in a single binary.

---

## Highlights

- **Rootless Live Telemetry & Smoothed TUI:** Real-time CPU oscilloscope waveform (Braille), per-core bars with peak-hold ticks and automatic compact heatmaps (>12 threads), Memory/Swap/ZRAM/Disk I/O, kernel PSI (`C`/`IO`/`M`) & `D`-state freeze counts, thermal sensors, battery wattage, DRM/NVIDIA GPU monitoring, and dual RX/TX network sparklines.
- **Bottleneck Radar & Flight Recorder (`F`):** Continuously diagnoses host stalls (`DStateFreeze`, `DiskIoStall`, `MemoryThrash`, `ThermalThrottle`, `CpuSaturation`) and retains a rolling 60-frame flight ring plus the worst peak hitch frame—even after the system recovers.
- **Project-Aware Process Control:** Maps running PIDs by working directory onto your local workspace projects, toggles workspace/app grouping (`t`), sorts by Memory (`m`), CPU (`c`), or per-PID Disk I/O (`i`), non-destructively throttles/restores runaway jobs via `renice` + `ionice` (`n`/`N`), and safely confirms `SIGTERM` (`x`).
- **Workspace Hub, Localhost Runner & Database Config:** Scans local projects, Git dirty/ahead/behind status, VS Code SFTP & FileZilla remotes, listening dev ports (`:8080`, `:3000`, etc.), Podman & Docker containers, failed `systemd --user` services (`o`), one-tap localhost dev servers (`l` / `L` across Laravel, Yii2/Yii3, cPanel mirrors, Node, Python, Rust, Go), and a separated Database Configuration panel (`d` / `t` for PostgreSQL, MySQL, MariaDB, SQLite, Firebase, Supabase).
- **Bloat & Maintenance Safety:** Marker-verified scanning/cleanup for regenerable artifacts (`target`, `node_modules`, `.venv`, `.next`, `build` via `B` / `cremlyn bloat`) and dry-run workstation cleanup previews (`M` / `cremlyn refresh`) requiring explicit confirmation or `--yes`.
- **14 Color Appearances + Pixel Transitions:** Press `Esc` for the minimalist pixel-art pause menu -> **Settings** (`1 GENERAL` | `2 APPEARANCE` sidebar) to preview and save themes (including `Cremlyn Forest`, `Wine & Sand`, `Cool Teal & Ice`, `Black & Lime`, `Obsidian & Sunburst`, `Espresso & Mango`, and an animated 20 FPS `Prism Rainbow`), stored in `~/.config/cremlyn/theme.txt`.
- **Redacted Multi-Provider AI Assistant:** Built-in `4 AI CHAT` tab and `cremlyn ask` CLI command supporting **Google Gemini**, **ChatGPT (OpenAI)**, **Claude (Anthropic)**, and **DeepSeek** (`/model` to switch), payload preview (`--preview` / `/preview`), adjustable reasoning effort (`low`/`medium`/`high`), SQLite-backed conversation history, and automatic scrubbing of keys, tokens, URLs, credentials, and home paths before anything leaves your machine.

---

## Interactive TUI Controls

Running `cremlyn` in a terminal launches the interactive observatory dashboard (`1 Processes` | `2 GPU` | `3 Projects` | `4 AI Chat` | `5 History`):

| Key | Action |
| :--- | :--- |
| `1`–`5` / `Tab` | Switch right-hand view (`Processes`, `GPU`, `Projects`, `AI Chat`, `History`) |
| `Esc` | Open Pause Menu (`SETTINGS`, `HELP`, `QUIT`), or close active modal / filter |
| `Ctrl+K` / `:` | Open fuzzy Command Palette across tabs, actions, AI commands, and projects |
| `?` / `F1` | Open Commands & Shortcuts reference overlay |
| `m` / `c` / `i` | Sort Processes by Memory / CPU / Disk I/O |
| `t` | Toggle Project/Application process grouping |
| `n` / `N` | Throttle (`renice +15` + `ionice idle`) / restore selected PID |
| `Enter` / `x` | Inspect selected process / Send `SIGTERM` (with confirmation) |
| `F` | Open "Why Did It Freeze?" Flight Recorder (`p` jumps to Peak Hitch) |
| `l` / `L` | Open project Localhost Runner / One-tap start-stop in `3 Projects` |
| `d` / `t` | Configure Database (`PostgreSQL`/`MySQL`/`MariaDB`/`SQLite`/`Firebase`/`Supabase`) / Test connection |
| `o` / `!` | Dev Services Inspector / Threshold Alerts & desktop notifications config |
| `B` / `M` | Workspace Bloat Cleaner / Workstation Maintenance preview |
| `/` | Filter visible processes, projects, or history entries |
| `q` | Quit Cremlyn cleanly |

---

## CLI Commands

All read-only commands work without `root` and support `--json` for scripting:

```bash
# Launch the interactive TUI (or auto-switch to static view when piped)
cremlyn

# One-shot snapshot or terminal watch mode
cremlyn status --once
cremlyn status --watch 2
cremlyn status --once --json

# Scan workspace projects, git status, ports, and artifacts
cremlyn env
cremlyn env ~/Projects --json

# Scan & clean regenerable build artifacts (dry preview unless --clean --yes)
cremlyn bloat
cremlyn bloat --clean

# Preview safe workstation refresh (caches, failed user units; --ram asks sudo)
cremlyn refresh --dry-run

# Inspect VS Code SFTP / FileZilla / Git remotes and diff pending changes
cremlyn sync sites
cremlyn sync git
cremlyn sync --pull

# Local SQLite telemetry history & non-root systemd --user snapshot timer
cremlyn snapshot --note "before system upgrade"
cremlyn history --since 24h
cremlyn timer install --interval 15
cremlyn timer status

# Redacted AI diagnostics (preview redacted payload offline first)
cremlyn ask --preview
cremlyn ask "Why is swap pressure elevated?"
```

---

## Installation

**Supported Linux Distros (`x86_64` & `aarch64`, `systemd`):** Fedora Workstation, CachyOS / Arch Linux / EndeavourOS, and Ubuntu / Debian. SQLite and TLS are statically bundled inside `cremlyn`.

### One-Line Install (Prebuilt Binary — Recommended)

```bash
curl -fsSL https://raw.githubusercontent.com/CettaOstr1xs/Cremlyn/main/install.sh | sh
```

### Package Managers & Cargo

```bash
# Fedora (install .rpm from GitHub Releases)
sudo dnf install -y https://github.com/CettaOstr1xs/Cremlyn/releases/latest/download/cremlyn-x86_64.rpm

# Ubuntu / Debian (install .deb from GitHub Releases)
curl -fsSLO https://github.com/CettaOstr1xs/Cremlyn/releases/latest/download/cremlyn-amd64.deb && sudo apt install -y ./cremlyn-amd64.deb

# CachyOS / Arch Linux / EndeavourOS (AUR PKGBUILD in packaging/aur/PKGBUILD)
paru -S cremlyn   # or: yay -S cremlyn

# From source via Cargo (requires Rust 1.85+ and a C linker)
cargo install --git https://github.com/CettaOstr1xs/Cremlyn cremlyn-cli
```

*(Prebuilt release tarballs, `.rpm`, and `.deb` packages are published by `.github/workflows/release.yml` on `v*` git tags; `paru -S cremlyn` applies once `packaging/aur/PKGBUILD` is pushed to the AUR, and `packaging/rpm/cremlyn.spec` is ready for Fedora COPR. Until a release tag is pushed, use `cargo install --git` or build locally below.)*

<details>
<summary>Manual source build (git clone)</summary>

```bash
git clone https://github.com/CettaOstr1xs/Cremlyn.git
cd Cremlyn
cargo install --locked --path crates/cremlyn-cli
```

</details>

### AI Chat and project work

Open **AI Chat** to set up an API key, or use **Settings → AI Providers & API Keys**. Use `/providers` to manage profiles from Chat. A custom profile accepts an API base URL such as `https://example.com/v1` or a complete endpoint. In the editor, use **F2** to select the URL type, **F3** to list models, **F4** to test the connection, and **F5** to select Chat Completions or Responses. Use **F6** to enable images for a capable custom model and **F7** to toggle streaming. Connection tests send a short test prompt. Keyless HTTP is available for loopback endpoints.

| Control | Action |
| --- | --- |
| `/mode chat` or `/mode diagnose` | Send ordinary chat, or explicitly include redacted workstation diagnostics and diagnostic tools. |
| `Esc` during a reply | Stop the current turn. Press Enter during a reply to queue one follow-up. |
| `/history`, `/fork` | Resume a pinned conversation or branch from the current chat. Press **f** in History to view a conversation with your current provider, then use `/fork confirm` to send its context to that provider. |
| **A** in Projects, or `/project <path>` | Open a repository chat in read-only Plan mode. |
| `/context [path]` | Show active project guidance, including nested `AGENTS.md` instructions for the selected path. |
| `/mode build`, `/review [working\|commit <ref>\|base <ref>]`, `/undo` | Request reviewable edits, review Git differences, or preview undo of the last AI patch. |
| `/attach <path>`, `/attach-clipboard`, `/attachments`, `/detach <number>` | Queue or remove text and supported image attachments. Image previews need ImageMagick. Clipboard images also need `wl-paste` or `xclip`. |
| `/skills`, `/skill <name> <prompt>`, `/mcp` | List configured skills or MCP servers, and invoke a skill. |
| `/delegate explorer <question> \| reviewer <question>`, `/children`, `/stop-child <id\|all>` | Run up to three read-only child investigations and inspect their results. |

AI sessions use `/usr/bin/curl` for cancellable provider requests. Install Bubblewrap for isolated workspace commands, language servers, hooks, and local MCP programs. These programs see a filtered read-only workspace snapshot with writable temporary storage, and their network access is disabled. Use the patch approval flow to persist source edits. Set `CREMLYN_AI_LANGUAGE_SERVER` to the absolute path of an installed language server, such as a standalone rust-analyzer binary, to add code queries. Git review supports checkouts with an in-place `.git` directory.

For scripts, use `cremlyn ask --stdin --provider <id> --events jsonl`, `cremlyn sessions --json`, or `cremlyn ask --resume <session-id> "Continue the investigation"`. See `cremlyn ask --help` for workspace modes and attachment options. Use `--confirm-image-upload` after reviewing an image preview and `--confirm-history-transfer` to replay history whose original provider was not recorded. Headless runs stop at approval-required actions.

Workspace policy is loaded from the user-owned private `workspace-policy.json` under the Cremlyn XDG config directory. Use `global` and `workspaces` keyed by canonical project path. Rules can restrict file prefixes and set exact command and HTTPS destination allow/deny lists. Agent commands still need explicit approval. Configure hooks and named MCP servers in private `ai-extensions.json`, with a canonical `workspace` in each `hooks` or `mcp` entry. Hook entries contain a `hook` with `event`, `program`, `args`, and `timeout_seconds`. MCP entries contain a `server` with its name, transport, timeout, size limit, and tool/resource allowlists. HTTPS entries may specify `token_env` separately. Keep tokens in the named environment variable and allow the exact HTTPS endpoint in workspace policy. User skills are Markdown files in the Cremlyn config `skills/` directory. A selected project can use `.cremlyn-skills/`. Start a skill with YAML-style `name` and `description` fields between `---` delimiters.

Provide any supported provider key via environment variable or local key file (`chmod 600`), then switch models anytime with `/model` or `cremlyn ask --model <id>`:

```bash
# Google Gemini (default: gemini-3.5-flash-lite)
export GEMINI_API_KEY="your-gemini-key"        # or ~/.config/cremlyn/gemini.key

# OpenAI ChatGPT (gpt-4.1-mini, gpt-4.1, o4-mini)
export OPENAI_API_KEY="your-openai-key"        # or ~/.config/cremlyn/openai.key

# Anthropic Claude (claude-sonnet-4-20250514, claude-3-5-haiku-latest, claude-opus-4-20250514)
export ANTHROPIC_API_KEY="your-claude-key"     # or ~/.config/cremlyn/anthropic.key

# DeepSeek (deepseek-chat, deepseek-reasoner)
export DEEPSEEK_API_KEY="your-deepseek-key"    # or ~/.config/cremlyn/deepseek.key
```

Before sending anything externally, inspect the scrubbed diagnostic bundle with `cremlyn ask --preview` (or `/preview` inside `4 AI CHAT`).

---

## Configuration & Data Paths

Cremlyn follows XDG base directories:
- `~/.config/cremlyn/workspaces.txt` — Watched project root directories (`~/Personal.Projects`, `~/Projects`, or current dir by default).
- `~/.config/cremlyn/theme.txt` — Selected TUI color appearance.
- `~/.config/cremlyn/alerts.json` — Threshold alert limits & `notify-send` toggle.
- `~/.config/cremlyn/remotes.json` — Linked SFTP/FTP remote targets (`0600` permissions).
- `~/.config/cremlyn/localhost.json` — Saved per-project localhost runner commands & custom presets.
- `~/.config/cremlyn/databases.json` — Saved per-project non-secret database connection overrides.
- `~/.config/cremlyn/gemini.key` (plus `openai.key`, `anthropic.key`, `claude.key`, `deepseek.key`) — Optional local AI provider API keys.
- `~/.config/cremlyn/custom-ai-providers.json` — Custom chat profiles and API keys (`0600` permissions).
- `~/.local/share/cremlyn/cremlyn.db` — Local SQLite database for telemetry snapshots, sync logs, and saved AI chat sessions.
- `$XDG_CACHE_HOME/cremlyn/sync/` (default `~/.cache/cremlyn/sync/`) — Private SFTP content-comparison cache, scoped to each server and local project. The first verification runs in the background; later scans reuse results while file metadata matches. Press `R` in Server Sync to clear that cache and compare all same-size files again. File changes that preserve both size and timestamps require a full recheck. Server listings with date-only timestamps are rechecked instead of cached.

---

## Architecture

- [`crates/cremlyn-core`](crates/cremlyn-core) — System telemetry collection (`/proc`, PSI, DRM/NVIDIA GPU, sockets), SQLite persistence (`HistoryStore`), project/remote/git/localhost/database managers, bloat & refresh planners, `systemd --user` timer management, and the multi-provider AI gateway (Gemini, ChatGPT, Claude, DeepSeek) with payload redaction. Uses `thiserror` and emits no terminal UI directly.
- [`crates/cremlyn-cli`](crates/cremlyn-cli) — Thin `clap` CLI & `ratatui`/`crossterm` TUI binary (`cremlyn`) rendering interactive views, `--json` output, and ANSI/plain terminal summaries. Uses `anyhow` and forbids `unsafe` code and `.unwrap()` in production paths workspace-wide.

---

## Development & Verification

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

---

## License

Licensed under the [MIT License](LICENSE).
