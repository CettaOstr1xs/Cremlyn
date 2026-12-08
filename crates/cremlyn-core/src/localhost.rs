//! Per-project localhost dev server preset detection, profile storage, and lifecycle control.
//!
//! Automatically detects run commands across common frameworks (including **Laravel**, **Yii2/Yii3**,
//! PHP, Node/Vite/Next, Python Django/FastAPI/Flask, Rust, Go, Flutter, Podman Compose, and Make/Just),
//! stores custom per-project overrides under `~/.config/cremlyn/localhost.json`, and manages non-root
//! child process groups safely without invoking an interactive shell.

use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::CremlynError;

const DEV_LOG_CAP: usize = 400;

/// Detected or saved localhost server preset for a local project directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalhostPreset {
    /// Human-friendly label shown in the runner list (e.g., `Laravel Artisan Serve`).
    pub label: String,
    /// Detected framework or stack tag (e.g., `Laravel`, `Yii`, `Node`, `Python`, `Saved`).
    pub framework: String,
    /// Executable binary to invoke directly (without a subshell).
    pub program: String,
    /// Arguments passed to [`Self::program`].
    pub args: Vec<String>,
    /// Expected listening localhost TCP port, when known.
    pub default_port: Option<u16>,
    /// Browser URL associated with this preset, when web-accessible.
    pub url: Option<String>,
    /// Optional working directory override (e.g. app subfolder inside a cPanel mirror).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<PathBuf>,
}

impl LocalhostPreset {
    /// Render the full command line for preview and editing.
    #[must_use]
    pub fn command_display(&self) -> String {
        if self.args.is_empty() {
            return self.program.clone();
        }
        let mut parts = Vec::with_capacity(self.args.len() + 1);
        parts.push(shell_quote_token(&self.program));
        for arg in &self.args {
            parts.push(shell_quote_token(arg));
        }
        parts.join(" ")
    }
}

fn shell_quote_token(tok: &str) -> String {
    if !tok.is_empty()
        && !tok
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\'')
    {
        tok.to_string()
    } else {
        format!("\"{}\"", tok.replace('"', "\\\""))
    }
}

/// User-saved custom localhost command per project (`~/.config/cremlyn/localhost.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedLocalhostProfile {
    /// Display label (`Custom` or selected preset label).
    pub label: String,
    /// Executable binary name or path.
    pub program: String,
    /// Argument list passed directly to [`Self::program`].
    pub args: Vec<String>,
    /// Optional port displayed in the Projects tab and opened in browser.
    pub port: Option<u16>,
    /// Optional working directory override remembered alongside custom commands or sub-app presets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<PathBuf>,
}

impl SavedLocalhostProfile {
    /// Convert a saved profile into a launchable [`LocalhostPreset`].
    #[must_use]
    pub fn to_preset(&self) -> LocalhostPreset {
        let port = self.port.or_else(|| infer_port_from_args(&self.args));
        LocalhostPreset {
            label: self.label.clone(),
            framework: String::from("Saved"),
            program: self.program.clone(),
            args: self.args.clone(),
            default_port: port,
            url: port.map(|p| format!("http://127.0.0.1:{p}")),
            working_dir: self.working_dir.clone(),
        }
    }
}

/// Resolve `~/.config/cremlyn/localhost.json` respecting `$XDG_CONFIG_HOME`.
#[must_use]
pub fn default_localhost_config_path() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("cremlyn").join("localhost.json");
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("cremlyn")
            .join("localhost.json");
    }
    PathBuf::from("localhost.json")
}

/// Load all persisted per-project localhost profiles from `~/.config/cremlyn/localhost.json`.
#[must_use]
pub fn load_localhost_profiles() -> BTreeMap<PathBuf, SavedLocalhostProfile> {
    load_localhost_profiles_from(&default_localhost_config_path())
}

/// Load persisted per-project localhost profiles from an explicit JSON file path.
#[must_use]
pub fn load_localhost_profiles_from(path: &Path) -> BTreeMap<PathBuf, SavedLocalhostProfile> {
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let parsed: BTreeMap<String, SavedLocalhostProfile> =
        serde_json::from_str(&raw).unwrap_or_default();
    parsed
        .into_iter()
        .map(|(k, v)| (PathBuf::from(k), v))
        .collect()
}

/// Save a project's localhost profile to `~/.config/cremlyn/localhost.json`.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] or [`CremlynError::System`] on write/serialization failure.
pub fn save_localhost_profile(
    project_path: &Path,
    profile: &SavedLocalhostProfile,
) -> Result<(), CremlynError> {
    save_localhost_profile_to(&default_localhost_config_path(), project_path, profile)
}

