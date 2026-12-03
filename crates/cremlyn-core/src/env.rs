//! Personal development workspace scanner (`cremlyn env` & TUI Projects tab).

use std::collections::{BTreeSet, HashMap};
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

/// Read-only workspace scan result produced by [`scan_projects`].
#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceScan {
    /// Canonical root directory that was scanned.
    pub root: PathBuf,
    /// Immediate project subdirectories sorted by active ports, git dirtiness, then name.
    pub projects: Vec<ProjectInfo>,
}

/// Resolve the default workspace root (`~/Personal.Projects`, `~/Projects`, or current directory).
pub fn default_workspace_root() -> PathBuf {
    default_bloat_root()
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

        let path = entry.path();
        let stacks = detect_stacks(&path);
        let (git_branch, git_dirty_count) = detect_git_status(&path);
        let artifact_dirs = detect_artifact_dirs(&path);
        let active_ports = match_active_ports(&path, &port_cwds);

        projects.push(ProjectInfo {
            name,
            path,
            stacks,
            git_branch,
            git_dirty_count,
            active_ports,
            artifact_dirs,
        });
    }

    projects.sort_by(|a, b| {
        a.active_ports
            .is_empty()
            .cmp(&b.active_ports.is_empty())
            .then_with(|| (b.git_dirty_count > 0).cmp(&(a.git_dirty_count > 0)))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(WorkspaceScan {
        root: canonical_root,
        projects,
    })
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

fn detect_stacks(dir: &Path) -> Vec<String> {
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
    if dir.join("CMakeLists.txt").is_file() {
        stacks.push(String::from("C/C++"));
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
}
