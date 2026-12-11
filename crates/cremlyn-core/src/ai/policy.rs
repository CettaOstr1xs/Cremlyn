#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operator_configuration_intersects_file_and_network_rules() -> Result<(), CremlynError> {
        use crate::ai::sandbox::PrivateDirectory;

        let fixture = PrivateDirectory::create(Path::new("/tmp"), "cremlyn-policy-test")?;
        let root = fixture.path().join("project");
        let config = fixture.path().join("config");
        fs::create_dir_all(root.join("src"))?;
        fs::create_dir_all(&config)?;
        fs::write(root.join("src/allowed.rs"), "visible")?;
        fs::write(root.join("src/denied.rs"), "restricted")?;
        fs::write(root.join("outside.rs"), "outside")?;
        let approved = "https://example.test/mcp";
        let denied_url = "https://other.example.test/mcp";
        let settings = serde_json::json!({
            "global": {
                "file_prefixes":["src"],
                "denied_paths":["src/denied.rs"],
                "allowed_https_destinations":[approved, denied_url],
                "denied_https_destinations":[denied_url],
            },
            "workspaces": {
                root.to_string_lossy(): {
                    "file_prefixes":["src"],
                    "allowed_https_destinations":[approved, denied_url],
                }
            },
        });
        fs::write(config.join(POLICY_FILE), settings.to_string())?;
        let policy = WorkspacePolicy::load_settings(&root, WorkspaceMode::Plan, &config)?;
        assert!(ToolAction::read(&policy, Path::new("src/allowed.rs")).is_ok());
        for denied_path in ["src/denied.rs", "outside.rs"] {
            assert!(ToolAction::read(&policy, Path::new(denied_path)).is_err());
        }
        assert_eq!(
            evaluate_action(&policy, &ToolAction::network(&policy, approved.into())),
            Decision::Allow
        );
        for rejected in [
            denied_url,
            "https://example.test/mcp?other=1",
            "https://other@example.test/mcp",
            "http://example.test/mcp",
        ] {
            assert_eq!(
                evaluate_action(&policy, &ToolAction::network(&policy, rejected.into())),
                Decision::Deny
            );
        }
        let default = WorkspacePolicy::new(&root, WorkspaceMode::Plan)?;
        assert_eq!(
            evaluate_action(&default, &ToolAction::network(&default, approved.into())),
            Decision::Deny
        );
        Ok(())
    }

    #[test]
    fn policy_binds_exact_command_and_workspace_mode() -> Result<(), CremlynError> {
        let root = std::env::current_dir()?;
        let plan = WorkspacePolicy::new(&root, WorkspaceMode::Plan)?;
        let build = WorkspacePolicy::new(&root, WorkspaceMode::Build)?;
        let original = ToolAction::shell(&build, &root, "printf first")?;
        let changed = ToolAction::shell(&build, &root, "printf second")?;
        assert_eq!(evaluate_action(&plan, &original), Decision::Deny);
        assert_eq!(evaluate_action(&build, &original), Decision::Ask);
        let approval = ApprovedAction::approve(&build, &original)?;
        assert!(approval.consume(&build, &changed).is_err());
        assert!(
            build
                .resolve(Path::new("../external"), WorkspaceAccess::Read)
                .is_err()
        );
        assert!(
            build
                .resolve(Path::new(".env"), WorkspaceAccess::Write)
                .is_err()
        );
        Ok(())
    }
}

// Workspace instructions never construct or update this user-owned policy.
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use rustix::fs::{FlockOperation, Mode, OFlags, ResolveFlags, flock, openat2};
use rustix::process::geteuid;
use serde::{Deserialize, Serialize};