/// Save a project's localhost profile to an explicit JSON file path.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] or [`CremlynError::System`] on write/serialization failure.
pub fn save_localhost_profile_to(
    config_path: &Path,
    project_path: &Path,
    profile: &SavedLocalhostProfile,
) -> Result<(), CremlynError> {
    let mut map: BTreeMap<String, SavedLocalhostProfile> = fs::read_to_string(config_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let key = fs::canonicalize(project_path)
        .unwrap_or_else(|_| project_path.to_path_buf())
        .to_string_lossy()
        .into_owned();
    map.insert(key, profile.clone());

    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(&map).map_err(|e| {
        CremlynError::System(format!("failed to serialize localhost profiles: {e}"))
    })?;
    fs::write(config_path, json)?;
    Ok(())
}

/// Parse an editable command line into `(program, args)` cleanly without invoking `/bin/sh`.
///
/// Supports single/double quotes and backslash escapes inside double quotes.
///
/// # Errors
///
/// Returns [`CremlynError::System`] if the command is empty, unclosed quotes exist, or shell
/// metacharacters (`&&`, `||`, `;`, `|`) are passed instead of a direct executable + args.
pub fn parse_command_tokens(raw: &str) -> Result<(String, Vec<String>), CremlynError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;

    for ch in raw.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            has_token = true;
            continue;
        }
        if in_double {
            match ch {
                '\\' => escaped = true,
                '"' => in_double = false,
                _ => current.push(ch),
            }
            has_token = true;
            continue;
        }
        match ch {
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            '\\' => {
                escaped = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            _ => {
                current.push(ch);
                has_token = true;
            }
        }
    }

    if escaped || in_single || in_double {
        return Err(CremlynError::System(String::from(
            "unterminated quote or escape in command",
        )));
    }
    if has_token {
        tokens.push(current);
    }
    let Some(program) = tokens.first().cloned() else {
        return Err(CremlynError::System(String::from(
            "localhost command cannot be empty",
        )));
    };
    if program.contains(';')
        || program.contains('|')
        || program.contains('&')
        || tokens
            .iter()
            .any(|t| matches!(t.as_str(), ";" | "|" | "||" | "&&" | "&"))
    {
        return Err(CremlynError::System(String::from(
            "shell chaining operators are not supported; enter a single command and arguments",
        )));
    }
    Ok((program, tokens.into_iter().skip(1).collect()))
}

/// Infer a TCP port number from common dev-server CLI flags (`--port=8000`, `127.0.0.1:8080`, etc.).
#[must_use]
pub fn infer_port_from_args(args: &[String]) -> Option<u16> {
    for (idx, arg) in args.iter().enumerate() {
        if let Some(val) = arg
            .strip_prefix("--port=")
            .or_else(|| arg.strip_prefix("-p="))
            .or_else(|| arg.strip_prefix("--web-port="))
            && let Ok(port) = val.parse::<u16>()
        {
            return Some(port);
        }
        if matches!(arg.as_str(), "--port" | "-p" | "--web-port")
            && let Some(next) = args.get(idx + 1)
            && let Ok(port) = next.parse::<u16>()
        {
            return Some(port);
        }
        if let Some((_, right)) = arg.rsplit_once(':')
            && let Ok(port) = right.parse::<u16>()
            && port >= 80
        {
            return Some(port);
        }
        if let Ok(port) = arg.parse::<u16>()
            && port >= 1024
        {
            return Some(port);
        }
    }
    None
}

