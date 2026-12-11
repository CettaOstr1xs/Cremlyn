//! Isolated Linux subprocesses for explicitly selected workspaces.

use std::fs::{self, DirBuilder, File};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::OFlags;
use rustix::process::{Pid, Signal, kill_process_group};

use super::policy::{ApprovedAction, ToolAction, WorkspacePolicy, denied};
use crate::error::CremlynError;

const BWRAP: &str = "/usr/bin/bwrap";
const GUEST_ROOT: &str = "/workspace";
const MAX_FILES: usize = 50_000;
const MAX_WORKSPACE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_OUTPUT: usize = 256 * 1024;
const MAX_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug)]
pub struct WorkspaceSandbox {
    backend: PathBuf,
}

#[derive(Debug)]
pub struct SandboxOutput {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

impl WorkspaceSandbox {
    pub fn discover() -> Result<Self, CremlynError> {
        Self::discover_backend(PathBuf::from(BWRAP))
    }

    fn discover_backend(backend: PathBuf) -> Result<Self, CremlynError> {
        if !backend.is_file() {
            return Err(unavailable("Bubblewrap is missing (/usr/bin/bwrap)"));
        }
        let mut probe = base_command(&backend);
        probe.args(["--", "/usr/bin/true"]);
        let result = capture(probe, Duration::from_secs(5), || false)
            .map_err(|err| unavailable(&err.to_string()))?;
        if !result.status.success() {
            let reason = result.stderr.trim();
            return Err(unavailable(if reason.is_empty() {
                "namespace setup failed"
            } else {
                reason
            }));
        }
        Ok(Self { backend })
    }

    pub fn run_shell(
        &self,
        policy: &WorkspacePolicy,
        action: &ToolAction,
        approval: ApprovedAction,
        timeout: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<SandboxOutput, CremlynError> {
        approval.consume(policy, action)?;
        let (cwd, command) = action.shell_arguments().ok_or_else(denied)?;
        let relative = cwd.strip_prefix(policy.root()).map_err(|_| denied())?;
        let snapshot = snapshot(policy, &cancelled)?;
        let mut process = self.workspace_command(&snapshot, relative);
        process.args([
            "--",
            "/usr/bin/bash",
            "--noprofile",
            "--norc",
            "-c",
            command,
        ]);
        capture(process, timeout, cancelled)
    }

    /// Run a local operator-configured hook using the same isolated, read-only workspace.
    pub fn run_fixed_program(
        &self,
        policy: &WorkspacePolicy,
        executable: &Path,
        arguments: &[String],
        timeout: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<SandboxOutput, CremlynError> {
        let (command, _snapshot) =
            self.workspace_program(policy, executable, arguments, &cancelled)?;
        capture(command, timeout, cancelled)
    }

    pub(crate) fn language_server(
        &self,
        policy: &WorkspacePolicy,
        executable: &Path,
        arguments: &[String],
    ) -> Result<(Child, PrivateDirectory), CremlynError> {
        let (mut command, snapshot) =
            self.workspace_program(policy, executable, arguments, &|| false)?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Ok((command.spawn()?, snapshot))
    }

    pub(crate) fn workspace_program(
        &self,
        policy: &WorkspacePolicy,
        executable: &Path,
        arguments: &[String],
        cancelled: &impl Fn() -> bool,
    ) -> Result<(Command, PrivateDirectory), CremlynError> {
        // The executable and arguments come from operator configuration.
        if !executable.is_absolute()
            || arguments.len() > 64
            || arguments
                .iter()
                .any(|arg| arg.len() > 4096 || arg.contains('\0'))
        {
            return Err(denied());
        }
        let executable = executable.canonicalize()?;
        let source = fs::OpenOptions::new()
            .read(true)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC).bits() as i32)
            .open(&executable)?;
        if !source.metadata()?.is_file() || source.metadata()?.permissions().mode() & 0o111 == 0 {
            return Err(unavailable(
                "configured program is not an executable regular file",
            ));
        }
        let snapshot = snapshot(policy, cancelled)?;
        let mut command = self.workspace_command(&snapshot, Path::new(""));
        if executable.starts_with("/usr/bin") {
            command.arg("--").arg(executable);
        } else {
            let binary = snapshot.0.join("program");
            let mut destination = File::create(&binary)?;
            let size = io::copy(&mut source.take(128 * 1024 * 1024 + 1), &mut destination)?;
            if size > 128 * 1024 * 1024 {
                return Err(unavailable("configured program exceeds 128 MiB"));
            }
            destination.set_permissions(fs::Permissions::from_mode(0o755))?;
            command
                .arg("--ro-bind")
                .arg(binary)
                .args(["/program", "--", "/program"]);
        }
        command.args(arguments);
        Ok((command, snapshot))
    }

