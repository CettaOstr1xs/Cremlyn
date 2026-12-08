//! Personal development workspace scanner (`cremlyn env` & TUI Projects tab).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::bloat::default_bloat_root;
use crate::error::CremlynError;
use crate::status::ListeningPort;

/// Detected metadata for a single local project directory.
#[derive(Debug, Clone, Serialize)]
pub struct ProjectInfo {
    /// Directory name of the project.
    pub name: String,
    /// Canonical path to the project root.
    pub path: PathBuf,
    /// Detected language / runtime stacks (e.g., `Rust`, `Node`, `Python`, `Flutter`).
    pub stacks: Vec<String>,
    /// Current git branch (or detached HEAD short marker) when inside a git repository.
    pub git_branch: Option<String>,
    /// Count of modified/untracked files reported by `git status --porcelain`.
    pub git_dirty_count: usize,
    /// Active listening TCP/UDP ports owned by processes whose `cwd` is inside this project.
    pub active_ports: Vec<u16>,
    /// Immediate regenerable build/cache directory names present in this project.
    pub artifact_dirs: Vec<String>,
}

/// Read-only workspace scan result produced by [`scan_projects`] or [`scan_workspaces`].
#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceScan {
    /// Primary canonical root directory that was scanned.
    pub root: PathBuf,
    /// All canonical workspace roots included in this scan.
    pub roots: Vec<PathBuf>,
    /// Detected projects sorted by active ports, git dirtiness, then name.
    pub projects: Vec<ProjectInfo>,
}

/// Resolve the default workspace root (`~/Personal.Projects`, `~/Projects`, or current directory).
pub fn default_workspace_root() -> PathBuf {
    default_bloat_root()
}

/// Resolve the XDG config path storing user-selected workspace folders (`~/.config/cremlyn/workspaces.txt`).
pub fn default_workspaces_config_path() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("cremlyn").join("workspaces.txt");
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("cremlyn")
            .join("workspaces.txt");
    }
    PathBuf::from("workspaces.txt")
}

/// Expand a leading `~` or `~/` using `$HOME`.
pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(home) = env::var_os("HOME") {
        if trimmed == "~" {
            return PathBuf::from(home);
        }
        if let Some(rest) = trimmed.strip_prefix("~/") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// Load persisted workspace roots from `~/.config/cremlyn/workspaces.txt`, falling back to
/// [`default_workspace_root`] when none are configured yet.
pub fn load_workspace_roots() -> Vec<PathBuf> {
    load_workspace_roots_from(&default_workspaces_config_path())
}

/// Load persisted workspace roots from an explicit config file path.
pub fn load_workspace_roots_from(config_path: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(content) = fs::read_to_string(config_path) {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let expanded = expand_tilde(trimmed);
            let canonical = fs::canonicalize(&expanded).unwrap_or(expanded);
            if canonical.is_dir() && seen.insert(canonical.clone()) {
                roots.push(canonical);
            }
        }
    }

    if roots.is_empty() {
        let fallback = default_workspace_root();
        let canonical = fs::canonicalize(&fallback).unwrap_or(fallback);
        roots.push(canonical);
    }
    roots
}

/// Persist user-selected workspace roots to `~/.config/cremlyn/workspaces.txt`.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] if the config directory or file cannot be written.
pub fn save_workspace_roots(roots: &[PathBuf]) -> Result<(), CremlynError> {
    save_workspace_roots_to(&default_workspaces_config_path(), roots)
}

/// Persist workspace roots to an explicit config file path.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] if the parent directory or file cannot be written.
pub fn save_workspace_roots_to(config_path: &Path, roots: &[PathBuf]) -> Result<(), CremlynError> {
    if let Some(parent) = config_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let mut seen = HashSet::new();
    let mut out = String::from("# Cremlyn watched project folders (one path per line)\n");
    for root in roots {
        let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if seen.insert(canonical.clone()) {
            out.push_str(&canonical.display().to_string());
            out.push('\n');
        }
    }
    fs::write(config_path, out)?;
    Ok(())
}

/// List immediate non-hidden subdirectories of `dir`, sorted alphabetically (for folder browsing).
pub fn list_subdirectories(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        dirs.push(entry.path());
    }
    dirs.sort_by(|a, b| {
        a.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
            .cmp(
                &b.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase(),
            )
    });
    dirs
}