/// Detect launchable localhost presets from manifest/framework markers inside `project_dir`.
///
/// Recognizes **Laravel** (`artisan`, Octane, Vite), **Yii2/Yii3** (`yii` script, `frontend/web`,
/// `backend/web`, `composer.json` `yiisoft/*`), **cPanel / hosting mirrors** (`public_html/`,
/// `htdocs/`, sibling app subfolders + `router.php`), generic PHP, Node (`package.json` scripts +
/// lockfile), Python (`.venv`, Django `manage.py`, FastAPI/Uvicorn, Flask, HTTP), Rust
/// (`trunk`/`cargo`), Go, Flutter, Podman Compose, `justfile`/`Makefile`, and static `index.html`.
#[must_use]
pub fn detect_localhost_presets(project_dir: &Path) -> Vec<LocalhostPreset> {
    let mut presets = Vec::new();
    let py_bin = detect_python_binary(project_dir);

    let subdirs = list_candidate_subapp_dirs(project_dir);

    // 0. Hosting mirrors (`public_html/`, `htdocs/`, optional `<subapp>/router.php`)
    let has_public_html = project_dir.join("public_html").is_dir();
    if has_public_html {
        if project_dir.join("router.php").is_file() {
            presets.push(LocalhostPreset {
                label: String::from("cPanel Router (public_html)"),
                framework: String::from("cPanel"),
                program: String::from("php"),
                args: vec![
                    String::from("-S"),
                    String::from("127.0.0.1:8080"),
                    String::from("-t"),
                    String::from("public_html"),
                    String::from("router.php"),
                ],
                default_port: Some(8080),
                url: Some(String::from("http://127.0.0.1:8080")),
                working_dir: None,
            });
        }
        for sub in &subdirs {
            if sub.join("router.php").is_file()
                && let Some(subname) = sub.file_name().and_then(|n| n.to_str())
            {
                presets.push(LocalhostPreset {
                    label: format!("cPanel Router (public_html · {subname}/router.php)"),
                    framework: String::from("cPanel"),
                    program: String::from("php"),
                    args: vec![
                        String::from("-S"),
                        String::from("127.0.0.1:8080"),
                        String::from("-t"),
                        String::from("public_html"),
                        format!("{subname}/router.php"),
                    ],
                    default_port: Some(8080),
                    url: Some(String::from("http://127.0.0.1:8080")),
                    working_dir: None,
                });
            }
        }
        if project_dir.join("public_html/index.php").is_file() {
            presets.push(LocalhostPreset {
                label: String::from("cPanel PHP Server (-t public_html)"),
                framework: String::from("cPanel"),
                program: String::from("php"),
                args: vec![
                    String::from("-S"),
                    String::from("127.0.0.1:8080"),
                    String::from("-t"),
                    String::from("public_html"),
                ],
                default_port: Some(8080),
                url: Some(String::from("http://127.0.0.1:8080")),
                working_dir: None,
            });
        } else if project_dir.join("public_html/index.html").is_file() {
            presets.push(LocalhostPreset {
                label: String::from("cPanel Static Site (public_html)"),
                framework: String::from("cPanel"),
                program: py_bin.clone(),
                args: vec![
                    String::from("-m"),
                    String::from("http.server"),
                    String::from("8080"),
                    String::from("--bind"),
                    String::from("127.0.0.1"),
                    String::from("--directory"),
                    String::from("public_html"),
                ],
                default_port: Some(8080),
                url: Some(String::from("http://127.0.0.1:8080")),
                working_dir: None,
            });
        }
    }

    if project_dir.join("htdocs").is_dir() {
        if project_dir.join("htdocs/index.php").is_file() {
            presets.push(LocalhostPreset {
                label: String::from("PHP Server (-t htdocs)"),
                framework: String::from("PHP"),
                program: String::from("php"),
                args: vec![
                    String::from("-S"),
                    String::from("127.0.0.1:8080"),
                    String::from("-t"),
                    String::from("htdocs"),
                ],
                default_port: Some(8080),
                url: Some(String::from("http://127.0.0.1:8080")),
                working_dir: None,
            });
        } else if project_dir.join("htdocs/index.html").is_file() {
            presets.push(LocalhostPreset {
                label: String::from("Static HTTP Server (htdocs)"),
                framework: String::from("Web"),
                program: py_bin.clone(),
                args: vec![
                    String::from("-m"),
                    String::from("http.server"),
                    String::from("8080"),
                    String::from("--bind"),
                    String::from("127.0.0.1"),
                    String::from("--directory"),
                    String::from("htdocs"),
                ],
                default_port: Some(8080),
                url: Some(String::from("http://127.0.0.1:8080")),
                working_dir: None,
            });
        }
    }

    let is_hosting_mirror = has_public_html
        || project_dir.join("htdocs").is_dir()
        || project_dir.join(".cpanel").is_dir();

    // 1. Direct root markers
    let root_presets = detect_presets_in_dir(project_dir, None, true);
    let root_had_presets = !root_presets.is_empty();
    presets.extend(root_presets);

    // 2. Immediate non-system app subfolders (for hosting mirrors or monorepo containers)
    if is_hosting_mirror || !root_had_presets {
        for sub in subdirs {
            let Some(subname) = sub.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            for mut preset in detect_presets_in_dir(&sub, None, false) {
                preset.label = format!("{} ({subname})", preset.label);
                if preset.working_dir.is_none() {
                    preset.working_dir = Some(sub.clone());
                }
                presets.push(preset);
            }
        }
    }

    presets
}

fn list_candidate_subapp_dirs(project_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(project_dir) else {
        return Vec::new();
    };
    let mut subdirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            (!crate::env::is_non_app_mirror_dir(&name) && path.is_dir()).then_some(path)
        })
        .collect();
    subdirs.sort();
    subdirs.truncate(32);
    subdirs
}

