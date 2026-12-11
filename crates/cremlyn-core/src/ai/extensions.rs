//! Explicitly loaded skill instructions and user-configured hook definitions.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::protected_paths::{FileAccess, authorize_agent_path, read_agent_file};
use super::redact_secrets;
use crate::error::CremlynError;

const MAX_SKILL_BYTES: u64 = 64 * 1024;
const MAX_HOOK_SECONDS: u64 = 120;
const MAX_HOOK_ARGS: usize = 32;
const MAX_HOOK_ARG_BYTES: usize = 4096;

fn invalid(message: &str) -> CremlynError {
    CremlynError::Ai(message.into())
}

pub(super) fn valid_extension_name(name: &str, maximum: usize) -> bool {
    !name.is_empty()
        && name.len() <= maximum
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Markdown instructions for an explicitly selected skill. Instruction text never
/// registers tools, grants privileges, or becomes hook configuration.
pub struct SkillSpec {
    name: String,
    description: String,
    instructions: String,
}

impl SkillSpec {
    /// Load an explicitly selected user skill.
    pub fn load_user(path: &Path) -> Result<Self, CremlynError> {
        let source = read_agent_file(path, MAX_SKILL_BYTES)?;
        Self::parse(&source)
    }

    /// Load a skill within an already trusted workspace root.
    pub fn load_workspace(path: &Path, trusted_root: &Path) -> Result<Self, CremlynError> {
        let root = authorize_agent_path(trusted_root, FileAccess::Read)?;
        if !root.is_dir() {
            return Err(invalid("trusted skill root must be a directory"));
        }
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        };
        let path = authorize_agent_path(&candidate, FileAccess::Read)?;
        if !path.starts_with(&root) {
            return Err(invalid("skill path is outside the trusted workspace"));
        }
        Self::load_user(&path)
    }

    /// Parse Markdown with a minimal front matter containing single-line
    /// `name` and `description` fields.
    pub fn parse(source: &str) -> Result<Self, CremlynError> {
        let invalid_header =
            || invalid("skill requires name and description in its Markdown front matter");
        if source.len() > MAX_SKILL_BYTES as usize {
            return Err(invalid("skill exceeds 64 KiB"));
        }
        let mut lines = source.lines();
        if lines.next() != Some("---") {
            return Err(invalid_header());
        }
        let mut name = None;
        let mut description: Option<&str> = None;
        for line in lines.by_ref() {
            if line == "---" {
                let name = name.ok_or_else(invalid_header)?;
                let description = description.ok_or_else(invalid_header)?;
                let body = lines.collect::<Vec<_>>().join("\n");
                if body.trim().is_empty() {
                    return Err(invalid("skill requires Markdown instructions"));
                }
                let clean = redact_secrets(&body).text;
                if clean.len() > MAX_SKILL_BYTES as usize {
                    return Err(invalid("redacted skill exceeds 64 KiB"));
                }
                return Ok(Self {
                    name,
                    description: redact_secrets(description).text,
                    instructions: clean,
                });
            }
            let (key, value) = line.split_once(':').ok_or_else(invalid_header)?;
            let value = value.trim();
            match key.trim() {
                "name" if name.is_none() && valid_extension_name(value, 48) => {
                    name = Some(value.to_ascii_lowercase());
                }
                "description"
                    if description.is_none()
                        && !value.is_empty()
                        && value.len() <= 512
                        && !value.chars().any(char::is_control) =>
                {
                    description = Some(value);
                }
                _ => return Err(invalid_header()),
            }
        }
        Err(invalid_header())
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    pub fn instructions(&self) -> &str {
        &self.instructions
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    BeforeTurn,
    AfterPatch,
    AfterTurn,
}

/// A fixed command selected in user configuration. Execute only via the
/// authorized workspace runner with a clean environment and the stored timeout.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookConfig {
    pub event: HookEvent,
    pub program: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    pub timeout_seconds: u64,
}

impl HookConfig {
    pub fn validate(&self) -> Result<Duration, CremlynError> {
        if !(1..=MAX_HOOK_SECONDS).contains(&self.timeout_seconds) {
            return Err(invalid("hook timeout must be between 1 and 120 seconds"));
        }
        validate_fixed_command(&self.program, &self.args)?;
        Ok(Duration::from_secs(self.timeout_seconds))
    }
}

pub(super) fn validate_fixed_command(program: &Path, args: &[String]) -> Result<(), CremlynError> {
    if !program.is_absolute()
        || program.as_os_str().as_encoded_bytes().contains(&0)
        || args.len() > MAX_HOOK_ARGS
        || args
            .iter()
            .any(|arg| arg.len() > MAX_HOOK_ARG_BYTES || arg.contains('\0'))
    {
        return Err(invalid(
            "extension command requires an absolute executable and bounded fixed arguments",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_skill_metadata_and_keeps_executable_words_as_text() -> Result<(), CremlynError> {
        let skill = SkillSpec::parse(
            "---\nname: Validate\ndescription: Check workspace\n---\n# Guide\nRun the formatter only with approval.",
        )?;
        assert_eq!(skill.name(), "validate");
        assert_eq!(skill.description(), "Check workspace");
        assert!(skill.instructions().contains("only with approval"));
        assert!(SkillSpec::parse("---\nname: x\ndescription: x\nhook: run\n---\nbody").is_err());
        assert!(SkillSpec::parse("---\nname: ../../escape\ndescription: x\n---\nbody").is_err());
        Ok(())
    }

    #[test]
    fn accepts_only_fixed_bounded_hook_commands() {
        let mut hook = HookConfig {
            event: HookEvent::AfterPatch,
            program: PathBuf::from("/usr/bin/cargo"),
            args: vec!["fmt".into(), "--check".into()],
            timeout_seconds: 30,
        };
        assert!(hook.validate().is_ok());
        hook.timeout_seconds = 0;
        assert!(hook.validate().is_err());
        hook.timeout_seconds = 30;
        hook.program = PathBuf::from("cargo");
        assert!(hook.validate().is_err());
    }
}
