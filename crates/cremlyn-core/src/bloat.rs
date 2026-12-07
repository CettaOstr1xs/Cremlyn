//! Scanner and safe cleaner for regenerable local developer build artifacts.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::CremlynError;

/// Default minimum directory size (in MiB) included in `cremlyn bloat` reports.
pub const DEFAULT_MIN_BLOAT_MIB: u64 = 1;

/// Category of regenerable developer build or cache directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BloatKind {
    /// Rust Cargo build output (`target/` next to `Cargo.toml`).
    RustTarget,
    /// Node.js dependency tree (`node_modules/` next to `package.json`).
    NodeModules,
    /// Next.js / Nuxt build cache (`.next/` or `.nuxt/` next to `package.json`).
    JsFrameworkCache,
    /// Python virtual environment (`.venv/` or `venv/` containing `pyvenv.cfg`).
    PythonVenv,
    /// Python bytecode or linter/test caches (`__pycache__`, `.pytest_cache`, etc.).
    PythonCache,
    /// Flutter build output (`build/` next to `pubspec.yaml`).
    FlutterBuild,
    /// Gradle build or local cache (`build/` or `.gradle/` next to `build.gradle*`).
    GradleBuild,
}

impl BloatKind {
    /// Short human-readable label for terminal tables.
    pub fn label(self) -> &'static str {
        match self {
            Self::RustTarget => "Rust target",
            Self::NodeModules => "Node modules",
            Self::JsFrameworkCache => "JS cache",
            Self::PythonVenv => "Python venv",
            Self::PythonCache => "Python cache",
            Self::FlutterBuild => "Flutter build",
            Self::GradleBuild => "Gradle build",
        }
    }
}

/// Single detected regenerable artifact directory.
#[derive(Debug, Clone, Serialize)]
pub struct BloatEntry {
    /// Absolute path to the artifact directory.
    pub path: PathBuf,
    /// Parent project directory name for quick identification.
    pub project: String,
    /// Detected artifact category.
    pub kind: BloatKind,
    /// Total bytes occupied by regular files inside this directory.
    pub size_bytes: u64,
    /// Total regular file count inside this directory.
    pub file_count: usize,
}

/// Read-only scan report produced by [`scan_bloat`].
#[derive(Debug, Clone, Serialize)]
pub struct BloatScan {
    /// Canonicalized root directory that was scanned.
    pub root: PathBuf,
    /// Minimum size threshold in bytes applied during filtering.
    pub min_bytes: u64,
    /// Detected artifact directories ordered largest-first.
    pub entries: Vec<BloatEntry>,
    /// Sum of `size_bytes` across all reported entries.
    pub total_bytes: u64,
}

impl BloatScan {
    /// Return a narrowed scan keeping only entries whose paths are in `selected`.
    pub fn filter_paths(&self, selected: &HashSet<PathBuf>) -> Self {
        let entries: Vec<BloatEntry> = self
            .entries
            .iter()
            .filter(|e| selected.contains(&e.path))
            .cloned()
            .collect();
        let total_bytes = entries
            .iter()
            .fold(0u64, |acc, e| acc.saturating_add(e.size_bytes));
        Self {
            root: self.root.clone(),
            min_bytes: self.min_bytes,
            entries,
            total_bytes,
        }
    }
}

/// Result summary returned after removing bloat entries via [`clean_bloat`].
#[derive(Debug, Clone, Serialize)]
pub struct BloatCleanReport {
    /// Number of artifact directories successfully removed.
    pub removed_dirs: usize,
    /// Total bytes freed across removed directories.
    pub freed_bytes: u64,
    /// Non-fatal errors for any individual directories that could not be removed.
    pub errors: Vec<String>,
}