fn detect_presets_in_dir(
    project_dir: &Path,
    working_dir: Option<PathBuf>,
    allow_static_fallback: bool,
) -> Vec<LocalhostPreset> {
    let mut presets = Vec::new();

    // 0. Project-local dev launcher script (`run-local.sh` / `start-local.sh` / `dev.sh`)
    for script_name in ["run-local.sh", "start-local.sh", "dev.sh"] {
        let script_path = project_dir.join(script_name);
        if script_path.is_file() {
            let script_body = fs::read_to_string(&script_path).unwrap_or_default();
            let port = infer_port_from_shell_script(&script_body).or(Some(8080));
            presets.push(LocalhostPreset {
                label: format!("Project Script (./{script_name})"),
                framework: String::from("Script"),
                program: String::from("bash"),
                args: vec![String::from(script_name)],
                default_port: port,
                url: port.map(|p| format!("http://127.0.0.1:{p}")),
                working_dir: working_dir.clone(),
            });
            break;
        }
    }

    let composer_raw = fs::read_to_string(project_dir.join("composer.json")).ok();
    let composer_lower = composer_raw
        .as_deref()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    // 1. Laravel (`artisan`)
    if project_dir.join("artisan").is_file() {
        presets.push(LocalhostPreset {
            label: String::from("Laravel Artisan Serve"),
            framework: String::from("Laravel"),
            program: String::from("php"),
            args: vec![
                String::from("artisan"),
                String::from("serve"),
                String::from("--host=127.0.0.1"),
                String::from("--port=8000"),
            ],
            default_port: Some(8000),
            url: Some(String::from("http://127.0.0.1:8000")),
            working_dir: working_dir.clone(),
        });
        if composer_lower.contains("laravel/octane") {
            presets.push(LocalhostPreset {
                label: String::from("Laravel Octane"),
                framework: String::from("Laravel"),
                program: String::from("php"),
                args: vec![
                    String::from("artisan"),
                    String::from("octane:start"),
                    String::from("--host=127.0.0.1"),
                    String::from("--port=8000"),
                ],
                default_port: Some(8000),
                url: Some(String::from("http://127.0.0.1:8000")),
                working_dir: working_dir.clone(),
            });
        }
    }

    // 2. Yii Framework (`yii` CLI / `yiisoft/yii2` / `yiisoft/yii` / `yiisoft/app`)
    let is_yii = project_dir.join("yii").is_file()
        || composer_lower.contains("yiisoft/yii2")
        || composer_lower.contains("yiisoft/yii")
        || composer_lower.contains("yiisoft/app");
    if is_yii {
        let has_yii_cli = project_dir.join("yii").is_file();
        let has_frontend_web = project_dir.join("frontend").join("web").is_dir();
        let has_backend_web = project_dir.join("backend").join("web").is_dir();
        let has_public_dir = project_dir.join("public").join("index.php").is_file();
        let has_web_dir = project_dir.join("web").join("index.php").is_file();

        if has_yii_cli && has_frontend_web {
            // Yii2 Advanced Template: separate frontend and backend entrypoints.
            presets.push(LocalhostPreset {
                label: String::from("Yii2 Advanced Frontend"),
                framework: String::from("Yii"),
                program: String::from("php"),
                args: vec![
                    String::from("yii"),
                    String::from("serve"),
                    String::from("--docroot=frontend/web"),
                    String::from("127.0.0.1:8080"),
                ],
                default_port: Some(8080),
                url: Some(String::from("http://127.0.0.1:8080")),
                working_dir: working_dir.clone(),
            });
            if has_backend_web {
                presets.push(LocalhostPreset {
                    label: String::from("Yii2 Advanced Backend"),
                    framework: String::from("Yii"),
                    program: String::from("php"),
                    args: vec![
                        String::from("yii"),
                        String::from("serve"),
                        String::from("--docroot=backend/web"),
                        String::from("127.0.0.1:8081"),
                    ],
                    default_port: Some(8081),
                    url: Some(String::from("http://127.0.0.1:8081")),
                    working_dir: working_dir.clone(),
                });
            }
        } else if has_yii_cli {
            presets.push(LocalhostPreset {
                label: String::from("Yii2 Console Serve"),
                framework: String::from("Yii"),
                program: String::from("php"),
                args: vec![
                    String::from("yii"),
                    String::from("serve"),
                    String::from("127.0.0.1:8080"),
                ],
                default_port: Some(8080),
                url: Some(String::from("http://127.0.0.1:8080")),
                working_dir: working_dir.clone(),
            });
        }

        if has_public_dir || (!has_yii_cli && has_web_dir) {
            let docroot = if has_public_dir { "public" } else { "web" };
            presets.push(LocalhostPreset {
                label: format!("Yii Built-in PHP Server (-t {docroot})"),
                framework: String::from("Yii"),
                program: String::from("php"),
                args: vec![
                    String::from("-S"),
                    String::from("127.0.0.1:8080"),
                    String::from("-t"),
                    String::from(docroot),
                ],
                default_port: Some(8080),
                url: Some(String::from("http://127.0.0.1:8080")),
                working_dir: working_dir.clone(),
            });
        }
    } else if composer_raw.is_some() || project_dir.join("index.php").is_file() {
        // 3. Generic PHP
        let (label, args) = if project_dir.join("public").join("index.php").is_file() {
            (
                String::from("PHP Built-in Server (-t public)"),
                vec![
                    String::from("-S"),
                    String::from("127.0.0.1:8000"),
                    String::from("-t"),
                    String::from("public"),
                ],
            )
        } else if project_dir.join("web").join("index.php").is_file() {
            (
                String::from("PHP Built-in Server (-t web)"),
                vec![
                    String::from("-S"),
                    String::from("127.0.0.1:8000"),
                    String::from("-t"),
                    String::from("web"),
                ],
            )
        } else {
            (
                String::from("PHP Built-in Server"),
                vec![String::from("-S"), String::from("127.0.0.1:8000")],
            )
        };
        presets.push(LocalhostPreset {
            label,
            framework: String::from("PHP"),
            program: String::from("php"),
            args,
            default_port: Some(8000),
            url: Some(String::from("http://127.0.0.1:8000")),
            working_dir: working_dir.clone(),
        });
    }

    // 4. Node / JavaScript / TypeScript (`package.json`)
    if let Ok(pkg_raw) = fs::read_to_string(project_dir.join("package.json"))
        && let Ok(pkg_val) = serde_json::from_str::<serde_json::Value>(&pkg_raw)
        && let Some(scripts) = pkg_val.get("scripts").and_then(|s| s.as_object())
    {
        let pm = detect_node_package_manager(project_dir);
        let deps_lower = pkg_raw.to_ascii_lowercase();
        let guess_port = if deps_lower.contains("\"vite\"") || deps_lower.contains("\"svelte\"") {
            5173
        } else if deps_lower.contains("\"astro\"") {
            4321
        } else {
            3000
        };
        for script_name in ["dev", "start", "serve", "preview"] {
            if scripts.contains_key(script_name) {
                let args = if pm == "npm" && script_name != "start" {
                    vec![String::from("run"), String::from(script_name)]
                } else if pm == "npm" {
                    vec![String::from("start")]
                } else {
                    vec![String::from(script_name)]
                };
                presets.push(LocalhostPreset {
                    label: format!("{pm} {script_name}"),
                    framework: String::from("Node"),
                    program: pm.to_string(),
                    args,
                    default_port: Some(guess_port),
                    url: Some(format!("http://localhost:{guess_port}")),
                    working_dir: working_dir.clone(),
                });
            }
        }
    }

    // 5. Python (Django / FastAPI / Flask / http.server, auto-preferring .venv)
    let py_bin = detect_python_binary(project_dir);
    if project_dir.join("manage.py").is_file() {
        presets.push(LocalhostPreset {
            label: String::from("Django Runserver"),
            framework: String::from("Python"),
            program: py_bin.clone(),
            args: vec![
                String::from("manage.py"),
                String::from("runserver"),
                String::from("127.0.0.1:8000"),
            ],
            default_port: Some(8000),
            url: Some(String::from("http://127.0.0.1:8000")),
            working_dir: working_dir.clone(),
        });
    } else if project_dir.join("pyproject.toml").is_file()
        || project_dir.join("requirements.txt").is_file()
    {
        let py_deps = fs::read_to_string(project_dir.join("pyproject.toml"))
            .or_else(|_| fs::read_to_string(project_dir.join("requirements.txt")))
            .unwrap_or_default()
            .to_ascii_lowercase();
        if py_deps.contains("fastapi") || py_deps.contains("uvicorn") {
            let target = if project_dir.join("app").join("main.py").is_file() {
                "app.main:app"
            } else {
                "main:app"
            };
            presets.push(LocalhostPreset {
                label: format!("Uvicorn ({target})"),
                framework: String::from("Python"),
                program: py_bin.clone(),
                args: vec![
                    String::from("-m"),
                    String::from("uvicorn"),
                    String::from(target),
                    String::from("--reload"),
                    String::from("--port"),
                    String::from("8000"),
                ],
                default_port: Some(8000),
                url: Some(String::from("http://127.0.0.1:8000")),
                working_dir: working_dir.clone(),
            });
        } else if py_deps.contains("flask") {
            presets.push(LocalhostPreset {
                label: String::from("Flask Dev Server"),
                framework: String::from("Python"),
                program: py_bin.clone(),
                args: vec![
                    String::from("-m"),
                    String::from("flask"),
                    String::from("run"),
                    String::from("--debug"),
                    String::from("--port"),
                    String::from("5000"),
                ],
                default_port: Some(5000),
                url: Some(String::from("http://127.0.0.1:5000")),
                working_dir: working_dir.clone(),
            });
        }
    }

    // 6. Rust (`Trunk.toml` or `Cargo.toml`)
    if project_dir.join("Trunk.toml").is_file() {
        presets.push(LocalhostPreset {
            label: String::from("Trunk Serve (WASM)"),
            framework: String::from("Rust"),
            program: String::from("trunk"),
            args: vec![String::from("serve")],
            default_port: Some(8080),
            url: Some(String::from("http://127.0.0.1:8080")),
            working_dir: working_dir.clone(),
        });
    } else if project_dir.join("Cargo.toml").is_file() {
        presets.push(LocalhostPreset {
            label: String::from("Cargo Run"),
            framework: String::from("Rust"),
            program: String::from("cargo"),
            args: vec![String::from("run")],
            default_port: None,
            url: None,
            working_dir: working_dir.clone(),
        });
    }

    // 7. Go / Flutter
    if project_dir.join("go.mod").is_file() {
        presets.push(LocalhostPreset {
            label: String::from("Go Run"),
            framework: String::from("Go"),
            program: String::from("go"),
            args: vec![String::from("run"), String::from(".")],
            default_port: Some(8080),
            url: Some(String::from("http://127.0.0.1:8080")),
            working_dir: working_dir.clone(),
        });
    }
    if project_dir.join("pubspec.yaml").is_file() {
        presets.push(LocalhostPreset {
            label: String::from("Flutter Web Server"),
            framework: String::from("Flutter"),
            program: String::from("flutter"),
            args: vec![
                String::from("run"),
                String::from("-d"),
                String::from("web-server"),
                String::from("--web-port"),
                String::from("8080"),
            ],
            default_port: Some(8080),
            url: Some(String::from("http://127.0.0.1:8080")),
            working_dir: working_dir.clone(),
        });
    }

    // 8. Podman / Docker Compose
    if project_dir.join("compose.yaml").is_file()
        || project_dir.join("docker-compose.yml").is_file()
    {
        let (label, program) = if !crate::status::command_exists("podman")
            && crate::status::command_exists("docker")
        {
            ("Docker Compose Up", "docker")
        } else {
            ("Podman Compose Up", "podman")
        };
        presets.push(LocalhostPreset {
            label: String::from(label),
            framework: String::from("Container"),
            program: String::from(program),
            args: vec![String::from("compose"), String::from("up")],
            default_port: None,
            url: None,
            working_dir: working_dir.clone(),
        });
    }

    // 9. Task runners (`justfile` / `Makefile` with `dev:` target)
    if let Ok(just_raw) = fs::read_to_string(project_dir.join("justfile"))
        && just_raw.lines().any(|l| l.starts_with("dev:"))
    {
        presets.push(LocalhostPreset {
            label: String::from("just dev"),
            framework: String::from("Task"),
            program: String::from("just"),
            args: vec![String::from("dev")],
            default_port: None,
            url: None,
            working_dir: working_dir.clone(),
        });
    }
    if let Ok(mk_raw) = fs::read_to_string(project_dir.join("Makefile"))
        && mk_raw.lines().any(|l| l.starts_with("dev:"))
    {
        presets.push(LocalhostPreset {
            label: String::from("make dev"),
            framework: String::from("Task"),
            program: String::from("make"),
            args: vec![String::from("dev")],
            default_port: None,
            url: None,
            working_dir: working_dir.clone(),
        });
    }

    // 10. Static fallback (`index.html`)
    if allow_static_fallback && presets.is_empty() && project_dir.join("index.html").is_file() {
        presets.push(LocalhostPreset {
            label: String::from("Static HTTP Server"),
            framework: String::from("Web"),
            program: py_bin,
            args: vec![
                String::from("-m"),
                String::from("http.server"),
                String::from("8080"),
                String::from("--bind"),
                String::from("127.0.0.1"),
            ],
            default_port: Some(8080),
            url: Some(String::from("http://127.0.0.1:8080")),
            working_dir,
        });
    }

    presets
}

