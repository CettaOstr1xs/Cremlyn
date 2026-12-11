use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use rustix::fs::OFlags;

use super::{default_config_cremlyn_dir, default_db_path};
use crate::error::CremlynError;

#[derive(Clone, Copy)]
pub(super) enum FileAccess {
    Read,
    Write,
}

fn denied() -> CremlynError {
    CremlynError::System(String::from("agent access to this path is denied"))
}

fn protected(path: &Path, config: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let config_file = matches!(
        name.as_str(),
        "remotes.json"
            | "databases.json"
            | "custom-ai-providers.json"
            | "workspace-policy.json"
            | "ai-extensions.json"
    ) || name.starts_with("custom-ai-providers.")
        || name == ".custom-ai-providers.lock";
    let custom_config = path.starts_with(config)
        || config
            .canonicalize()
            .is_ok_and(|resolved| path.starts_with(resolved))
        || lower.contains("/.config/cremlyn/");
    name == ".env"
        || name.starts_with(".env.")
        || name.ends_with(".key")
        || name.ends_with(".pem")
        || lower.starts_with("/etc/shadow")
        || lower.starts_with("/etc/gshadow")
        || lower.contains("/.ssh/id_")
        || lower.contains("/.config/filezilla/sitemanager.xml")
        || path == crate::remote::default_filezilla_sitemanager_path()
        || path == default_db_path()
        || (lower.contains("/.vscode/") && name == "sftp.json")
        || (custom_config && config_file)
}

pub(super) fn is_blocked_secret_path(path: &Path) -> bool {
    protected(path, &default_config_cremlyn_dir())
}

pub(super) fn authorize_agent_path(
    path: &Path,
    access: FileAccess,
) -> Result<PathBuf, CremlynError> {
    authorize_with_config(path, access, &default_config_cremlyn_dir())
}

pub(super) fn authorize_with_config(
    path: &Path,
    access: FileAccess,
    config: &Path,
) -> Result<PathBuf, CremlynError> {
    if protected(path, config) {
        return Err(denied());
    }
    let resolved = match path.canonicalize() {
        Ok(resolved) => resolved,
        Err(err)
            if err.kind() == io::ErrorKind::NotFound && matches!(access, FileAccess::Write) =>
        {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .ok_or_else(denied)?;
            let file = path.file_name().ok_or_else(denied)?;
            authorize_with_config(parent, access, config)?.join(file)
        }
        Err(err) => return Err(err.into()),
    };
    if protected(&resolved, config) {
        return Err(denied());
    }
    Ok(resolved)
}

fn verify_fd(file: &File, path: &Path) -> Result<(), CremlynError> {
    let opened = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    if opened != path || is_blocked_secret_path(&opened) {
        return Err(denied());
    }
    Ok(())
}

pub(super) fn read_agent_file(path: &Path, limit: u64) -> Result<String, CremlynError> {
    let path = authorize_agent_path(path, FileAccess::Read)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(&path)?;
    verify_fd(&file, &path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(CremlynError::System(String::from(
            "agent text input is not a regular file within the size limit",
        )));
    }
    let mut result = String::new();
    file.take(limit.saturating_add(1))
        .read_to_string(&mut result)?;
    if result.len() as u64 > limit {
        return Err(CremlynError::System(String::from(
            "agent text input exceeded the size limit",
        )));
    }
    Ok(result)
}