/// Resolve the default workspace root to scan when the user omits an explicit path.
pub fn default_bloat_root() -> PathBuf {
    if let Some(home) = env::var_os("HOME") {
        let home_path = PathBuf::from(home);
        for candidate in ["Personal.Projects", "Projects", "projects"] {
            let dir = home_path.join(candidate);
            if dir.is_dir() {
                return dir;
            }
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Recursively scan `root` for regenerable developer artifact directories at least `min_bytes` big.
///
/// Never follows symlinks and skips `.git` directories.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] or [`CremlynError::System`] if `root` does not exist or is not
/// a directory.
pub fn scan_bloat(root: &Path, min_bytes: u64) -> Result<BloatScan, CremlynError> {
    let canonical_root = fs::canonicalize(root)?;
    if !canonical_root.is_dir() {
        return Err(CremlynError::System(format!(
            "scan target is not a directory: {}",
            canonical_root.display()
        )));
    }

    let mut entries = Vec::new();
    let mut stack = vec![canonical_root.clone()];

    while let Some(dir) = stack.pop() {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };

        for item in read_dir.flatten() {
            let Ok(ft) = item.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }

            let name = item.file_name();
            if name == ".git" {
                continue;
            }

            let path = item.path();
            if let Some(kind) = classify_bloat_dir(&path) {
                let (size_bytes, file_count) = measure_tree(&path);
                if size_bytes >= min_bytes {
                    let project = path
                        .parent()
                        .and_then(Path::file_name)
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| String::from("workspace"));
                    entries.push(BloatEntry {
                        path,
                        project,
                        kind,
                        size_bytes,
                        file_count,
                    });
                }
                // Do not descend into matched artifact trees (avoids double-counting nested deps).
                continue;
            }

            stack.push(path);
        }
    }

    entries.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.path.cmp(&b.path))
    });
    let total_bytes = entries
        .iter()
        .fold(0u64, |acc, e| acc.saturating_add(e.size_bytes));

    Ok(BloatScan {
        root: canonical_root,
        min_bytes,
        entries,
        total_bytes,
    })
}

/// Safely remove all artifact directories in `scan`, re-verifying every path before deletion.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] if `scan.root` can no longer be canonicalized.
pub fn clean_bloat(scan: &BloatScan) -> Result<BloatCleanReport, CremlynError> {
    let canonical_root = fs::canonicalize(&scan.root)?;
    let mut removed_dirs = 0usize;
    let mut freed_bytes = 0u64;
    let mut errors = Vec::new();

    for entry in &scan.entries {
        if !entry.path.starts_with(&canonical_root) || entry.path == canonical_root {
            errors.push(format!(
                "skipped path outside scan root: {}",
                entry.path.display()
            ));
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&entry.path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            errors.push(format!(
                "skipped non-directory or symlink: {}",
                entry.path.display()
            ));
            continue;
        }
        if classify_bloat_dir(&entry.path).is_none() {
            errors.push(format!(
                "skipped directory that no longer matches a build artifact: {}",
                entry.path.display()
            ));
            continue;
        }

        match fs::remove_dir_all(&entry.path) {
            Ok(()) => {
                removed_dirs += 1;
                freed_bytes = freed_bytes.saturating_add(entry.size_bytes);
            }
            Err(err) => {
                errors.push(format!("failed to remove {}: {err}", entry.path.display()));
            }
        }
    }

    Ok(BloatCleanReport {
        removed_dirs,
        freed_bytes,
        errors,
    })
}

fn classify_bloat_dir(dir: &Path) -> Option<BloatKind> {
    let name = dir.file_name()?.to_str()?;
    let parent = dir.parent()?;

    match name {
        "target" if parent.join("Cargo.toml").is_file() => Some(BloatKind::RustTarget),
        "node_modules" if parent.join("package.json").is_file() => Some(BloatKind::NodeModules),
        ".next" | ".nuxt" if parent.join("package.json").is_file() => {
            Some(BloatKind::JsFrameworkCache)
        }
        ".venv" | "venv" if dir.join("pyvenv.cfg").is_file() => Some(BloatKind::PythonVenv),
        "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache" => {
            Some(BloatKind::PythonCache)
        }
        ".gradle" if has_gradle_marker(parent) => Some(BloatKind::GradleBuild),
        "build" if parent.join("pubspec.yaml").is_file() => Some(BloatKind::FlutterBuild),
        "build" if has_gradle_marker(parent) => Some(BloatKind::GradleBuild),
        _ => None,
    }
}