fn detect_node_package_manager(project_dir: &Path) -> &'static str {
    if project_dir.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else if project_dir.join("yarn.lock").is_file() {
        "yarn"
    } else if project_dir.join("bun.lockb").is_file() || project_dir.join("bun.lock").is_file() {
        "bun"
    } else {
        "npm"
    }
}

fn detect_python_binary(project_dir: &Path) -> String {
    for rel in [".venv/bin/python", "venv/bin/python"] {
        let candidate = project_dir.join(rel);
        if candidate.is_file() {
            return rel.to_string();
        }
    }
    String::from("python3")
}

fn infer_port_from_shell_script(script: &str) -> Option<u16> {
    for line in script.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        // Match common patterns like `PORT="${1:-8080}"` or `--port 8000` or `127.0.0.1:8080`.
        if let Some((_, rhs)) = trimmed.split_once(":-")
            && let Some(digits) = rhs.split(|c: char| !c.is_ascii_digit()).next()
            && let Ok(port) = digits.parse::<u16>()
            && port >= 80
        {
            return Some(port);
        }
        if let Some((_, rhs)) = trimmed.split_once("PORT=")
            && let Some(digits) = rhs
                .trim_matches(|c: char| c == '"' || c == '\'')
                .split(|c: char| !c.is_ascii_digit())
                .next()
            && let Ok(port) = digits.parse::<u16>()
            && port >= 80
        {
            return Some(port);
        }
        for tok in trimmed.split_whitespace() {
            if let Some((_, right)) = tok.trim_matches('"').rsplit_once(':')
                && let Ok(port) = right.parse::<u16>()
                && port >= 80
            {
                return Some(port);
            }
        }
    }
    None
}