    fn workspace_command(&self, snapshot: &PrivateDirectory, relative: &Path) -> Command {
        let mut command = base_command(&self.backend);
        command
            .arg("--ro-bind")
            .arg(snapshot.0.join("project"))
            .arg(GUEST_ROOT)
            .arg("--chdir")
            .arg(Path::new(GUEST_ROOT).join(relative));
        command
    }
}

fn base_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command.env_clear().current_dir("/").process_group(0);
    command.args([
        "--unshare-user",
        "--uid",
        "65534",
        "--gid",
        "65534",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-net",
        "--unshare-cgroup",
        "--disable-userns",
        "--new-session",
        "--die-with-parent",
        "--cap-drop",
        "ALL",
        "--clearenv",
        "--setenv",
        "PATH",
        "/usr/bin",
        "--setenv",
        "HOME",
        "/tmp",
        "--setenv",
        "TMPDIR",
        "/tmp",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--setenv",
        "XDG_CACHE_HOME",
        "/tmp/cache",
        "--setenv",
        "CARGO_TARGET_DIR",
        "/tmp/target",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--size",
        "134217728",
        "--tmpfs",
        "/tmp",
        "--ro-bind",
        "/usr/bin",
        "/usr/bin",
        "--ro-bind",
        "/usr/lib64",
        "/usr/lib64",
        "--ro-bind",
        "/usr/lib",
        "/usr/lib",
        "--ro-bind",
        "/usr/share",
        "/usr/share",
        "--symlink",
        "usr/bin",
        "/bin",
        "--symlink",
        "usr/lib64",
        "/lib64",
        "--symlink",
        "usr/lib",
        "/lib",
        "--chdir",
        "/tmp",
    ]);
    command
}

pub(crate) struct PrivateDirectory(PathBuf);

impl PrivateDirectory {
    pub(crate) fn create(parent: &Path, prefix: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        for _ in 0..32 {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("{prefix}-{}-{now}-{id}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::other(
            "could not allocate a private workspace directory",
        ))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn snapshot(
    policy: &WorkspacePolicy,
    cancelled: &impl Fn() -> bool,
) -> Result<PrivateDirectory, CremlynError> {
    let directory = PrivateDirectory::create(Path::new("/tmp"), "cremlyn-workspace")?;
    let project = directory.0.join("project");
    fs::create_dir(&project)?;
    fs::set_permissions(&project, fs::Permissions::from_mode(0o755))?;
    copy_directory(policy, policy.root(), &project, &mut (0, 0), cancelled)?;
    Ok(directory)
}

fn copy_directory(
    policy: &WorkspacePolicy,
    source: &Path,
    target: &Path,
    count: &mut (usize, u64),
    cancelled: &impl Fn() -> bool,
) -> Result<(), CremlynError> {
    if source
        .strip_prefix(policy.root())
        .map_err(|_| denied())?
        .components()
        .count()
        > 64
    {
        return Err(unavailable(
            "workspace snapshot exceeds 64 directory levels",
        ));
    }
    let directory = policy.open(source, OFlags::RDONLY | OFlags::DIRECTORY)?;
    for entry in fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))? {
        if cancelled() {
            return Err(CremlynError::Ai("workspace command cancelled".into()));
        }
        count.0 += 1;
        if count.0 > MAX_FILES {
            return Err(unavailable("workspace snapshot exceeds 50,000 entries"));
        }
        let entry = entry?;
        let name = entry.file_name();
        let path = source.join(&name);
        let destination = target.join(&name);
        if !policy.may_traverse(&path) || name == "target" || name == "node_modules" {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            fs::create_dir(&destination)?;
            fs::set_permissions(&destination, fs::Permissions::from_mode(0o755))?;
            copy_directory(policy, &path, &destination, count, cancelled)?;
        } else if kind.is_file()
            && policy
                .resolve(&path, super::policy::WorkspaceAccess::Read)
                .is_ok()
        {
            let file = policy.open(&path, OFlags::RDONLY)?;
            if !file.metadata()?.is_file() {
                return Err(denied());
            }
            let execute = file.metadata()?.permissions().mode() & 0o111 != 0;
            let mut output = File::create(&destination)?;
            count.1 += io::copy(
                &mut file.take(MAX_WORKSPACE_BYTES - count.1 + 1),
                &mut output,
            )?;
            if count.1 > MAX_WORKSPACE_BYTES {
                return Err(unavailable("workspace snapshot exceeds 128 MiB"));
            }
            output.set_permissions(fs::Permissions::from_mode(if execute {
                0o755
            } else {
                0o644
            }))?;
        }
    }
    Ok(())
}