/// Scan multiple user-selected workspace roots (supporting both container directories and
/// standalone project folders) and return a deduplicated, sorted [`WorkspaceScan`].
pub fn scan_workspaces(roots: &[PathBuf], listening_ports: &[ListeningPort]) -> WorkspaceScan {
    let port_cwds = collect_port_cwds(listening_ports);
    let mut canonical_roots = Vec::new();
    let mut seen_roots = HashSet::new();
    let mut seen_projects = HashSet::new();
    let mut projects = Vec::new();

    for root in roots {
        let Ok(canonical_root) = fs::canonicalize(root) else {
            continue;
        };
        if !canonical_root.is_dir() || !seen_roots.insert(canonical_root.clone()) {
            continue;
        }
        canonical_roots.push(canonical_root.clone());

        // If the selected folder itself is a standalone project (has .git or stack markers),
        // include it directly instead of treating its internal src/ folders as separate projects.
        if is_standalone_project(&canonical_root) {
            if seen_projects.insert(canonical_root.clone()) {
                projects.push(inspect_project_dir(&canonical_root, &port_cwds));
            }
            continue;
        }

        let Ok(entries) = fs::read_dir(&canonical_root) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if seen_projects.insert(path.clone()) {
                projects.push(inspect_project_dir(&path, &port_cwds));
            }
        }
    }

    sort_projects(&mut projects);

    let primary_root = canonical_roots
        .first()
        .cloned()
        .unwrap_or_else(default_workspace_root);
    WorkspaceScan {
        root: primary_root,
        roots: canonical_roots,
        projects,
    }
}

/// Scan immediate subdirectories of `root` for local dev projects, git status, active ports, and
/// build artifact markers.
///
/// Never follows symlinks and runs without elevated privileges.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] or [`CremlynError::System`] if `root` does not exist or is not
/// a directory.
pub fn scan_projects(
    root: &Path,
    listening_ports: &[ListeningPort],
) -> Result<WorkspaceScan, CremlynError> {
    let canonical_root = fs::canonicalize(root)?;
    if !canonical_root.is_dir() {
        return Err(CremlynError::System(format!(
            "workspace root is not a directory: {}",
            canonical_root.display()
        )));
    }

    let port_cwds = collect_port_cwds(listening_ports);
    let mut projects = Vec::new();

    if is_standalone_project(&canonical_root) {
        projects.push(inspect_project_dir(&canonical_root, &port_cwds));
    } else {
        for entry in fs::read_dir(&canonical_root)? {
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() || !file_type.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            projects.push(inspect_project_dir(&entry.path(), &port_cwds));
        }
    }

    sort_projects(&mut projects);

    Ok(WorkspaceScan {
        root: canonical_root.clone(),
        roots: vec![canonical_root],
        projects,
    })
}

fn is_standalone_project(dir: &Path) -> bool {
    dir.join(".git").exists() || !detect_stacks(dir).is_empty()
}

fn inspect_project_dir(path: &Path, port_cwds: &[(PathBuf, u16)]) -> ProjectInfo {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let stacks = detect_stacks(path);
    let (git_branch, git_dirty_count) = detect_git_status(path);
    let artifact_dirs = detect_artifact_dirs(path);
    let active_ports = match_active_ports(path, port_cwds);

    ProjectInfo {
        name,
        path: path.to_path_buf(),
        stacks,
        git_branch,
        git_dirty_count,
        active_ports,
        artifact_dirs,
    }
}

fn sort_projects(projects: &mut [ProjectInfo]) {
    projects.sort_by(|a, b| {
        a.active_ports
            .is_empty()
            .cmp(&b.active_ports.is_empty())
            .then_with(|| (b.git_dirty_count > 0).cmp(&(a.git_dirty_count > 0)))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

fn collect_port_cwds(listening_ports: &[ListeningPort]) -> Vec<(PathBuf, u16)> {
    let mut pid_cwd_cache: HashMap<u32, Option<PathBuf>> = HashMap::new();
    let mut pairs = Vec::new();

    for lp in listening_ports {
        let Some(pid) = lp.pid else {
            continue;
        };
        let cwd = pid_cwd_cache
            .entry(pid)
            .or_insert_with(|| fs::read_link(format!("/proc/{pid}/cwd")).ok());
        if let Some(dir) = cwd {
            pairs.push((dir.clone(), lp.port));
        }
    }

    pairs
}

fn match_active_ports(project_path: &Path, port_cwds: &[(PathBuf, u16)]) -> Vec<u16> {
    let mut matched = BTreeSet::new();
    for (cwd, port) in port_cwds {
        if cwd.starts_with(project_path) {
            matched.insert(*port);
        }
    }
    matched.into_iter().collect()
}

pub(crate) fn is_non_app_mirror_dir(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "etc"
                | "logs"
                | "mail"
                | "ssl"
                | "tmp"
                | "public_ftp"
                | "public_html"
                | "htdocs"
                | "cgi-bin"
                | "vendor"
                | "node_modules"
                | ".venv"
                | "venv"
                | "target"
                | "dist"
                | "build"
                | "docs"
                | "assets"
                | "images"
                | "css"
                | "js"
                | "fonts"
                | "videos"
                | "sections"
                | "scratch"
                | "skills"
                | "environments"
                | "common"
                | "console"
                | "runtime"
                | "storage"
                | "bootstrap"
                | "config"
                | "database"
                | "resources"
                | "routes"
                | "migrations"
                | "fixtures"
                | "tests"
                | "vagrant"
                | "docker"
                | "session"
                | "report"
                | "Report"
                | "__pycache__"
        )
}

fn detect_stacks(dir: &Path) -> Vec<String> {
    let mut stacks = detect_stacks_direct(dir);
    let is_hosting_mirror = dir.join(".cpanel").is_dir()
        || dir.join("public_html").is_dir()
        || dir.join("htdocs").is_dir();
    if is_hosting_mirror {
        if let Ok(entries) = fs::read_dir(dir) {
            let mut subdirs: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let path = e.path();
                    (!is_non_app_mirror_dir(&name) && path.is_dir()).then_some(path)
                })
                .collect();
            subdirs.sort();
            for sub in subdirs.into_iter().take(24) {
                for stack in detect_stacks_direct(&sub) {
                    if !stacks.contains(&stack) {
                        stacks.push(stack);
                    }
                }
            }
        }
        if stacks.is_empty()
            && (dir.join("public_html/index.html").is_file()
                || dir.join("htdocs/index.html").is_file())
        {
            stacks.push(String::from("Web"));
        }
    }
    stacks
}