/// Live managed localhost process started from Cremlyn with process-group termination and log ring.
pub struct ManagedDevServer {
    /// Human label for display.
    pub label: String,
    /// Full rendered command line.
    pub command_line: String,
    /// Optional expected HTTP URL.
    pub url: Option<String>,
    /// Optional port hint.
    pub port: Option<u16>,
    /// Process ID (`== PGID` via `process_group(0)`).
    pub pid: u32,
    child: Child,
    logs: Arc<Mutex<VecDeque<String>>>,
    exited_note: Option<String>,
}

impl ManagedDevServer {
    /// Launch a localhost server in `project_dir` in its own Unix process group.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Io`] or [`CremlynError::System`] if spawning fails.
    pub fn spawn(
        project_dir: &Path,
        label: String,
        program: &str,
        args: &[String],
        port: Option<u16>,
        url: Option<String>,
    ) -> Result<Self, CremlynError> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(project_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);

        let mut child = cmd
            .spawn()
            .map_err(|err| CremlynError::System(format!("failed to launch `{program}`: {err}")))?;
        let pid = child.id();
        let command_line = LocalhostPreset {
            label: label.clone(),
            framework: String::new(),
            program: program.to_string(),
            args: args.to_vec(),
            default_port: port,
            url: url.clone(),
            working_dir: None,
        }
        .command_display();

        let logs = Arc::new(Mutex::new(VecDeque::with_capacity(DEV_LOG_CAP)));
        if let Some(stdout) = child.stdout.take() {
            spawn_log_reader(stdout, "", Arc::clone(&logs));
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_log_reader(stderr, "[stderr] ", Arc::clone(&logs));
        }

