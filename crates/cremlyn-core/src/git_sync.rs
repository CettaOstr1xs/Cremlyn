//! Git repository sync inspection (fetch, modified/new/conflict detection) and guarded pull/commit/push.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::ai::redact_secrets;
use crate::error::CremlynError;

/// Classification of a file difference between the local Git repository and its upstream branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GitSyncItemKind {
    /// Unmerged index entry OR modified both locally and on upstream — pull/resolve first!
    Conflict,
    /// Modified on upstream since merge-base (pull first).
    RemoteModified,
    /// Newly added on upstream since merge-base (pull first).
    RemoteNew,
    /// Deleted on upstream since merge-base (pull first).
    RemoteDeleted,
    /// Untracked or newly staged local file.
    LocalNew,
    /// Locally modified or renamed file (staged or unstaged).
    LocalModified,
    /// Locally deleted file (staged or unstaged).
    LocalDeleted,
    /// Committed locally and ready to push to upstream.
    LocalCommitted,
}

impl GitSyncItemKind {
    fn sort_rank(self) -> u8 {
        match self {
            Self::Conflict => 0,
            Self::RemoteModified => 1,
            Self::RemoteNew => 2,
            Self::RemoteDeleted => 3,
            Self::LocalNew => 4,
            Self::LocalModified => 5,
            Self::LocalDeleted => 6,
            Self::LocalCommitted => 7,
        }
    }
}

/// Single file entry in a [`GitSyncReport`].
#[derive(Debug, Clone, Serialize)]
pub struct GitSyncItem {
    /// Path relative to the repository root.
    pub relative_path: String,
    /// Sync classification (conflict, remote incoming, local new/mod/del, or committed).
    pub kind: GitSyncItemKind,
    /// Concise human-readable status note (e.g. `untracked`, `both modified`, `remote commit`).
    pub detail: String,
}

/// Structured comparison between a local Git working tree/HEAD and its upstream tracking branch.
#[derive(Debug, Clone, Serialize)]
pub struct GitSyncReport {
    /// Repository directory name.
    pub repo_name: String,
    /// Canonical local repository root path.
    pub local_root: PathBuf,
    /// Active branch name (or detached `HEAD@<short>`).
    pub branch: String,
    /// Configured upstream tracking branch (e.g. `origin/main`), if any.
    pub upstream: Option<String>,
    /// Secret-redacted remote URL (e.g. `https://github.com/user/repo.git`), if configured.
    pub remote_url: Option<String>,
    /// Non-fatal warning when `git fetch` could not contact the remote (offline, auth, no remote).
    pub fetch_warning: Option<String>,
    /// Commits present locally on `HEAD` that are not yet on upstream.
    pub ahead_commits: usize,
    /// Commits present on upstream that are not yet merged into `HEAD`.
    pub behind_commits: usize,
    /// Files with active merge conflicts or overlapping local + remote edits.
    pub conflict_count: usize,
    /// Files newly added on upstream since merge-base.
    pub remote_new_count: usize,
    /// Files modified on upstream since merge-base.
    pub remote_modified_count: usize,
    /// Files deleted on upstream since merge-base.
    pub remote_deleted_count: usize,
    /// Untracked or newly added local files.
    pub local_new_count: usize,
    /// Locally modified or renamed files.
    pub local_modified_count: usize,
    /// Locally deleted files.
    pub local_deleted_count: usize,
    /// Files modified in unpushed local commits (clean in working tree).
    pub local_committed_count: usize,
    /// Ordered list of file differences (conflicts and incoming remote edits first).
    pub items: Vec<GitSyncItem>,
}

impl GitSyncReport {
    /// Number of incoming remote file changes (excluding conflicts, which are counted separately).
    pub fn remote_change_count(&self) -> usize {
        self.remote_new_count + self.remote_modified_count + self.remote_deleted_count
    }

    /// Number of uncommitted local working-tree/index changes (excluding conflicts).
    pub fn local_dirty_count(&self) -> usize {
        self.local_new_count + self.local_modified_count + self.local_deleted_count
    }