fn has_gradle_marker(dir: &Path) -> bool {
    [
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
    ]
    .iter()
    .any(|marker| dir.join(marker).is_file())
}

fn measure_tree(dir: &Path) -> (u64, usize) {
    let mut total_bytes = 0u64;
    let mut file_count = 0usize;
    let mut stack = vec![dir.to_path_buf()];

    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                file_count += 1;
                if let Ok(meta) = entry.metadata() {
                    total_bytes = total_bytes.saturating_add(meta.len());
                }
            }
        }
    }

    (total_bytes, file_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_root(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        env::temp_dir().join(format!("cremlyn-{label}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn scan_and_clean_bloat_only_matches_marker_verified_artifacts()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = unique_temp_root("bloat");

        // 1. Valid Rust project
        let rust_proj = root.join("my-rust-app");
        fs::create_dir_all(rust_proj.join("target/debug"))?;
        fs::write(rust_proj.join("Cargo.toml"), "[package]\nname = \"a\"\n")?;
        fs::write(rust_proj.join("target/debug/bin"), [7u8; 4096])?;

        // 2. Non-Rust folder named `target` without Cargo.toml -> MUST BE IGNORED
        let decoy = root.join("notes/target");
        fs::create_dir_all(&decoy)?;
        fs::write(decoy.join("important.txt"), [9u8; 2048])?;

        // 3. Valid Node project
        let node_proj = root.join("web-app");
        fs::create_dir_all(node_proj.join("node_modules/pkg"))?;
        fs::write(node_proj.join("package.json"), "{}")?;
        fs::write(node_proj.join("node_modules/pkg/index.js"), [1u8; 2048])?;

        // 4. Valid Python venv
        let py_proj = root.join("py-tool");
        fs::create_dir_all(py_proj.join(".venv/lib"))?;
        fs::write(py_proj.join(".venv/pyvenv.cfg"), "home = /usr/bin\n")?;
        fs::write(py_proj.join(".venv/lib/mod.py"), [2u8; 1024])?;

        // 5. Valid Flutter build
        let fl_proj = root.join("mobile-app");
        fs::create_dir_all(fl_proj.join("build/linux"))?;
        fs::write(fl_proj.join("pubspec.yaml"), "name: app\n")?;
        fs::write(fl_proj.join("build/linux/out"), [3u8; 512])?;

        let scan = scan_bloat(&root, 0)?;
        assert_eq!(scan.entries.len(), 4);
        assert_eq!(scan.entries[0].kind, BloatKind::RustTarget);
        assert_eq!(scan.entries[0].project, "my-rust-app");
        assert_eq!(scan.entries[1].kind, BloatKind::NodeModules);
        assert_eq!(scan.entries[2].kind, BloatKind::PythonVenv);
        assert_eq!(scan.entries[3].kind, BloatKind::FlutterBuild);

        let only_rust: HashSet<PathBuf> = [rust_proj.join("target")].into_iter().collect();
        let narrowed = scan.filter_paths(&only_rust);
        assert_eq!(narrowed.entries.len(), 1);
        assert_eq!(narrowed.total_bytes, scan.entries[0].size_bytes);

        let cleaned = clean_bloat(&scan)?;
        assert_eq!(cleaned.removed_dirs, 4);
        assert!(cleaned.errors.is_empty());
        assert_eq!(cleaned.freed_bytes, scan.total_bytes);

        // Decoy and project source markers must remain intact!
        assert!(decoy.join("important.txt").is_file());
        assert!(rust_proj.join("Cargo.toml").is_file());
        assert!(node_proj.join("package.json").is_file());
        assert!(fl_proj.join("pubspec.yaml").is_file());
        assert!(!rust_proj.join("target").exists());

        fs::remove_dir_all(&root)?;
        Ok(())
    }
}