fn detect_stacks_direct(dir: &Path) -> Vec<String> {
    let mut stacks = Vec::new();
    if dir.join("Cargo.toml").is_file() {
        stacks.push(String::from("Rust"));
    }
    if dir.join("package.json").is_file() {
        stacks.push(String::from("Node"));
    }
    if dir.join("pyproject.toml").is_file()
        || dir.join("requirements.txt").is_file()
        || dir.join("setup.py").is_file()
        || dir.join(".venv").is_dir()
    {
        stacks.push(String::from("Python"));
    }
    if dir.join("pubspec.yaml").is_file() {
        stacks.push(String::from("Flutter"));
    }
    if dir.join("go.mod").is_file() {
        stacks.push(String::from("Go"));
    }
    if dir.join("build.gradle").is_file()
        || dir.join("build.gradle.kts").is_file()
        || dir.join("pom.xml").is_file()
    {
        stacks.push(String::from("Java"));
    }
    if dir.join("artisan").is_file() {
        stacks.push(String::from("Laravel"));
    }
    if is_yii_project(dir) {
        stacks.push(String::from("Yii"));
    }
    if dir.join("composer.json").is_file()
        || dir.join("index.php").is_file()
        || dir.join("artisan").is_file()
        || dir.join("yii").is_file()
        || dir.join("public_html/index.php").is_file()
        || dir.join("htdocs/index.php").is_file()
    {
        stacks.push(String::from("PHP"));
    }
    if dir.join("Gemfile").is_file() {
        stacks.push(String::from("Ruby"));
    }
    if dir.join("CMakeLists.txt").is_file() {
        stacks.push(String::from("C/C++"));
    }
    if stacks.is_empty() && dir.join("index.html").is_file() {
        stacks.push(String::from("Web"));
    }
    if dir.join("Containerfile").is_file()
        || dir.join("Dockerfile").is_file()
        || dir.join("compose.yaml").is_file()
        || dir.join("docker-compose.yml").is_file()
    {
        stacks.push(String::from("Container"));
    }
    stacks
}

fn is_yii_project(dir: &Path) -> bool {
    if dir.join("yii").is_file() {
        return true;
    }
    let Ok(raw) = fs::read_to_string(dir.join("composer.json")) else {
        return false;
    };
    let lower = raw.to_ascii_lowercase();
    lower.contains("yiisoft/yii2") || lower.contains("yiisoft/yii") || lower.contains("yiisoft/app")
}

fn detect_artifact_dirs(dir: &Path) -> Vec<String> {
    const CANDIDATES: &[&str] = &[
        "target",
        "node_modules",
        ".venv",
        "venv",
        "build",
        ".next",
        ".nuxt",
        ".gradle",
        "__pycache__",
    ];
    CANDIDATES
        .iter()
        .filter(|name| dir.join(name).is_dir())
        .map(|name| (*name).to_string())
        .collect()
}

