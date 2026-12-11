//! Review, apply, and undo bounded text changes in a selected workspace.

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{
    AtFlags, FlockOperation, Mode, OFlags, RenameFlags, flock, openat, renameat_with, unlinkat,
};
use rustix::process::geteuid;
use serde::{Deserialize, Serialize};

use super::policy::{
    ApprovedAction, ToolAction, WorkspaceAccess, WorkspaceMode, WorkspacePolicy, denied,
};
use super::sandbox::PrivateDirectory;
use super::workspace::read_text;
use crate::error::CremlynError;

const MAX_FILE: u64 = 128 * 1024;
const MAX_PATCH: usize = 1024 * 1024;
const MAX_FILES: usize = 32;

#[derive(Debug, Clone)]
pub struct PatchChange {
    pub path: PathBuf,
    /// New UTF-8 file content. A missing value represents a deletion.
    pub content: Option<String>,
}

#[derive(Debug)]
pub struct PatchPreview {
    action: ToolAction,
    diff: String,
    checkpoint: EditCheckpoint,
    undo_of: Option<String>,
}

impl PatchPreview {
    pub fn action(&self) -> &ToolAction {
        &self.action
    }

    pub fn id(&self) -> &str {
        &self.checkpoint.id
    }

    pub fn diff(&self) -> &str {
        &self.diff
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditCheckpoint {
    pub id: String,
    root: PathBuf,
    device: u64,
    inode: u64,
    changes: Vec<FileChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileChange {
    path: PathBuf,
    before: Option<FileVersion>,
    after: Option<FileVersion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FileVersion {
    hash: String,
    mode: u32,
    text: String,
}

impl FileVersion {
    fn new(text: String, mode: u32) -> Self {
        let hash = crate::remote::sha256_hex(text.as_bytes());
        Self { hash, mode, text }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct JournalState {
    last: Option<EditCheckpoint>,
    pending: Option<EditCheckpoint>,
}

#[derive(Debug)]
pub struct PatchJournal {
    directory: PathBuf,
    state_name: String,
}

pub fn preview_patch(
    policy: &WorkspacePolicy,
    changes: Vec<PatchChange>,
) -> Result<PatchPreview, CremlynError> {
    if changes.is_empty() || changes.len() > MAX_FILES {
        return Err(problem("a patch must contain 1 to 32 files"));
    }
    let mut paths = BTreeSet::new();
    let mut bytes = 0;
    let mut files = Vec::new();
    for change in changes {
        let path = policy.resolve(&change.path, WorkspaceAccess::Write)?;
        let relative = path.strip_prefix(policy.root()).map_err(|_| denied())?;
        if relative.as_os_str().is_empty()
            || relative
                .to_str()
                .is_none_or(|path| path.chars().any(super::policy::unsafe_display_char))
            || !paths.insert(relative.to_owned())
        {
            return Err(problem(
                "patch paths must be distinct project-relative text paths",
            ));
        }
        // File creation uses an already existing scoped directory.
        policy.open(
            path.parent().ok_or_else(denied)?,
            OFlags::RDONLY | OFlags::DIRECTORY,
        )?;
        let before = current(policy, &path)?;
        let after = change.content.map(|text| {
            FileVersion::new(text, before.as_ref().map_or(0o644, |version| version.mode))
        });
        for version in [&before, &after].into_iter().flatten() {
            if version.text.len() as u64 > MAX_FILE || version.text.contains('\0') {
                return Err(problem(
                    "each file version must be UTF-8 text within 128 KiB",
                ));
            }
            bytes += version.text.len();
        }
        if bytes > MAX_PATCH {
            return Err(problem("patch text exceeds 1 MiB"));
        }
        if before != after {
            files.push(FileChange {
                path,
                before,
                after,
            });
        }
    }
    make_preview(policy, files, None)
}

fn make_preview(
    policy: &WorkspacePolicy,
    changes: Vec<FileChange>,
    undo_of: Option<String>,
) -> Result<PatchPreview, CremlynError> {
    if changes.is_empty() {
        return Err(problem("patch has no changes"));
    }
    let root = policy.root().to_owned();
    let metadata = policy.root_dir()?.metadata()?;
    let (device, inode) = (metadata.dev(), metadata.ino());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let bound = serde_json::to_vec(&(&root, device, inode, &changes, &undo_of, now))
        .map_err(io::Error::other)?;
    let id = crate::remote::sha256_hex(&bound);
    let mut diff = String::new();
    for change in &changes {
        let path = change.path.strip_prefix(&root).map_err(|_| denied())?;
        diff.push_str(&file_diff(
            path,
            change.before.as_ref().map(|file| file.text.as_str()),
            change.after.as_ref().map(|file| file.text.as_str()),
        ));
    }
    let action = ToolAction::patch(
        policy,
        changes.iter().map(|change| change.path.clone()).collect(),
        id.clone(),
    );
    Ok(PatchPreview {
        action,
        diff,
        checkpoint: EditCheckpoint {
            id,
            root,
            device,
            inode,
            changes,
        },
        undo_of,
    })
}

impl PatchJournal {
    pub fn open_default(policy: &WorkspacePolicy) -> Result<Self, CremlynError> {
        let db = crate::store::default_db_path();
        let parent = db.parent().ok_or_else(denied)?;
        fs::create_dir_all(parent)?;
        Self::open(policy, &parent.join("edit-journal"))
    }

    pub fn open(policy: &WorkspacePolicy, directory: &Path) -> Result<Self, CremlynError> {
        match DirBuilder::new().mode(0o700).create(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        let metadata = directory.symlink_metadata()?;
        if !metadata.is_dir()
            || metadata.uid() != geteuid().as_raw()
            || metadata.permissions().mode() & 0o077 != 0
        {
            return Err(problem(
                "edit journal directory must be private and cannot be a symlink",
            ));
        }
        let directory = directory.canonicalize()?;
        let state_name = format!(
            "{}.json",
            crate::remote::sha256_hex(policy.root().as_os_str().as_encoded_bytes())
        );
        Ok(Self {
            directory,
            state_name,
        })
    }

    pub fn apply_approved_patch(
        &self,
        policy: &WorkspacePolicy,
        preview: PatchPreview,
        approval: ApprovedAction,
    ) -> Result<EditCheckpoint, CremlynError> {
        approval.consume(policy, &preview.action)?;
        let _lock = self.lock()?;
        let mut state = self.load()?;
        if state.pending.is_some() {
            return Err(problem(
                "an interrupted edit must be recovered before applying another patch",
            ));
        }
        let checkpoint = preview.checkpoint;
        if !same_workspace(policy, &checkpoint)?
            || preview
                .undo_of
                .as_ref()
                .is_some_and(|id| state.last.as_ref().is_none_or(|last| &last.id != id))
        {
            return Err(denied());
        }
        verify_all(policy, &checkpoint.changes, true)?;
        state.pending = Some(checkpoint.clone());
        self.save(&state)?;
        let applied = (|| {
            for change in &checkpoint.changes {
                replace(policy, &change.path, &change.before, &change.after)?;
            }
            verify_all(policy, &checkpoint.changes, false)
        })();
        if let Err(error) = applied {
            self.rollback(policy, &mut state)?;
            return Err(error);
        }
        state.pending = None;
        state.last = if preview.undo_of.is_none() {
            Some(checkpoint.clone())
        } else {
            None
        };
        self.save(&state)?;
        Ok(checkpoint)
    }

    /// Build the same kind of reviewable preview for the last successfully applied edit.
    pub fn undo_last(&self, policy: &WorkspacePolicy) -> Result<PatchPreview, CremlynError> {
        let _lock = self.lock()?;
        let state = self.load()?;
        if state.pending.is_some() {
            return Err(problem("an interrupted edit must be recovered before undo"));
        }
        let checkpoint = state
            .last
            .ok_or_else(|| problem("there is no AI edit to undo"))?;
        if !same_workspace(policy, &checkpoint)? {
            return Err(denied());
        }
        verify_all(policy, &checkpoint.changes, false)?;
        let changes = checkpoint
            .changes
            .into_iter()
            .map(|change| FileChange {
                path: change.path,
                before: change.after,
                after: change.before,
            })
            .collect();
        make_preview(policy, changes, Some(checkpoint.id))
    }

    /// Restore the pre-approval version after a crash, if every file still matches a journaled version.
    pub fn recover_pending(&self, policy: &WorkspacePolicy) -> Result<bool, CremlynError> {
        if policy.mode() != WorkspaceMode::Build || geteuid().is_root() {
            return Err(denied());
        }
        let _lock = self.lock()?;
        let mut state = self.load()?;
        let found = state.pending.is_some();
        self.rollback(policy, &mut state)?;
        Ok(found)
    }

    fn rollback(
        &self,
        policy: &WorkspacePolicy,
        state: &mut JournalState,
    ) -> Result<(), CremlynError> {
        let Some(pending) = &state.pending else {
            return Ok(());
        };
        if !same_workspace(policy, pending)? {
            return Err(denied());
        }
        for change in &pending.changes {
            let version = current(policy, &change.path)?;
            if version != change.before && version != change.after {
                return Err(problem(
                    "an interrupted edit conflicts with a workspace change; journal retained",
                ));
            }
        }
        for change in pending.changes.iter().rev() {
            if current(policy, &change.path)? == change.after {
                replace(policy, &change.path, &change.after, &change.before)?;
            }
        }
        state.pending = None;
        self.save(state)
    }

    fn lock(&self) -> Result<File, CremlynError> {
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .mode(0o600)
            .open(self.directory.join("lock"))?;
        flock(&lock, FlockOperation::LockExclusive).map_err(io::Error::from)?;
        Ok(lock)
    }

    fn load(&self) -> Result<JournalState, CremlynError> {
        let path = self.directory.join(&self.state_name);
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(JournalState::default());
            }
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take((MAX_PATCH * 16) as u64).read_to_end(&mut bytes)?;
        serde_json::from_slice(&bytes).map_err(|err| io::Error::other(err).into())
    }

    fn save(&self, state: &JournalState) -> Result<(), CremlynError> {
        let directory = PrivateDirectory::create(&self.directory, "journal")?;
        let path = directory.path().join("state");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        serde_json::to_writer(&mut file, state).map_err(io::Error::other)?;
        file.sync_all()?;
        fs::rename(path, self.directory.join(&self.state_name))?;
        File::open(&self.directory)?.sync_all()?;
        Ok(())
    }
}

fn same_workspace(
    policy: &WorkspacePolicy,
    checkpoint: &EditCheckpoint,
) -> Result<bool, CremlynError> {
    let metadata = policy.root_dir()?.metadata()?;
    Ok(checkpoint.root == policy.root()
        && (checkpoint.device, checkpoint.inode) == (metadata.dev(), metadata.ino()))
}

fn current(policy: &WorkspacePolicy, path: &Path) -> Result<Option<FileVersion>, CremlynError> {
    let path = policy.resolve(path, WorkspaceAccess::Write)?;
    match policy.open(&path, OFlags::RDONLY) {
        Ok(file) => version(file).map(Some),
        Err(CremlynError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn version(file: File) -> Result<FileVersion, CremlynError> {
    let mode = file.metadata()?.permissions().mode() & 0o777;
    let text = read_text(file, MAX_FILE)?;
    Ok(FileVersion::new(text, mode))
}

fn verify_all(
    policy: &WorkspacePolicy,
    changes: &[FileChange],
    before: bool,
) -> Result<(), CremlynError> {
    for change in changes {
        let expected = if before {
            &change.before
        } else {
            &change.after
        };
        if &current(policy, &change.path)? != expected {
            return Err(problem(
                "a workspace file changed since preview; generate a fresh preview",
            ));
        }
    }
    Ok(())
}

fn replace(
    policy: &WorkspacePolicy,
    path: &Path,
    expected: &Option<FileVersion>,
    replacement: &Option<FileVersion>,
) -> Result<(), CremlynError> {
    if &current(policy, path)? != expected {
        return Err(problem("a workspace file changed during the patch"));
    }
    let name = path.file_name().ok_or_else(denied)?;
    let parent = policy.open(
        path.parent().ok_or_else(denied)?,
        OFlags::RDONLY | OFlags::DIRECTORY,
    )?;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let tmp = format!(
        ".cremlyn-edit-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let mut file = File::from(
        openat(
            &parent,
            tmp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(io::Error::from)?,
    );
    let cleanup = TemporaryFile {
        parent: &parent,
        name: &tmp,
    };
    if let Some(replacement) = replacement {
        file.write_all(replacement.text.as_bytes())?;
        file.set_permissions(fs::Permissions::from_mode(replacement.mode))?;
    }
    file.sync_all()?;
    let rename =
        |from, to, flags| renameat_with(&parent, from, &parent, to, flags).map_err(io::Error::from);
    let temporary = std::ffi::OsStr::new(&tmp);
    if expected.is_none() {
        rename(temporary, name, RenameFlags::NOREPLACE)?;
    } else {
        if replacement.is_none() {
            unlinkat(&parent, temporary, AtFlags::empty()).map_err(io::Error::from)?;
            rename(name, temporary, RenameFlags::NOREPLACE)?;
        } else {
            rename(temporary, name, RenameFlags::EXCHANGE)?;
        }
        let displaced = openat(
            &parent,
            tmp.as_str(),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from)
        .map(File::from)
        .map_err(CremlynError::from)
        .and_then(version);
        if displaced.as_ref().ok() != expected.as_ref() {
            let flags = if replacement.is_some() {
                RenameFlags::EXCHANGE
            } else {
                RenameFlags::NOREPLACE
            };
            if let Err(error) = rename(temporary, name, flags) {
                std::mem::forget(cleanup);
                return Err(problem(&format!(
                    "could not restore concurrent edit: {error}"
                )));
            }
            return Err(problem("a workspace file changed during the patch"));
        }
    }
    drop(cleanup);
    parent.sync_all()?;
    Ok(())
}

struct TemporaryFile<'a> {
    parent: &'a File,
    name: &'a str,
}

impl Drop for TemporaryFile<'_> {
    fn drop(&mut self) {
        let _ = unlinkat(self.parent, self.name, AtFlags::empty());
    }
}

pub(crate) fn file_diff(path: &Path, before: Option<&str>, after: Option<&str>) -> String {
    let path = path.display();
    let mut output = format!("diff --git a/{path} b/{path}\n");
    if before.is_none() {
        output.push_str("new file mode 100644\n");
    } else if after.is_none() {
        output.push_str("deleted file mode 100644\n");
    }
    let left = before
        .unwrap_or_default()
        .split_inclusive('\n')
        .collect::<Vec<_>>();
    let right = after
        .unwrap_or_default()
        .split_inclusive('\n')
        .collect::<Vec<_>>();
    let prefix = left
        .iter()
        .zip(&right)
        .take_while(|(old, new)| old == new)
        .count();
    let suffix = left[prefix..]
        .iter()
        .rev()
        .zip(right[prefix..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    let left_change_end = left.len() - suffix;
    let right_change_end = right.len() - suffix;
    if prefix == left_change_end && prefix == right_change_end {
        return output;
    }
    let old = before.map_or("/dev/null".to_owned(), |_| format!("a/{path}"));
    let new = after.map_or("/dev/null".to_owned(), |_| format!("b/{path}"));
    let hunk_start = prefix.saturating_sub(3);
    let context_after = suffix.min(3);
    let old_count = left_change_end + context_after - hunk_start;
    let new_count = right_change_end + context_after - hunk_start;
    output.push_str(&format!(
        "--- {old}\n+++ {new}\n@@ -{},{old_count} +{},{new_count} @@\n",
        hunk_start + usize::from(old_count > 0),
        hunk_start + usize::from(new_count > 0),
    ));
    let lines = left[hunk_start..prefix]
        .iter()
        .map(|line| (' ', line))
        .chain(left[prefix..left_change_end].iter().map(|line| ('-', line)))
        .chain(
            right[prefix..right_change_end]
                .iter()
                .map(|line| ('+', line)),
        )
        .chain(
            left[left_change_end..left_change_end + context_after]
                .iter()
                .map(|line| (' ', line)),
        );
    for (prefix, line) in lines {
        output.push(prefix);
        for ch in line.chars() {
            if ch != '\n' && ch != '\t' && super::policy::unsafe_display_char(ch) {
                output.extend(ch.escape_unicode());
            } else {
                output.push(ch);
            }
        }
        if !line.ends_with('\n') {
            output.push_str("\n\\ No newline at end of file\n");
        }
    }
    output
}

fn problem(message: &str) -> CremlynError {
    CremlynError::Ai(message.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_transaction_recovers_partial_apply_and_conflicts() -> Result<(), CremlynError> {
        let fixture = PrivateDirectory::create(Path::new("/tmp"), "cremlyn-recovery-test")?;
        let root = fixture.path().join("project");
        fs::create_dir(&root)?;
        fs::write(root.join("first"), "first before")?;
        fs::write(root.join("second"), "second before")?;
        let policy = WorkspacePolicy::new(&root, WorkspaceMode::Build)?;
        let journal = PatchJournal::open(&policy, &fixture.path().join("journal"))?;
        let preview = preview_patch(
            &policy,
            vec![
                PatchChange {
                    path: "first".into(),
                    content: None,
                },
                PatchChange {
                    path: "second".into(),
                    content: Some("second after".into()),
                },
            ],
        )?;
        journal.save(&JournalState {
            last: None,
            pending: Some(preview.checkpoint.clone()),
        })?;
        let removed = &preview.checkpoint.changes[0];
        replace(&policy, &removed.path, &removed.before, &removed.after)?;
        assert!(!root.join("first").exists());
        fs::write(root.join("second"), "unrelated user edits")?;
        assert!(journal.recover_pending(&policy).is_err());
        assert!(!root.join("first").exists());
        fs::write(root.join("second"), "second before")?;
        assert!(journal.recover_pending(&policy)?);
        assert_eq!(fs::read_to_string(root.join("first"))?, "first before");
        assert_eq!(fs::read_to_string(root.join("second"))?, "second before");
        assert!(!journal.recover_pending(&policy)?);
        Ok(())
    }

    #[test]
    fn approved_multifile_edits_and_undo_preserve_user_changes() -> Result<(), CremlynError> {
        let fixture = PrivateDirectory::create(Path::new("/tmp"), "cremlyn-patch-test")?;
        let root = fixture.path().join("project");
        fs::create_dir(&root)?;
        fs::write(root.join("user.txt"), "user edits\n")?;
        let policy = WorkspacePolicy::new(&root, WorkspaceMode::Build)?;
        let journal = PatchJournal::open(&policy, &fixture.path().join("journal"))?;
        let changes = || {
            vec![
                PatchChange {
                    path: "user.txt".into(),
                    content: Some("AI updated\n".into()),
                },
                PatchChange {
                    path: "created.txt".into(),
                    content: Some("new file".into()),
                },
            ]
        };
        let stale = preview_patch(&policy, changes())?;
        let approval = ApprovedAction::approve(&policy, stale.action())?;
        fs::write(root.join("user.txt"), "after preview\n")?;
        assert!(
            journal
                .apply_approved_patch(&policy, stale, approval)
                .is_err()
        );
        assert!(!root.join("created.txt").exists());

        let fresh = preview_patch(&policy, changes())?;
        assert!(fresh.diff().contains("-after preview"));
        let approval = ApprovedAction::approve(&policy, fresh.action())?;
        journal.apply_approved_patch(&policy, fresh, approval)?;
        assert_eq!(fs::read_to_string(root.join("created.txt"))?, "new file");
        let undo = journal.undo_last(&policy)?;
        let approval = ApprovedAction::approve(&policy, undo.action())?;
        journal.apply_approved_patch(&policy, undo, approval)?;
        assert_eq!(
            fs::read_to_string(root.join("user.txt"))?,
            "after preview\n"
        );
        assert!(!root.join("created.txt").exists());
        Ok(())
    }
}