    /// Whether the user should pull remote commits before pushing or continuing edits.
    pub fn needs_pull_first(&self) -> bool {
        self.conflict_count > 0 || self.behind_commits > 0
    }

    /// True when there are no conflicts, no uncommitted edits, and branch is synced with upstream.
    pub fn is_clean_and_synced(&self) -> bool {
        self.conflict_count == 0
            && self.behind_commits == 0
            && self.ahead_commits == 0
            && self.local_dirty_count() == 0
            && self.items.is_empty()
    }
}

/// Summary returned after executing a guarded Git pull, commit, or push action.
#[derive(Debug, Clone, Serialize)]
pub struct GitActionReport {
    /// Action name (`pull`, `commit`, or `push`).
    pub action: String,
    /// Short one-line summary suitable for toasts and CLI status output.
    pub summary: String,
    /// Redacted stdout/stderr output from `git`.
    pub output: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalChangeKind {
    Unmerged,
    New,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffChangeKind {
    Added,
    Modified,
    Deleted,
}

/// Fetch upstream refs (best-effort, non-interactive) and compute a full file-level Git sync diff.
///
/// Never modifies the working tree or index. If `git fetch` cannot reach the remote (e.g. offline
/// or no upstream configured), local status is still returned alongside `fetch_warning`.
///
/// # Errors
///
/// Returns [`CremlynError::System`] if `repo_path` is not a valid Git working tree or `git` fails.
pub fn diff_git_repo(repo_path: &Path) -> Result<GitSyncReport, CremlynError> {
    let canonical = std::fs::canonicalize(repo_path).unwrap_or_else(|_| repo_path.to_path_buf());
    let top_raw = git_stdout(&canonical, &["rev-parse", "--show-toplevel"])?;
    let top_trimmed = top_raw.trim();
    if top_trimmed.is_empty() {
        return Err(CremlynError::System(format!(
            "{} is not a Git repository",
            canonical.display()
        )));
    }
    let local_root = PathBuf::from(top_trimmed);
    let repo_name = local_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| String::from("repo"));

    let branch = detect_branch(&local_root)?;
    let upstream = git_stdout_optional(
        &local_root,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty());

    let remote_name = upstream
        .as_deref()
        .and_then(|u| u.split('/').next())
        .map(ToString::to_string)
        .or_else(|| {
            git_stdout_optional(&local_root, &["remote"])
                .and_then(|s| s.lines().next().map(str::trim).map(ToString::to_string))
                .filter(|s| !s.is_empty())
        });

    let remote_url = remote_name
        .as_deref()
        .and_then(|rem| git_stdout_optional(&local_root, &["remote", "get-url", rem]))
        .map(|s| redact_secrets(s.trim()).text)
        .filter(|s| !s.is_empty());

    let mut fetch_warning = None;
    if let Some(ref rem) = remote_name {
        let fetch_out = run_git_cmd(&local_root, &["fetch", "--quiet", rem])?;
        if !fetch_out.status.success() {
            let stderr = String::from_utf8_lossy(&fetch_out.stderr);
            let first_line = stderr
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("remote fetch failed");
            fetch_warning = Some(format!(
                "fetch failed (showing cached refs): {}",
                redact_secrets(first_line).text
            ));
        }
    } else {
        fetch_warning = Some(String::from("no Git remote configured"));
    }

    let (ahead_commits, behind_commits) = match upstream.as_deref() {
        Some(up) => parse_ahead_behind(&local_root, up),
        None => (0, 0),
    };

    // Working-tree and index status (NUL-delimited to handle spaces and special characters safely).
    let status_bytes = run_git_cmd_ok(&local_root, &["status", "--porcelain=v1", "-uall", "-z"])?;
    let local_changes = parse_porcelain_z(&status_bytes);

    // Incoming remote file changes since merge-base (HEAD...upstream) and unpushed local commits (upstream...HEAD).
    let remote_changes = if let Some(ref up) = upstream
        && behind_commits > 0
    {
        let range = format!("HEAD...{up}");
        run_git_cmd_ok(&local_root, &["diff", "--name-status", "-z", &range])
            .map(|b| parse_name_status_z(&b))
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };

    let ahead_changes = if let Some(ref up) = upstream
        && ahead_commits > 0
    {
        let range = format!("{up}...HEAD");
        run_git_cmd_ok(&local_root, &["diff", "--name-status", "-z", &range])
            .map(|b| parse_name_status_z(&b))
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };

    let report = build_git_sync_report(
        repo_name,
        local_root,
        branch,
        upstream,
        remote_url,
        fetch_warning,
        ahead_commits,
        behind_commits,
        &local_changes,
        &remote_changes,
        &ahead_changes,
    );
    Ok(report)
}

/// Pull incoming commits from the upstream tracking branch (`git pull --no-edit`).
///
/// Never uses `--force` or destructive resets; if Git detects a conflict or overlapping dirty
/// files, it exits safely and returns the redacted diagnostic message.
///
/// # Errors
///
/// Returns [`CremlynError::System`] if `git pull` fails or encounters merge conflicts.
pub fn git_pull_repo(repo_path: &Path) -> Result<GitActionReport, CremlynError> {
    let out = run_git_cmd(repo_path, &["pull", "--no-edit"])?;
    let combined = combine_git_output(&out.stdout, &out.stderr);
    let clean = redact_secrets(&combined).text;
    if !out.status.success() {
        let first = first_non_empty_line(&clean).unwrap_or("git pull failed");
        return Err(CremlynError::System(format!("git pull failed: {first}")));
    }
    let summary = first_non_empty_line(&clean)
        .unwrap_or("Pulled latest commits from upstream")
        .to_string();
    Ok(GitActionReport {
        action: String::from("pull"),
        summary,
        output: clean,
    })
}

/// Stage all local changes (`git add -A`) and commit with the supplied message.
///
/// # Errors
///
/// Returns [`CremlynError::System`] if the commit message is empty or `git` fails.
pub fn git_commit_all(repo_path: &Path, message: &str) -> Result<GitActionReport, CremlynError> {
    let msg = message.trim();
    if msg.is_empty() {
        return Err(CremlynError::System(String::from(
            "commit message cannot be empty",
        )));
    }
    let add_out = run_git_cmd(repo_path, &["add", "-A"])?;
    if !add_out.status.success() {
        let combined = combine_git_output(&add_out.stdout, &add_out.stderr);
        let first = first_non_empty_line(&combined).unwrap_or("git add failed");
        return Err(CremlynError::System(format!(
            "git add failed: {}",
            redact_secrets(first).text
        )));
    }
    let commit_out = run_git_cmd(repo_path, &["commit", "-m", msg])?;
    let combined = combine_git_output(&commit_out.stdout, &commit_out.stderr);
    let clean = redact_secrets(&combined).text;
    if !commit_out.status.success() {
        let first = first_non_empty_line(&clean).unwrap_or("git commit failed");
        return Err(CremlynError::System(format!("git commit failed: {first}")));
    }
    let summary = first_non_empty_line(&clean)
        .unwrap_or("Committed local changes")
        .to_string();
    Ok(GitActionReport {
        action: String::from("commit"),
        summary,
        output: clean,
    })
}

/// Push local commits to the configured upstream branch (`git push`, never `--force`).
///
/// # Errors
///
/// Returns [`CremlynError::System`] if `git push` is rejected (e.g. non-fast-forward) or fails.
pub fn git_push_repo(repo_path: &Path) -> Result<GitActionReport, CremlynError> {
    let out = run_git_cmd(repo_path, &["push"])?;
    let combined = combine_git_output(&out.stdout, &out.stderr);
    let clean = redact_secrets(&combined).text;
    if !out.status.success() {
        let first = first_non_empty_line(&clean).unwrap_or("git push failed");
        return Err(CremlynError::System(format!("git push failed: {first}")));
    }
    let summary = first_non_empty_line(&clean)
        .unwrap_or("Pushed commits to upstream")
        .to_string();
    Ok(GitActionReport {
        action: String::from("push"),
        summary,
        output: clean,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_git_sync_report(
    repo_name: String,
    local_root: PathBuf,
    branch: String,
    upstream: Option<String>,
    remote_url: Option<String>,
    fetch_warning: Option<String>,
    ahead_commits: usize,
    behind_commits: usize,
    local_changes: &BTreeMap<String, (LocalChangeKind, String)>,
    remote_changes: &BTreeMap<String, DiffChangeKind>,
    ahead_changes: &BTreeMap<String, DiffChangeKind>,
) -> GitSyncReport {
    let mut all_paths = BTreeSet::new();
    for k in local_changes.keys() {
        all_paths.insert(k.clone());
    }
    for k in remote_changes.keys() {
        all_paths.insert(k.clone());
    }
    for k in ahead_changes.keys() {
        all_paths.insert(k.clone());
    }

    let mut items = Vec::with_capacity(all_paths.len());
    let mut conflict_count = 0usize;
    let mut remote_new_count = 0usize;
    let mut remote_modified_count = 0usize;
    let mut remote_deleted_count = 0usize;
    let mut local_new_count = 0usize;
    let mut local_modified_count = 0usize;
    let mut local_deleted_count = 0usize;
    let mut local_committed_count = 0usize;

    for path in all_paths {
        let local = local_changes.get(&path);
        let remote = remote_changes.get(&path).copied();
        let ahead = ahead_changes.get(&path).copied();

        let (kind, detail) = match (local, remote, ahead) {
            (Some((LocalChangeKind::Unmerged, _)), _, _) => {
                conflict_count += 1;
                (
                    GitSyncItemKind::Conflict,
                    String::from("unmerged · resolve first"),
                )
            }
            (Some((_, local_note)), Some(_), _) => {
                conflict_count += 1;
                (
                    GitSyncItemKind::Conflict,
                    format!("{local_note} + remote · pull first"),
                )
            }
            (None, Some(_), Some(_)) => {
                conflict_count += 1;
                (
                    GitSyncItemKind::Conflict,
                    String::from("committed + remote · pull first"),
                )
            }
            (None, Some(rem_kind), None) => match rem_kind {
                DiffChangeKind::Added => {
                    remote_new_count += 1;
                    (GitSyncItemKind::RemoteNew, String::from("incoming · pull"))
                }
                DiffChangeKind::Modified => {
                    remote_modified_count += 1;
                    (
                        GitSyncItemKind::RemoteModified,
                        String::from("incoming · pull first"),
                    )
                }
                DiffChangeKind::Deleted => {
                    remote_deleted_count += 1;
                    (
                        GitSyncItemKind::RemoteDeleted,
                        String::from("deleted on remote"),
                    )
                }
            },
            (Some((loc_kind, loc_note)), None, _) => match loc_kind {
                LocalChangeKind::New => {
                    local_new_count += 1;
                    (GitSyncItemKind::LocalNew, loc_note.clone())
                }
                LocalChangeKind::Modified => {
                    local_modified_count += 1;
                    (GitSyncItemKind::LocalModified, loc_note.clone())
                }
                LocalChangeKind::Deleted => {
                    local_deleted_count += 1;
                    (GitSyncItemKind::LocalDeleted, loc_note.clone())
                }
                LocalChangeKind::Unmerged => {
                    conflict_count += 1;
                    (
                        GitSyncItemKind::Conflict,
                        String::from("unmerged · resolve first"),
                    )
                }
            },
            (None, None, Some(ahead_kind)) => {
                local_committed_count += 1;
                let note = match ahead_kind {
                    DiffChangeKind::Added => "committed (new)",
                    DiffChangeKind::Modified => "committed (mod)",
                    DiffChangeKind::Deleted => "committed (del)",
                };
                (GitSyncItemKind::LocalCommitted, String::from(note))
            }
            (None, None, None) => continue,
        };

        items.push(GitSyncItem {
            relative_path: path,
            kind,
            detail,
        });
    }

    items.sort_by(|a, b| {
        a.kind
            .sort_rank()
            .cmp(&b.kind.sort_rank())
            .then_with(|| a.relative_path.cmp(&b.relative_path))
    });

    GitSyncReport {
        repo_name,
        local_root,
        branch,
        upstream,
        remote_url,
        fetch_warning,
        ahead_commits,
        behind_commits,
        conflict_count,
        remote_new_count,
        remote_modified_count,
        remote_deleted_count,
        local_new_count,
        local_modified_count,
        local_deleted_count,
        local_committed_count,
        items,
    }
}

fn detect_branch(repo_path: &Path) -> Result<String, CremlynError> {
    if let Some(branch) = git_stdout_optional(repo_path, &["symbolic-ref", "--short", "HEAD"]) {
        let trimmed = branch.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    if let Some(short) = git_stdout_optional(repo_path, &["rev-parse", "--short", "HEAD"]) {
        let trimmed = short.trim();
        if !trimmed.is_empty() {
            return Ok(format!("HEAD@{trimmed}"));
        }
    }
    Ok(String::from("HEAD"))
}

fn parse_ahead_behind(repo_path: &Path, upstream: &str) -> (usize, usize) {
    let range = format!("HEAD...{upstream}");
    let Some(raw) =
        git_stdout_optional(repo_path, &["rev-list", "--left-right", "--count", &range])
    else {
        return (0, 0);
    };
    let mut parts = raw.split_whitespace();
    let ahead = parts
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let behind = parts
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    (ahead, behind)
}

fn parse_porcelain_z(bytes: &[u8]) -> BTreeMap<String, (LocalChangeKind, String)> {
    let mut map = BTreeMap::new();
    let tokens: Vec<&[u8]> = bytes.split(|&b| b == 0).collect();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = tokens[idx];
        idx += 1;
        if tok.len() < 4 {
            continue;
        }
        let x = tok[0] as char;
        let y = tok[1] as char;
        let path = String::from_utf8_lossy(&tok[3..]).into_owned();
        // Renames/copies emit an extra NUL-separated source path token right after the destination.
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            idx = idx.saturating_add(1);
        }
        if path.is_empty() {
            continue;
        }
        let (kind, note) = classify_porcelain_xy(x, y);
        map.insert(path, (kind, note));
    }
    map
}

fn classify_porcelain_xy(x: char, y: char) -> (LocalChangeKind, String) {
    if matches!((x, y), ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D')) {
        return (LocalChangeKind::Unmerged, String::from("unmerged"));
    }
    if x == '?' && y == '?' {
        return (LocalChangeKind::New, String::from("untracked"));
    }
    if x == 'A' {
        let note = if y == 'M' { "staged+mod" } else { "staged new" };
        return (LocalChangeKind::New, String::from(note));
    }
    if x == 'D' || y == 'D' {
        let note = if x == 'D' { "staged del" } else { "deleted" };
        return (LocalChangeKind::Deleted, String::from(note));
    }
    let note = match (x, y) {
        ('R', _) => "renamed",
        ('M', 'M') => "staged+unstaged",
        ('M', ' ') => "staged mod",
        (' ', 'M') => "unstaged mod",
        _ => "modified",
    };
    (LocalChangeKind::Modified, String::from(note))
}

fn parse_name_status_z(bytes: &[u8]) -> BTreeMap<String, DiffChangeKind> {
    let mut map = BTreeMap::new();
    let tokens: Vec<&[u8]> = bytes.split(|&b| b == 0).filter(|t| !t.is_empty()).collect();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let status = String::from_utf8_lossy(tokens[idx]);
        idx += 1;
        let code = status.chars().next().unwrap_or('M');
        if matches!(code, 'R' | 'C') {
            // Rename/copy format: <status>\0<old_path>\0<new_path>\0
            if idx + 1 < tokens.len() {
                let new_path = String::from_utf8_lossy(tokens[idx + 1]).into_owned();
                map.insert(new_path, DiffChangeKind::Modified);
                idx += 2;
            } else {
                break;
            }
        } else if idx < tokens.len() {
            let path = String::from_utf8_lossy(tokens[idx]).into_owned();
            idx += 1;
            let kind = match code {
                'A' => DiffChangeKind::Added,
                'D' => DiffChangeKind::Deleted,
                _ => DiffChangeKind::Modified,
            };
            map.insert(path, kind);
        }
    }
    map
}

fn run_git_cmd(repo_path: &Path, args: &[&str]) -> Result<std::process::Output, CremlynError> {
    Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .map_err(|err| CremlynError::System(format!("failed to invoke git: {err}")))
}

fn run_git_cmd_ok(repo_path: &Path, args: &[&str]) -> Result<Vec<u8>, CremlynError> {
    let out = run_git_cmd(repo_path, args)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let first = first_non_empty_line(&stderr).unwrap_or("git command failed");
        return Err(CremlynError::System(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            redact_secrets(first).text
        )));
    }
    Ok(out.stdout)
}