        Ok(Self {
            label,
            command_line,
            url,
            port,
            pid,
            child,
            logs,
            exited_note: None,
        })
    }

    /// Poll whether the child process has exited without blocking.
    ///
    /// Returns `Some(exit_summary)` if the process finished on this or an earlier poll.
    pub fn poll_exit(&mut self) -> Option<&str> {
        if self.exited_note.is_some() {
            return self.exited_note.as_deref();
        }
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.exited_note = Some(format!("exited ({status})"));
                self.exited_note.as_deref()
            }
            Ok(None) => None,
            Err(err) => {
                self.exited_note = Some(format!("wait error: {err}"));
                self.exited_note.as_deref()
            }
        }
    }

    /// Whether the localhost server is still alive.
    pub fn is_running(&mut self) -> bool {
        self.poll_exit().is_none()
    }

    /// Return a snapshot of recent `stdout`/`stderr` lines.
    #[must_use]
    pub fn recent_logs(&self) -> Vec<String> {
        self.logs
            .lock()
            .map(|guard| guard.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Gracefully terminate the entire spawned process group (`SIGTERM` then wait).
    pub fn stop(&mut self) {
        if self.exited_note.is_some() {
            return;
        }
        let pgid_arg = format!("-{}", self.pid);
        let _ = Command::new("kill")
            .args(["-TERM", "--", &pgid_arg])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        for _ in 0..8 {
            if let Ok(Some(status)) = self.child.try_wait() {
                self.exited_note = Some(format!("stopped ({status})"));
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = Command::new("kill")
            .args(["-KILL", "--", &pgid_arg])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.exited_note = Some(String::from("stopped"));
    }
}

impl Drop for ManagedDevServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_log_reader<R: std::io::Read + Send + 'static>(
    reader: R,
    prefix: &'static str,
    logs: Arc<Mutex<VecDeque<String>>>,
) {
    thread::spawn(move || {
        let mut buf = BufReader::new(reader);
        let mut line = String::new();
        while buf.read_line(&mut line).unwrap_or(0) > 0 {
            let clean = line.trim_end_matches(&['\r', '\n'][..]).to_string();
            if let Ok(mut guard) = logs.lock() {
                if guard.len() == DEV_LOG_CAP {
                    guard.pop_front();
                }
                if prefix.is_empty() {
                    guard.push_back(clean);
                } else {
                    guard.push_back(format!("{prefix}{clean}"));
                }
            }
            line.clear();
        }
    });
}

/// Open a local URL in the desktop default browser (`xdg-open`, non-blocking).
///
/// # Errors
///
/// Returns [`CremlynError::System`] if the URL is not `http://`/`https://` or `xdg-open` fails.
pub fn open_url_in_browser(url: &str) -> Result<(), CremlynError> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(CremlynError::System(format!(
            "refusing to open non-HTTP URL: {url}"
        )));
    }
    Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| CremlynError::System(format!("failed to launch browser (`xdg-open`): {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_project(tag: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = env::temp_dir().join(format!("cremlyn-localhost-{tag}-{nanos}"));
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn detects_laravel_and_octane_presets() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_project("laravel")?;
        fs::write(dir.join("artisan"), "#!/usr/bin/env php\n")?;
        fs::write(
            dir.join("composer.json"),
            r#"{"require":{"laravel/framework":"^11.0","laravel/octane":"^2.0"}}"#,
        )?;
        fs::write(
            dir.join("package.json"),
            r#"{"scripts":{"dev":"vite"},"devDependencies":{"vite":"^5.0"}}"#,
        )?;

        let presets = detect_localhost_presets(&dir);
        assert!(presets.iter().any(|p| {
            p.framework == "Laravel"
                && p.program == "php"
                && p.args == vec!["artisan", "serve", "--host=127.0.0.1", "--port=8000"]
        }));
        assert!(presets.iter().any(|p| p.label == "Laravel Octane"));
        assert!(
            presets
                .iter()
                .any(|p| p.framework == "Node" && p.default_port == Some(5173))
        );

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn detects_yii2_basic_yii2_advanced_and_yii3_presets() -> Result<(), Box<dyn std::error::Error>>
    {
        // Yii2 basic
        let basic = temp_project("yii2-basic")?;
        fs::write(basic.join("yii"), "#!/usr/bin/env php\n")?;
        fs::write(
            basic.join("composer.json"),
            r#"{"require":{"yiisoft/yii2":"~2.0.50"}}"#,
        )?;
        let basic_presets = detect_localhost_presets(&basic);
        assert_eq!(basic_presets[0].framework, "Yii");
        assert_eq!(basic_presets[0].program, "php");
        assert_eq!(
            basic_presets[0].args,
            vec!["yii", "serve", "127.0.0.1:8080"]
        );
        let _ = fs::remove_dir_all(&basic);

        // Yii2 advanced (frontend/web + backend/web + environments/ + run-local.sh)
        let adv = temp_project("yii2-adv")?;
        fs::write(adv.join("yii"), "#!/usr/bin/env php\n")?;
        fs::write(
            adv.join("run-local.sh"),
            "#!/bin/bash\nPORT=\"${1:-8080}\"\nexec php -S 0.0.0.0:$PORT -t backend/web\n",
        )?;
        fs::create_dir_all(adv.join("frontend").join("web"))?;
        fs::create_dir_all(adv.join("backend").join("web"))?;
        fs::create_dir_all(adv.join("environments"))?;
        fs::write(
            adv.join("environments").join("index.php"),
            "<?php return [];\n",
        )?;
        let adv_presets = detect_localhost_presets(&adv);
        assert!(adv_presets.iter().any(|p| {
            p.framework == "Script"
                && p.program == "bash"
                && p.args == vec!["run-local.sh"]
                && p.default_port == Some(8080)
        }));
        assert!(
            !adv_presets
                .iter()
                .any(|p| p.label.contains("(environments)")),
            "Yii2 environments/ template dir must never be offered as a PHP HTTP server"
        );
        assert!(adv_presets.iter().any(|p| {
            p.label == "Yii2 Advanced Frontend"
                && p.args.contains(&String::from("--docroot=frontend/web"))
        }));
        assert!(adv_presets.iter().any(|p| {
            p.label == "Yii2 Advanced Backend"
                && p.args.contains(&String::from("--docroot=backend/web"))
                && p.default_port == Some(8081)
        }));
        let _ = fs::remove_dir_all(&adv);

        // Yii3 (`public/index.php` + `yiisoft/app` in composer.json without `yii` serve script)
        let yii3 = temp_project("yii3")?;
        fs::create_dir_all(yii3.join("public"))?;
        fs::write(yii3.join("public").join("index.php"), "<?php\n")?;
        fs::write(
            yii3.join("composer.json"),
            r#"{"name":"yiisoft/app","require":{"yiisoft/yii-runner-http":"^2.0"}}"#,
        )?;
        let yii3_presets = detect_localhost_presets(&yii3);
        assert!(yii3_presets.iter().any(|p| {
            p.framework == "Yii" && p.args == vec!["-S", "127.0.0.1:8080", "-t", "public"]
        }));
        let _ = fs::remove_dir_all(&yii3);
        Ok(())
    }

    #[test]
    fn parse_tokens_and_profile_roundtrip_work() -> Result<(), Box<dyn std::error::Error>> {
        let (prog, args) =
            parse_command_tokens("php yii serve --docroot=\"frontend/web\" 127.0.0.1:8080")?;
        assert_eq!(prog, "php");
        assert_eq!(
            args,
            vec!["yii", "serve", "--docroot=frontend/web", "127.0.0.1:8080"]
        );
        assert_eq!(infer_port_from_args(&args), Some(8080));
        assert!(parse_command_tokens("php artisan serve && echo hi").is_err());

        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let cfg = env::temp_dir().join(format!("cremlyn-lh-cfg-{nanos}.json"));
        let proj = temp_project("saved")?;
        save_localhost_profile_to(
            &cfg,
            &proj,
            &SavedLocalhostProfile {
                label: String::from("Laravel Custom"),
                program: String::from("php"),
                args: vec![
                    String::from("artisan"),
                    String::from("serve"),
                    String::from("--port=8099"),
                ],
                port: Some(8099),
                working_dir: None,
            },
        )?;
        let loaded = load_localhost_profiles_from(&cfg);
        let canonical = fs::canonicalize(&proj)?;
        let saved = loaded
            .get(&canonical)
            .ok_or("saved profile should reload")?;
        assert_eq!(saved.to_preset().default_port, Some(8099));

        let _ = fs::remove_file(&cfg);
        let _ = fs::remove_dir_all(&proj);
        Ok(())
    }

    #[test]
    fn detects_cpanel_mirror_with_public_html_router_and_nested_yii2()
    -> Result<(), Box<dyn std::error::Error>> {
        let mirror = temp_project("cpanel-hwp")?;
        fs::create_dir_all(mirror.join(".cpanel"))?;
        fs::create_dir_all(mirror.join("public_html"))?;
        fs::write(mirror.join("public_html/index.php"), "<?php\n")?;
        let app_dir = mirror.join("hwp");
        fs::create_dir_all(app_dir.join("frontend/web"))?;
        fs::create_dir_all(app_dir.join("backend/web"))?;
        fs::write(app_dir.join("yii"), "#!/usr/bin/env php\n")?;
        fs::write(app_dir.join("router.php"), "<?php\n")?;
        fs::write(
            app_dir.join("composer.json"),
            r#"{"require":{"yiisoft/yii2":"~2.0.50"}}"#,
        )?;

        let presets = detect_localhost_presets(&mirror);
        assert!(presets.iter().any(|p| {
            p.framework == "cPanel"
                && p.working_dir.is_none()
                && p.args
                    == vec![
                        "-S",
                        "127.0.0.1:8080",
                        "-t",
                        "public_html",
                        "hwp/router.php",
                    ]
        }));
        assert!(presets.iter().any(|p| {
            p.framework == "Yii"
                && p.label == "Yii2 Advanced Frontend (hwp)"
                && p.working_dir.as_deref() == Some(app_dir.as_path())
        }));

        let _ = fs::remove_dir_all(&mirror);
        Ok(())
    }
}