fn detect_git_status(dir: &Path) -> (Option<String>, usize) {
    if !dir.join(".git").exists() {
        return (None, 0);
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain=v1", "-b"])
        .output();

    match output {
        Ok(out) if out.status.success() => {
            parse_git_porcelain(&String::from_utf8_lossy(&out.stdout))
        }
        _ => (Some(String::from("git")), 0),
    }
}

fn parse_git_porcelain(output: &str) -> (Option<String>, usize) {
    let mut branch = None;
    let mut dirty = 0usize;

    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("## ") {
            let trimmed = rest.trim();
            if let Some(unborn) = trimmed.strip_prefix("No commits yet on ") {
                branch = Some(unborn.trim().to_string());
            } else if trimmed.starts_with("HEAD (no branch)") {
                branch = Some(String::from("detached"));
            } else {
                let name = trimmed
                    .split("...")
                    .next()
                    .unwrap_or(trimmed)
                    .split_whitespace()
                    .next()
                    .unwrap_or(trimmed);
                if !name.is_empty() {
                    branch = Some(name.to_string());
                }
            }
        } else if !line.trim().is_empty() {
            dirty += 1;
        }
    }

    (branch, dirty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_root(tag: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "cremlyn-env-test-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn parses_git_porcelain_branch_and_dirty_count() {
        let sample = "## main...origin/main [ahead 1]\n M src/main.rs\n?? new_file.txt\n";
        let (branch, dirty) = parse_git_porcelain(sample);
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(dirty, 2);

        let unborn = "## No commits yet on feat/tui\n?? Cargo.toml\n";
        let (branch, dirty) = parse_git_porcelain(unborn);
        assert_eq!(branch.as_deref(), Some("feat/tui"));
        assert_eq!(dirty, 1);

        let detached = "## HEAD (no branch)\n";
        let (branch, dirty) = parse_git_porcelain(detached);
        assert_eq!(branch.as_deref(), Some("detached"));
        assert_eq!(dirty, 0);
    }

    #[test]
    fn scans_projects_stacks_artifacts_and_skips_hidden() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = make_temp_root("scan")?;

        let rust_app = root.join("cremlyn");
        fs::create_dir_all(rust_app.join("target"))?;
        fs::write(rust_app.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;

        let node_app = root.join("webapp");
        fs::create_dir_all(node_app.join("node_modules"))?;
        fs::write(node_app.join("package.json"), "{}")?;

        let hidden = root.join(".hidden");
        fs::create_dir_all(&hidden)?;

        let scan = scan_projects(&root, &[])?;
        assert_eq!(scan.projects.len(), 2);

        let rust_info = scan
            .projects
            .iter()
            .find(|p| p.name == "cremlyn")
            .ok_or("rust project missing")?;
        assert_eq!(rust_info.stacks, vec!["Rust"]);
        assert_eq!(rust_info.artifact_dirs, vec!["target"]);

        let node_info = scan
            .projects
            .iter()
            .find(|p| p.name == "webapp")
            .ok_or("node project missing")?;
        assert_eq!(node_info.stacks, vec!["Node"]);
        assert_eq!(node_info.artifact_dirs, vec!["node_modules"]);

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn saves_loads_and_scans_multiple_workspace_roots_including_standalone_project()
    -> Result<(), Box<dyn std::error::Error>> {
        let base = make_temp_root("multi")?;
        let container = base.join("container");
        let standalone = base.join("php-site");
        let cfg = base.join("workspaces.txt");

        fs::create_dir_all(container.join("api"))?;
        fs::write(container.join("api/go.mod"), "module demo\n")?;

        fs::create_dir_all(&standalone)?;
        fs::write(standalone.join("index.php"), "<?php echo 'hi';")?;

        save_workspace_roots_to(&cfg, &[container.clone(), standalone.clone()])?;
        let loaded = load_workspace_roots_from(&cfg);
        assert_eq!(loaded.len(), 2);

        let scan = scan_workspaces(&loaded, &[]);
        assert_eq!(scan.roots.len(), 2);
        assert_eq!(scan.projects.len(), 2);
        assert!(
            scan.projects
                .iter()
                .any(|p| p.name == "api" && p.stacks == vec!["Go"])
        );
        assert!(
            scan.projects
                .iter()
                .any(|p| p.name == "php-site" && p.stacks == vec!["PHP"])
        );

        let _ = fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn scans_cpanel_mirror_stacks_from_public_html_and_nested_app_dir()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = make_temp_root("cpanel")?;
        let mirror = root.join("hwp (cPanel)");
        fs::create_dir_all(mirror.join(".cpanel"))?;
        fs::create_dir_all(mirror.join("etc"))?;
        fs::create_dir_all(mirror.join("public_html"))?;
        fs::write(mirror.join("public_html/index.php"), "<?php\n")?;
        fs::create_dir_all(mirror.join("hwp"))?;
        fs::write(mirror.join("hwp/yii"), "#!/usr/bin/env php\n")?;
        fs::write(
            mirror.join("hwp/composer.json"),
            r#"{"require":{"yiisoft/yii2":"~2.0.50"}}"#,
        )?;

        let stacks = detect_stacks(&mirror);
        assert!(stacks.contains(&String::from("PHP")));
        assert!(stacks.contains(&String::from("Yii")));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }
}