fn git_stdout(repo_path: &Path, args: &[&str]) -> Result<String, CremlynError> {
    let bytes = run_git_cmd_ok(repo_path, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn git_stdout_optional(repo_path: &Path, args: &[&str]) -> Option<String> {
    let out = run_git_cmd(repo_path, args).ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        None
    }
}

fn combine_git_output(stdout: &[u8], stderr: &[u8]) -> String {
    let mut parts = Vec::new();
    let out_s = String::from_utf8_lossy(stdout).trim().to_string();
    let err_s = String::from_utf8_lossy(stderr).trim().to_string();
    if !out_s.is_empty() {
        parts.push(out_s);
    }
    if !err_s.is_empty() {
        parts.push(err_s);
    }
    parts.join("\n")
}

fn first_non_empty_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "cremlyn_git_test_{prefix}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn git(dir: &Path, args: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()?;
        if !out.status.success() {
            return Err(format!(
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        Ok(())
    }

    #[test]
    fn diff_git_repo_detects_new_mod_remote_incoming_and_conflicts()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = make_temp_dir("full_cycle");
        let bare = root.join("origin.git");
        let dev_a = root.join("dev_a");
        let dev_b = root.join("dev_b");
        fs::create_dir_all(&bare)?;

        git(&bare, &["init", "--bare"])?;
        git(
            &root,
            &[
                "clone",
                bare.to_str().ok_or("utf8")?,
                dev_a.to_str().ok_or("utf8")?,
            ],
        )?;
        git(&dev_a, &["config", "user.name", "Dev A"])?;
        git(&dev_a, &["config", "user.email", "a@example.com"])?;

        // Initial commit on dev_a pushed to origin
        fs::write(dev_a.join("shared.txt"), "v1\n")?;
        fs::write(dev_a.join("remote_mod.txt"), "base\n")?;
        fs::write(dev_a.join("local_mod.txt"), "base\n")?;
        git(&dev_a, &["add", "-A"])?;
        git(&dev_a, &["commit", "-m", "initial"])?;
        let branch = detect_branch(&dev_a)?;
        git(&dev_a, &["push", "-u", "origin", &branch])?;

        // Clone dev_b and push remote edits (shared.txt -> conflict, remote_mod.txt -> rem mod, remote_new.txt -> rem new)
        git(
            &root,
            &[
                "clone",
                bare.to_str().ok_or("utf8")?,
                dev_b.to_str().ok_or("utf8")?,
            ],
        )?;
        git(&dev_b, &["config", "user.name", "Dev B"])?;
        git(&dev_b, &["config", "user.email", "b@example.com"])?;
        fs::write(dev_b.join("shared.txt"), "remote edit\n")?;
        fs::write(dev_b.join("remote_mod.txt"), "remote updated\n")?;
        fs::write(dev_b.join("remote_new.txt"), "brand new on remote\n")?;
        git(&dev_b, &["add", "-A"])?;
        git(&dev_b, &["commit", "-m", "remote changes"])?;
        git(&dev_b, &["push"])?;

        // Local edits on dev_a: modify shared.txt (conflict!), modify local_mod.txt, add local_new.txt
        fs::write(dev_a.join("shared.txt"), "local edit\n")?;
        fs::write(dev_a.join("local_mod.txt"), "local updated\n")?;
        fs::write(dev_a.join("local_new.txt"), "new untracked file\n")?;

        let report = diff_git_repo(&dev_a)?;
        assert_eq!(report.behind_commits, 1);
        assert_eq!(report.ahead_commits, 0);
        assert!(report.needs_pull_first());
        assert_eq!(report.conflict_count, 1);
        assert_eq!(report.remote_modified_count, 1);
        assert_eq!(report.remote_new_count, 1);
        assert_eq!(report.local_modified_count, 1);
        assert_eq!(report.local_new_count, 1);

        let kind_of = |path: &str| {
            report
                .items
                .iter()
                .find(|i| i.relative_path == path)
                .map(|i| i.kind)
        };
        assert_eq!(kind_of("shared.txt"), Some(GitSyncItemKind::Conflict));
        assert_eq!(
            kind_of("remote_mod.txt"),
            Some(GitSyncItemKind::RemoteModified)
        );
        assert_eq!(kind_of("remote_new.txt"), Some(GitSyncItemKind::RemoteNew));
        assert_eq!(
            kind_of("local_mod.txt"),
            Some(GitSyncItemKind::LocalModified)
        );
        assert_eq!(kind_of("local_new.txt"), Some(GitSyncItemKind::LocalNew));
        // Conflicts must sort first
        assert_eq!(report.items[0].kind, GitSyncItemKind::Conflict);

        // Clean working tree on dev_a and pull -> clean & synced, then commit + push round-trip
        git(&dev_a, &["checkout", "--", "shared.txt", "local_mod.txt"])?;
        fs::remove_file(dev_a.join("local_new.txt"))?;
        git_pull_repo(&dev_a)?;
        let synced = diff_git_repo(&dev_a)?;
        assert!(synced.is_clean_and_synced());

        fs::write(dev_a.join("pushed.txt"), "hello\n")?;
        git_commit_all(&dev_a, "add pushed file")?;
        let ahead_report = diff_git_repo(&dev_a)?;
        assert_eq!(ahead_report.ahead_commits, 1);
        assert_eq!(ahead_report.local_committed_count, 1);
        assert_eq!(ahead_report.items[0].kind, GitSyncItemKind::LocalCommitted);

        git_push_repo(&dev_a)?;
        let final_report = diff_git_repo(&dev_a)?;
        assert!(final_report.is_clean_and_synced());

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn porcelain_and_name_status_parsers_handle_spaces_and_renames() {
        let porcelain = b"?? new file.txt\0 M src/main.rs\0UU conflict.rs\0R  dest.rs\0orig.rs\0";
        let parsed = parse_porcelain_z(porcelain);
        assert_eq!(parsed["new file.txt"].0, LocalChangeKind::New);
        assert_eq!(parsed["src/main.rs"].0, LocalChangeKind::Modified);
        assert_eq!(parsed["conflict.rs"].0, LocalChangeKind::Unmerged);
        assert_eq!(parsed["dest.rs"].0, LocalChangeKind::Modified);
        assert!(!parsed.contains_key("orig.rs"));

        let diff_z = b"A\0added.rs\0M\0mod.rs\0D\0gone.rs\0R100\0old.rs\0moved.rs\0";
        let parsed_diff = parse_name_status_z(diff_z);
        assert_eq!(parsed_diff["added.rs"], DiffChangeKind::Added);
        assert_eq!(parsed_diff["mod.rs"], DiffChangeKind::Modified);
        assert_eq!(parsed_diff["gone.rs"], DiffChangeKind::Deleted);
        assert_eq!(parsed_diff["moved.rs"], DiffChangeKind::Modified);
    }
}
