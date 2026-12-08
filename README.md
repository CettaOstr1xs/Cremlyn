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

Cremlyn pairs a high-craft interactive TUI (`cremlyn`) with scriptable `--json` subcommands—combining real-time telemetry, kernel PSI bottleneck detection, an in-memory "Why Did It Freeze?" flight recorder, project/container awareness, SFTP/FTPS/Git sync, build-artifact cleanup, local SQLite history, and secret-redacted Gemini diagnostics in a single binary.

---

## Highlights

- **Rootless Live Telemetry & Smoothed TUI:** Real-time CPU oscilloscope waveform (Braille), per-core bars with peak-hold ticks and automatic compact heatmaps (>12 threads), Memory/Swap/ZRAM/Disk I/O, kernel PSI (`C`/`IO`/`M`) & `D`-state freeze counts, thermal sensors, battery wattage, DRM/NVIDIA GPU monitoring, and dual RX/TX network sparklines.
- **Bottleneck Radar & Flight Recorder (`F`):** Continuously diagnoses host stalls (`DStateFreeze`, `DiskIoStall`, `MemoryThrash`, `ThermalThrottle`, `CpuSaturation`) and retains a rolling 60-frame flight ring plus the worst peak hitch frame—even after the system recovers.
- **Project-Aware Process Control:** Maps running PIDs by working directory onto your local workspace projects, toggles workspace/app grouping (`t`), sorts by Memory (`m`), CPU (`c`), or per-PID Disk I/O (`i`), non-destructively throttles/restores runaway jobs via `renice` + `ionice` (`n`/`N`), and safely confirms `SIGTERM` (`x`).
- **Workspace Hub, Localhost Runner & Database Config:** Scans local projects, Git dirty/ahead/behind status, VS Code SFTP & FileZilla remotes, listening dev ports (`:8080`, `:3000`, etc.), Podman & Docker containers, failed `systemd --user` services (`o`), one-tap localhost dev servers (`l` / `L` across Laravel, Yii2/Yii3, cPanel mirrors, Node, Python, Rust, Go), and a separated Database Configuration panel (`d` / `t` for PostgreSQL, MySQL, MariaDB, SQLite, Firebase, Supabase).
- **Bloat & Maintenance Safety:** Marker-verified scanning/cleanup for regenerable artifacts (`target`, `node_modules`, `.venv`, `.next`, `build` via `B` / `cremlyn bloat`) and dry-run workstation cleanup previews (`M` / `cremlyn refresh`) requiring explicit confirmation or `--yes`.
- **14 Color Appearances + Pixel Transitions:** Press `Esc` for the minimalist pixel-art pause menu -> **Settings** (`1 GENERAL` | `2 APPEARANCE` sidebar) to preview and save themes (including `Cremlyn Forest`, `Wine & Sand`, `Cool Teal & Ice`, `Black & Lime`, `Obsidian & Sunburst`, `Espresso & Mango`, and an animated 20 FPS `Prism Rainbow`), stored in `~/.config/cremlyn/theme.txt`.
- **Redacted Gemini AI Assistant:** Built-in `4 AI CHAT` tab and `cremlyn ask` CLI command supporting payload preview (`--preview` / `/preview`), adjustable reasoning effort (`low`/`medium`/`high`), SQLite-backed conversation history, and automatic scrubbing of keys, tokens, URLs, credentials, and home paths before anything leaves your machine.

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

### Requirements
- **Supported Linux Distros (`x86_64` or `aarch64`, `systemd`):**
  - **Fedora Workstation** (`dnf5` / `dnf`, `podman`)
  - **CachyOS / Arch Linux / EndeavourOS** (`checkupdates` from `pacman-contrib`, `pacman`, optional `paru`/`yay`, `podman` or `docker`)
  - **Ubuntu / Debian** (`apt`, `docker` or `podman`)
- **Build Toolchain:** Rust `1.85+` (Rust **2024 edition**) and C linker (`gcc` / `clang` / `base-devel` / `build-essential`).
  - Note: SQLite (`rusqlite` bundled) and TLS (`rustls` + `webpki-roots`) are statically bundled—no external `sqlite3-devel` or `openssl-devel` runtime libraries required.
- **Optional Runtime Tools** (detected automatically when installed):
  - `git`, `podman` or `docker`, `systemctl` / `journalctl` (user units), `ip` (`iproute2`), `ss`, `nvidia-smi`, `notify-send`, `xdg-open`, `renice` / `ionice`.

#### Per-Distro Prerequisites
```bash
# CachyOS / Arch Linux / EndeavourOS
sudo pacman -S --needed rust base-devel git iproute2 pacman-contrib libnotify xdg-utils

# Ubuntu / Debian
sudo apt update && sudo apt install -y build-essential git iproute2 libnotify-bin xdg-utils curl

# Fedora Workstation
sudo dnf install -y gcc git iproute libnotify xdg-utils
```
*(If your distro repo ships an older `rustc`, install Rust `1.85+` via `rustup` before running `cargo install`.)*

### Build & Install from Source

```bash
git clone https://github.com/CettaOstr1xs/Cremlyn.git
cd Cremlyn
cargo install --locked --path crates/cremlyn-cli
```

Make sure `~/.cargo/bin` is in your `PATH`, then run `cremlyn`.

### Configuring Gemini AI (Optional)

Provide an API key via environment variable or local key file (`chmod 600`):

```bash
export GEMINI_API_KEY="your-key-here"
# or
mkdir -p ~/.config/cremlyn && printf '%s\n' "your-key-here" > ~/.config/cremlyn/gemini.key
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
- `~/.config/cremlyn/gemini.key` — Optional local Gemini API key.
- `~/.local/share/cremlyn/cremlyn.db` — Local SQLite database for telemetry snapshots, sync logs, and saved AI chat sessions.

---

## Architecture

- [`crates/cremlyn-core`](crates/cremlyn-core) — System telemetry collection (`/proc`, PSI, DRM/NVIDIA GPU, sockets), SQLite persistence (`HistoryStore`), project/remote/git sync engines, bloat & refresh planners, `systemd --user` timer management, and the Gemini AI gateway with payload redaction. Uses `thiserror` and emits no terminal UI directly.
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