pub(crate) fn capture(
    mut command: Command,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
) -> Result<SandboxOutput, CremlynError> {
    if cancelled() {
        return Err(CremlynError::Ai("workspace command cancelled".into()));
    }
    let mut child = command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| unavailable("could not open stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| unavailable("could not open stderr"))?;
    let out = thread::spawn(move || limited_output(stdout));
    let err = thread::spawn(move || limited_output(stderr));
    let started = Instant::now();
    let status = loop {
        let reason = if cancelled() {
            Some("workspace command cancelled")
        } else if started.elapsed() >= timeout.min(MAX_TIMEOUT) {
            Some("workspace command timed out")
        } else {
            None
        };
        if let Some(reason) = reason {
            stop(&mut child);
            return Err(CremlynError::Ai(reason.into()));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(15)),
            Err(err) => {
                stop(&mut child);
                return Err(err.into());
            }
        }
    };
    // A background process with inherited pipes must not hold up a completed command.
    while !out.is_finished() || !err.is_finished() {
        if cancelled() || started.elapsed() >= timeout.min(MAX_TIMEOUT) {
            return Err(CremlynError::Ai(
                "workspace output collection stopped".into(),
            ));
        }
        thread::sleep(Duration::from_millis(15));
    }
    let (stdout, out_truncated) = out
        .join()
        .map_err(|_| io::Error::other("stdout worker failed"))??;
    let (stderr, err_truncated) = err
        .join()
        .map_err(|_| io::Error::other("stderr worker failed"))??;
    Ok(SandboxOutput {
        status,
        stdout,
        stderr,
        truncated: out_truncated || err_truncated,
    })
}

pub(crate) fn stop(child: &mut Child) {
    // The outer group and the sandbox's PID namespace cover shell descendants, including new sessions.
    let _ = kill_process_group(Pid::from_child(child), Signal::Kill);
    let _ = child.kill();
    let _ = child.wait();
}

fn limited_output(mut reader: impl Read) -> io::Result<(String, bool)> {
    let mut output = Vec::new();
    (&mut reader)
        .take((MAX_OUTPUT + 1) as u64)
        .read_to_end(&mut output)?;
    let truncated = output.len() > MAX_OUTPUT;
    output.truncate(MAX_OUTPUT);
    io::copy(&mut reader, &mut io::sink())?;
    Ok((String::from_utf8_lossy(&output).into_owned(), truncated))
}

fn unavailable(reason: &str) -> CremlynError {
    CremlynError::Ai(format!("workspace sandbox is unavailable: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::policy::WorkspaceMode;
    use std::os::unix::fs::symlink;

    #[test]
    fn snapshot_excludes_secrets_symlinks_and_hardlinks() -> Result<(), CremlynError> {
        let fixture = PrivateDirectory::create(Path::new("/tmp"), "cremlyn-snapshot-test")?;
        fs::write(fixture.path().join("main.rs"), "source")?;
        fs::write(fixture.path().join(".env"), "secret")?;
        symlink(".env", fixture.path().join("indirect"))?;
        fs::hard_link(fixture.path().join(".env"), fixture.path().join("hardlink"))?;
        let policy = WorkspacePolicy::new(fixture.path(), WorkspaceMode::Plan)?;
        let result = snapshot(&policy, &|| false)?;
        let project = result.path().join("project");
        assert_eq!(fs::read_to_string(project.join("main.rs"))?, "source");
        for path in [".env", "indirect", "hardlink"] {
            assert!(!project.join(path).exists());
        }
        Ok(())
    }

    #[test]
    fn missing_sandbox_backend_fails_closed() {
        assert!(
            WorkspaceSandbox::discover_backend(PathBuf::from("/nonexistent/cremlyn-bwrap"))
                .is_err()
        );
    }

    #[test]
    fn cancellation_reaps_fixture_process_group() {
        let started = Instant::now();
        let mut fixture = Command::new("/usr/bin/bash");
        fixture.args(["--noprofile", "--norc", "-c", "sleep 30 & wait"]);
        let result = capture(fixture, Duration::from_secs(10), || {
            started.elapsed() >= Duration::from_millis(80)
        });
        assert!(matches!(result, Err(CremlynError::Ai(message)) if message.contains("cancelled")));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    #[ignore = "requires usable Linux user and network namespaces on Fedora"]
    fn live_sandbox_filters_secrets_and_uses_a_private_network_namespace()
    -> Result<(), CremlynError> {
        let fixture = PrivateDirectory::create(Path::new("/tmp"), "cremlyn-bwrap-test")?;
        fs::write(fixture.path().join(".env"), "hidden")?;
        fs::write(fixture.path().join("visible.txt"), "visible")?;
        let host_network_namespace = fs::read_link("/proc/self/ns/net")?;
        let policy = WorkspacePolicy::new(fixture.path(), WorkspaceMode::Build)?;
        let action = ToolAction::shell(
            &policy,
            policy.root(),
            "test ! -e .env && test -f visible.txt && test ! -w visible.txt && test -w /tmp && readlink /proc/self/ns/net",
        )?;
        let sandbox = WorkspaceSandbox::discover()?;
        let approval = ApprovedAction::approve(&policy, &action)?;
        let result =
            sandbox.run_shell(&policy, &action, approval, Duration::from_secs(10), || {
                false
            })?;
        assert!(result.status.success(), "{}", result.stderr);
        assert_ne!(result.stdout.trim(), host_network_namespace.as_os_str());
        Ok(())
    }

    #[test]
    fn isolated_output_is_bounded() -> io::Result<()> {
        let bytes = vec![b'x'; MAX_OUTPUT + 30];
        let (output, truncated) = limited_output(bytes.as_slice())?;
        assert_eq!(output.len(), MAX_OUTPUT);
        assert!(truncated);
        Ok(())
    }
}