use super::protected_paths::{FileAccess, authorize_agent_path, is_blocked_secret_path};
use crate::error::CremlynError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    Plan,
    Build,
    Review,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceAccess {
    Read,
    Write,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceRules {
    pub file_prefixes: Option<Vec<PathBuf>>,
    pub denied_paths: Vec<PathBuf>,
    pub allowed_commands: Option<Vec<String>>,
    pub denied_commands: Vec<String>,
    pub allowed_https_destinations: Option<Vec<String>>,
    pub denied_https_destinations: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PolicySettings {
    global: WorkspaceRules,
    workspaces: BTreeMap<PathBuf, WorkspaceRules>,
}

const POLICY_FILE: &str = "workspace-policy.json";
const POLICY_LIMIT: u64 = 128 * 1024;

#[derive(Clone, Debug)]
pub struct WorkspacePolicy {
    root: PathBuf,
    dev: u64,
    ino: u64,
    mode: WorkspaceMode,
    global: WorkspaceRules,
    trusted_workspace: WorkspaceRules,
}

impl WorkspacePolicy {
    pub fn new(root: &Path, mode: WorkspaceMode) -> Result<Self, CremlynError> {
        Self::with_rules(
            root,
            mode,
            WorkspaceRules::default(),
            WorkspaceRules::default(),
        )
    }

    pub fn load(root: &Path, mode: WorkspaceMode) -> Result<Self, CremlynError> {
        Self::load_settings(root, mode, &super::default_config_cremlyn_dir())
    }

    fn load_settings(
        root: &Path,
        mode: WorkspaceMode,
        config_dir: &Path,
    ) -> Result<Self, CremlynError> {
        let root = root.canonicalize()?;
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC).bits() as i32)
            .open(config_dir.join(POLICY_FILE))
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::new(&root, mode),
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != geteuid().as_raw()
            || metadata.mode() & 0o022 != 0
        {
            return Err(CremlynError::Ai(
                "workspace policy must be an operator-owned regular file".into(),
            ));
        }
        let mut input = Vec::new();
        file.take(POLICY_LIMIT + 1).read_to_end(&mut input)?;
        if input.len() as u64 > POLICY_LIMIT {
            return Err(CremlynError::Ai(
                "workspace policy file exceeds its size limit".into(),
            ));
        }
        let mut settings: PolicySettings = serde_json::from_slice(&input)
            .map_err(|error| CremlynError::Ai(format!("invalid workspace policy: {error}")))?;
        let workspace = settings.workspaces.remove(&root).unwrap_or_default();
        Self::with_rules(&root, mode, settings.global, workspace)
    }

    pub fn with_rules(
        root: &Path,
        mode: WorkspaceMode,
        global: WorkspaceRules,
        trusted_workspace: WorkspaceRules,
    ) -> Result<Self, CremlynError> {
        let root = root.canonicalize()?;
        let home =
            std::env::var_os("HOME").and_then(|path| PathBuf::from(path).canonicalize().ok());
        if root.parent().is_none()
            || home.as_deref() == Some(root.as_path())
            || ["/home", "/var", "/var/home", "/tmp", "/var/tmp", "/run"]
                .contains(&root.as_os_str().to_str().unwrap_or(""))
            || ["/root", "/usr", "/etc", "/proc", "/sys", "/dev"]
                .iter()
                .any(|system| root.starts_with(system))
            || protected_location(&root)
        {
            return Err(denied());
        }
        for rules in [&global, &trusted_workspace] {
            for path in rules
                .file_prefixes
                .iter()
                .flatten()
                .chain(&rules.denied_paths)
            {
                if !valid_relative(path) || path.as_os_str().is_empty() {
                    return Err(denied());
                }
            }
            if rules
                .allowed_https_destinations
                .iter()
                .flatten()
                .chain(&rules.denied_https_destinations)
                .any(|url| !valid_destination(url))
            {
                return Err(CremlynError::Ai("workspace network rules require exact HTTPS URLs without credentials or fragments".into()));
            }
        }
        let metadata = root.metadata()?;
        if !metadata.is_dir() {
            return Err(denied());
        }
        Ok(Self {
            root,
            dev: metadata.dev(),
            ino: metadata.ino(),
            mode,
            global,
            trusted_workspace,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn readonly(&self, mode: WorkspaceMode) -> Self {
        let mut policy = self.clone();
        policy.mode = match mode {
            WorkspaceMode::Build => WorkspaceMode::Plan,
            other => other,
        };
        policy
    }

    pub fn mode(&self) -> WorkspaceMode {
        self.mode
    }

    /// Persist only the capability, selected mode, and decision for an explicitly handled action.
    pub fn record_decision(
        &self,
        action: &ToolAction,
        decision: Decision,
    ) -> Result<(), CremlynError> {
        if action.root != self.root || (action.dev, action.ino) != (self.dev, self.ino) {
            return Err(denied());
        }
        let capability = match action.kind {
            ActionKind::Read { .. } => "read",
            ActionKind::Shell { .. } => "shell",
            ActionKind::Patch { .. } => "patch",
            ActionKind::Network { .. } => "network",
        };
        let database = crate::store::default_db_path();
        let dir = database.parent().ok_or_else(denied)?;
        fs::create_dir_all(dir)?;
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags((OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK).bits() as i32)
            .open(dir.join("workspace-decisions.jsonl"))?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != geteuid().as_raw()
            || metadata.mode() & 0o077 != 0
        {
            return Err(denied());
        }
        flock(&file, FlockOperation::LockExclusive).map_err(io::Error::from)?;
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        let mut line = serde_json::to_vec(&serde_json::json!({
            "timestamp": timestamp, "decision": decision, "capability": capability, "mode": self.mode
        })).map_err(io::Error::other)?;
        line.push(b'\n');
        file.write_all(&line)?;
        Ok(())
    }

    pub fn resolve(&self, path: &Path, access: WorkspaceAccess) -> Result<PathBuf, CremlynError> {
        let target = if path == Path::new(".") {
            self.root.clone()
        } else {
            self.root.join(path)
        };
        let relative =
            if access == WorkspaceAccess::Read && self.may_traverse(&target) && target.is_dir() {
                target.strip_prefix(self.root()).map_err(|_| denied())?
            } else {
                self.relative(&target)?
            };
        let protection = match access {
            WorkspaceAccess::Read => FileAccess::Read,
            WorkspaceAccess::Write => FileAccess::Write,
        };
        let resolved = authorize_agent_path(&target, protection)?;
        if resolved != target {
            return Err(denied());
        }
        let mut cursor = self.root.clone();
        for component in relative {
            cursor.push(component);
            match cursor.symlink_metadata() {
                Ok(metadata) if metadata.is_symlink() => return Err(denied()),
                Ok(metadata) if metadata.is_file() && metadata.nlink() != 1 => return Err(denied()),
                Ok(_) => {}
                Err(err)
                    if err.kind() == io::ErrorKind::NotFound
                        && access == WorkspaceAccess::Write => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(target)
    }

    pub(crate) fn root_dir(&self) -> Result<File, CremlynError> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags((OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC).bits() as i32)
            .open(&self.root)?;
        let metadata = file.metadata()?;
        if (metadata.dev(), metadata.ino()) != (self.dev, self.ino) {
            return Err(denied());
        }
        Ok(file)
    }

    pub(crate) fn open(&self, path: &Path, flags: OFlags) -> Result<File, CremlynError> {
        let path = if path == Path::new(".") {
            self.root.clone()
        } else {
            self.root.join(path)
        };
        let path = path.as_path();
        let relative = if flags.contains(OFlags::DIRECTORY) && self.may_traverse(path) {
            path.strip_prefix(self.root()).map_err(|_| denied())?
        } else {
            self.relative(path)?
        };
        let root = self.root_dir()?;
        let relative = if relative.as_os_str().is_empty() {
            Path::new(".")
        } else {
            relative
        };
        let fd = openat2(
            &root,
            relative,
            flags | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
        )
        .map_err(io::Error::from)?;
        let file = File::from(fd);
        let metadata = file.metadata()?;
        if !(metadata.is_dir() || metadata.is_file() && metadata.nlink() == 1) {
            return Err(denied());
        }
        Ok(file)
    }

    pub(crate) fn may_traverse(&self, path: &Path) -> bool {
        let Ok(relative) = path.strip_prefix(&self.root) else {
            return false;
        };
        valid_relative(relative)
            && !protected_location(path)
            && [&self.global, &self.trusted_workspace]
                .into_iter()
                .all(|rules| {
                    !rules
                        .denied_paths
                        .iter()
                        .any(|prefix| relative.starts_with(prefix))
                        && rules.file_prefixes.as_ref().is_none_or(|prefixes| {
                            prefixes.iter().any(|prefix| {
                                relative.starts_with(prefix) || prefix.starts_with(relative)
                            })
                        })
                })
    }

    fn relative<'a>(&self, path: &'a Path) -> Result<&'a Path, CremlynError> {
        let relative = if path.is_absolute() {
            path.strip_prefix(&self.root).map_err(|_| denied())?
        } else {
            path
        };
        let absolute = self.root.join(relative);
        if !valid_relative(relative) || protected_location(&absolute) {
            return Err(denied());
        }
        if [&self.global, &self.trusted_workspace]
            .into_iter()
            .any(|rules| {
                rules
                    .denied_paths
                    .iter()
                    .any(|prefix| relative.starts_with(prefix))
                    || rules.file_prefixes.as_ref().is_some_and(|prefixes| {
                        !prefixes.iter().any(|prefix| relative.starts_with(prefix))
                    })
            })
        {
            return Err(denied());
        }
        Ok(relative)
    }
}

fn valid_relative(path: &Path) -> bool {
    path.components()
        .all(|component| matches!(component, Component::Normal(_)))
}

fn protected_location(path: &Path) -> bool {
    path.ancestors().any(|part| {
        is_blocked_secret_path(part)
            || part
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with(".cremlyn-edit-")
                        || matches!(
                            name.to_ascii_lowercase().as_str(),
                            ".git"
                                | ".ssh"
                                | ".aws"
                                | ".gnupg"
                                | ".netrc"
                                | ".npmrc"
                                | ".pypirc"
                                | ".docker"
                                | ".kube"
                                | ".git-credentials"
                                | ".gitconfig"
                                | ".cremlyn"
                                | "edit-journal"
                                | "credentials.toml"
                                | "workspace-policy.json"
                                | "workspace-decisions.jsonl"
                                | ".password-store"
                                | "keyrings"
                        )
                })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ActionKind {
    Read { path: PathBuf },
    Shell { cwd: PathBuf, command: String },
    Patch { paths: Vec<PathBuf>, digest: String },
    Network { destination: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolAction {
    root: PathBuf,
    dev: u64,
    ino: u64,
    kind: ActionKind,
}

impl ToolAction {
    fn new(policy: &WorkspacePolicy, kind: ActionKind) -> Self {
        Self {
            root: policy.root.clone(),
            dev: policy.dev,
            ino: policy.ino,
            kind,
        }
    }

    pub fn read(policy: &WorkspacePolicy, path: &Path) -> Result<Self, CremlynError> {
        Ok(Self::new(
            policy,
            ActionKind::Read {
                path: policy.resolve(path, WorkspaceAccess::Read)?,
            },
        ))
    }

    pub fn shell(
        policy: &WorkspacePolicy,
        cwd: &Path,
        command: &str,
    ) -> Result<Self, CremlynError> {
        if command.trim().is_empty()
            || command.len() > 32_768
            || command
                .chars()
                .any(|ch| ch != '\n' && ch != '\t' && unsafe_display_char(ch))
        {
            return Err(denied());
        }
        let cwd = if cwd == policy.root() && policy.may_traverse(cwd) {
            policy.root_dir()?;
            cwd.to_owned()
        } else {
            policy.resolve(cwd, WorkspaceAccess::Read)?
        };
        if !cwd.is_dir()
            || cwd
                .to_str()
                .is_none_or(|text| text.chars().any(unsafe_display_char))
        {
            return Err(denied());
        }
        Ok(Self::new(
            policy,
            ActionKind::Shell {
                cwd,
                command: command.to_owned(),
            },
        ))
    }

    pub(crate) fn patch(policy: &WorkspacePolicy, paths: Vec<PathBuf>, digest: String) -> Self {
        Self::new(policy, ActionKind::Patch { paths, digest })
    }

    pub fn network(policy: &WorkspacePolicy, destination: String) -> Self {
        Self::new(policy, ActionKind::Network { destination })
    }

    pub fn shell_arguments(&self) -> Option<(&Path, &str)> {
        match &self.kind {
            ActionKind::Shell { cwd, command } => Some((cwd, command)),
            _ => None,
        }
    }
}

pub fn evaluate_action(policy: &WorkspacePolicy, action: &ToolAction) -> Decision {
    if action.root != policy.root
        || (action.dev, action.ino) != (policy.dev, policy.ino)
        || policy.root_dir().is_err()
    {
        return Decision::Deny;
    }
    match &action.kind {
        ActionKind::Read { path } if policy.resolve(path, WorkspaceAccess::Read).is_ok() => {
            Decision::Allow
        }
        ActionKind::Shell { cwd, command }
            if policy.mode == WorkspaceMode::Build
                && !geteuid().is_root()
                && policy.may_traverse(cwd)
                && (cwd == policy.root() || policy.resolve(cwd, WorkspaceAccess::Read).is_ok())
                && [&policy.global, &policy.trusted_workspace]
                    .into_iter()
                    .all(|rules| {
                        !rules.denied_commands.contains(command)
                            && rules
                                .allowed_commands
                                .as_ref()
                                .is_none_or(|allowed| allowed.contains(command))
                    }) =>
        {
            Decision::Ask
        }
        ActionKind::Patch { paths, .. }
            if policy.mode == WorkspaceMode::Build
                && !geteuid().is_root()
                && !paths.is_empty()
                && paths
                    .iter()
                    .all(|path| policy.resolve(path, WorkspaceAccess::Write).is_ok()) =>
        {
            Decision::Ask
        }
        ActionKind::Network { destination }
            if valid_destination(destination) && policy.permits_network(destination) =>
        {
            Decision::Allow
        }
        _ => Decision::Deny,
    }
}

impl WorkspacePolicy {
    fn permits_network(&self, destination: &str) -> bool {
        let rules = [&self.global, &self.trusted_workspace];
        let explicitly_allowed = rules.iter().any(|rules| {
            rules
                .allowed_https_destinations
                .as_ref()
                .is_some_and(|allowed| allowed.iter().any(|url| url == destination))
        });
        explicitly_allowed
            && rules.iter().all(|rules| {
                !rules
                    .denied_https_destinations
                    .iter()
                    .any(|url| url == destination)
                    && rules
                        .allowed_https_destinations
                        .as_ref()
                        .is_none_or(|allowed| allowed.iter().any(|url| url == destination))
            })
    }
}

fn valid_destination(destination: &str) -> bool {
    if destination.contains(['#', '\n', '\r']) {
        return false;
    }
    destination.parse::<ureq::http::Uri>().is_ok_and(|uri| {
        uri.scheme_str() == Some("https")
            && uri
                .authority()
                .is_some_and(|authority| !authority.as_str().contains('@'))
    })
}

#[derive(Debug)]
pub struct ApprovedAction(ToolAction);

impl ApprovedAction {
    /// Called by the frontend after affirmative user confirmation of the shown action.
    pub fn approve(policy: &WorkspacePolicy, action: &ToolAction) -> Result<Self, CremlynError> {
        if evaluate_action(policy, action) != Decision::Ask {
            return Err(denied());
        }
        Ok(Self(action.clone()))
    }

    pub(crate) fn consume(
        self,
        policy: &WorkspacePolicy,
        action: &ToolAction,
    ) -> Result<(), CremlynError> {
        if self.0 != *action || evaluate_action(policy, action) != Decision::Ask {
            return Err(denied());
        }
        Ok(())
    }
}

pub(super) fn unsafe_display_char(ch: char) -> bool {
    ch.is_control()
        || matches!(ch, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub(crate) fn denied() -> CremlynError {
    CremlynError::Ai("workspace policy denied the action".into())
}
