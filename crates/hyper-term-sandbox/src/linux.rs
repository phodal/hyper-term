use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use hyper_term_core::{
    SandboxCompileRequest, SandboxError, SandboxLaunchPlan, SandboxLauncher,
    canonicalize_sandbox_profile, canonicalize_terminal_command, sandbox_profile_digest,
    terminal_action_digest,
};
#[cfg(target_os = "linux")]
use hyper_term_protocol::{
    Actor, OperationId, SandboxEnvironmentPolicy, SandboxFileSystemPolicy, SandboxPlatformPolicy,
    SandboxProcessPolicy, SandboxResourceLimits,
};
use hyper_term_protocol::{
    CompiledSandboxProfile, SandboxBackendKind, SandboxEnforcement, SandboxLifetime,
    SandboxNetworkPolicy, SandboxPathAccess, SandboxPathRule, SandboxProfile, TerminalCommand,
};

pub const LINUX_BUBBLEWRAP_EXECUTABLE: &str = "/usr/bin/bwrap";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BubblewrapMount {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub access: SandboxPathAccess,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BubblewrapCompilation {
    pub launch_plan: SandboxLaunchPlan,
    pub mounts: Vec<BubblewrapMount>,
    pub denied_paths: Vec<PathBuf>,
}

/// Strict Linux Tier 1 compiler for the subset bubblewrap can enforce without
/// a privileged helper or inherited file descriptors.
///
/// It intentionally rejects proxy-only networking, resource limits, and
/// executable allowlists. Those contracts require a reviewed proxy bridge,
/// cgroup/seccomp supervisor, and executable mediation rather than a shared-net
/// or policy-label fallback.
#[derive(Clone, Copy, Debug, Default)]
pub struct LinuxBubblewrapLauncher;

impl LinuxBubblewrapLauncher {
    pub fn compile_inspectable(
        &self,
        request: &SandboxCompileRequest,
    ) -> Result<BubblewrapCompilation, SandboxError> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = request;
            Err(backend_error(
                "Linux bubblewrap is unavailable on this platform",
            ))
        }
        #[cfg(target_os = "linux")]
        {
            compile_with_executable(request, Path::new(LINUX_BUBBLEWRAP_EXECUTABLE))
        }
    }

    #[cfg(test)]
    fn compile_for_test(
        request: &SandboxCompileRequest,
        executable: &Path,
    ) -> Result<BubblewrapCompilation, SandboxError> {
        compile_with_executable(request, executable)
    }
}

impl SandboxLauncher for LinuxBubblewrapLauncher {
    fn compile(&self, request: &SandboxCompileRequest) -> Result<SandboxLaunchPlan, SandboxError> {
        self.compile_inspectable(request)
            .map(|compilation| compilation.launch_plan)
    }
}

#[cfg(target_os = "linux")]
pub fn probe_linux_bubblewrap() -> Result<(), SandboxError> {
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    let profile = SandboxProfile {
        profile_id: hyper_term_protocol::SandboxProfileId::AgentReadOnly,
        profile_revision: hyper_term_protocol::SANDBOX_PROFILE_REVISION,
        enforcement: SandboxEnforcement::Native,
        filesystem: SandboxFileSystemPolicy {
            rules: crate::native_runtime_read_paths()
                .into_iter()
                .map(|path| SandboxPathRule {
                    path,
                    access: SandboxPathAccess::Read,
                })
                .collect(),
        },
        network: SandboxNetworkPolicy::Offline,
        environment: SandboxEnvironmentPolicy::default(),
        platform: SandboxPlatformPolicy::default(),
        process: SandboxProcessPolicy {
            allow_child_processes: true,
            allow_any_executable: true,
            allowed_executables: Vec::new(),
        },
        resources: SandboxResourceLimits::default(),
        lifetime: SandboxLifetime::OneOperation,
        additional_permissions: Default::default(),
    };
    let plan = LinuxBubblewrapLauncher.compile(&SandboxCompileRequest {
        operation_id: OperationId::new(),
        operation_revision: 1,
        actor: Actor::System,
        command: TerminalCommand {
            program: "/usr/bin/true".into(),
            args: Vec::new(),
            cwd: Some(PathBuf::from("/usr")),
            env: BTreeMap::new(),
        },
        profile,
    })?;
    let mut command = Command::new(&plan.command.program);
    command
        .args(&plan.command.args)
        .env_clear()
        .envs(&plan.command.env)
        .current_dir(plan.command.cwd.as_ref().expect("probe cwd"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = command
        .spawn()
        .map_err(|error| backend_error(format!("cannot start bubblewrap probe: {error}")))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(backend_error(format!(
                    "bubblewrap capability probe exited with {status}"
                )));
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let process_group = -(child.id() as i32);
                // SAFETY: the process group contains only the probe created above.
                unsafe { libc::kill(process_group, libc::SIGKILL) };
                let _ = child.kill();
                let _ = child.wait();
                return Err(backend_error("bubblewrap capability probe timed out"));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(backend_error(format!(
                    "cannot inspect bubblewrap capability probe: {error}"
                )));
            }
        }
    }
}

fn compile_with_executable(
    request: &SandboxCompileRequest,
    bubblewrap_executable: &Path,
) -> Result<BubblewrapCompilation, SandboxError> {
    if request.operation_revision == 0 {
        return Err(backend_error("operation revision must be non-zero"));
    }
    validate_supported_contract(&request.profile)?;
    let bubblewrap_executable = resolve_regular_file(bubblewrap_executable, "bubblewrap")?;
    validate_launcher_permissions(&bubblewrap_executable)?;

    let command = resolve_command(&request.command)?;
    let (profile, aliases) = resolve_profile(&request.profile)?;
    let (mounts, denied_paths) = compile_mounts(&profile, aliases)?;
    ensure_command_is_visible(&command, &mounts, &denied_paths)?;
    let profile_digest = sandbox_profile_digest(&profile)?;
    let action_digest = terminal_action_digest(&command)?;
    let environment = merged_environment(&profile, &command)?;

    let mut args = vec![
        "--die-with-parent".into(),
        "--new-session".into(),
        "--unshare-user".into(),
        "--disable-userns".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-uts".into(),
        "--unshare-cgroup".into(),
        "--unshare-net".into(),
        "--cap-drop".into(),
        "ALL".into(),
        "--hostname".into(),
        "hyper-term".into(),
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
    ];
    for mount in &mounts {
        args.push(
            match mount.access {
                SandboxPathAccess::Read => "--ro-bind",
                SandboxPathAccess::Write => "--bind",
                SandboxPathAccess::Deny => unreachable!("denied paths are compiled separately"),
            }
            .into(),
        );
        args.push(path_text(&mount.source)?);
        args.push(path_text(&mount.destination)?);
    }
    for path in &denied_paths {
        let metadata = fs::metadata(path).map_err(|error| {
            backend_error(format!(
                "cannot inspect denied sandbox path {}: {error}",
                path.display()
            ))
        })?;
        if metadata.is_dir() {
            args.extend(["--perms".into(), "0000".into(), "--tmpfs".into()]);
            args.push(path_text(path)?);
        } else if metadata.is_file() {
            args.extend(["--ro-bind".into(), "/dev/null".into()]);
            args.push(path_text(path)?);
        } else {
            return Err(backend_error(format!(
                "denied sandbox path {} is not a regular file or directory",
                path.display()
            )));
        }
    }
    args.push("--chdir".into());
    args.push(path_text(command.cwd.as_deref().expect("resolved cwd"))?);
    args.push("--".into());
    args.push(command.program.clone());
    args.extend(command.args.clone());

    Ok(BubblewrapCompilation {
        launch_plan: SandboxLaunchPlan {
            command: TerminalCommand {
                program: path_text(&bubblewrap_executable)?,
                args,
                cwd: command.cwd.clone(),
                env: environment,
            },
            compiled: CompiledSandboxProfile {
                backend: SandboxBackendKind::LinuxBubblewrap,
                enforced: true,
                profile,
                profile_digest,
                action_digest,
            },
            clear_environment: true,
        },
        mounts,
        denied_paths,
    })
}

fn validate_supported_contract(profile: &SandboxProfile) -> Result<(), SandboxError> {
    if profile.enforcement != SandboxEnforcement::Native {
        return Err(backend_error(
            "bubblewrap implements native operation isolation, not isolated tasks",
        ));
    }
    if profile.lifetime != SandboxLifetime::OneOperation
        && profile.lifetime != SandboxLifetime::OneTask
    {
        return Err(backend_error(
            "bubblewrap does not support the requested sandbox lifetime",
        ));
    }
    if !matches!(profile.network, SandboxNetworkPolicy::Offline) {
        return Err(backend_error(
            "Linux proxy-only isolation requires a reviewed host-to-namespace proxy bridge",
        ));
    }
    if !profile.platform.is_empty() {
        return Err(backend_error(
            "macOS platform capabilities cannot be compiled for Linux",
        ));
    }
    if !profile.additional_permissions.is_empty() {
        return Err(backend_error(
            "additional permissions must be composed by the permission broker before Bubblewrap compilation",
        ));
    }
    if profile.resources.wall_time_ms.is_some()
        || profile.resources.max_cpu_time_ms.is_some()
        || profile.resources.max_memory_bytes.is_some()
        || profile.resources.max_disk_bytes.is_some()
        || profile.resources.max_processes.is_some()
        || profile.resources.max_open_files.is_some()
        || profile.resources.max_output_bytes.is_some()
    {
        return Err(backend_error(
            "Linux resource limits require the supervised cgroup launcher",
        ));
    }
    if !profile.process.allow_child_processes || !profile.process.allow_any_executable {
        return Err(backend_error(
            "Linux executable or child-process restrictions require the seccomp execution supervisor",
        ));
    }
    if !profile.process.allowed_executables.is_empty() {
        return Err(backend_error(
            "bubblewrap cannot claim an executable allowlist without execution mediation",
        ));
    }
    Ok(())
}

fn resolve_command(command: &TerminalCommand) -> Result<TerminalCommand, SandboxError> {
    let mut command = canonicalize_terminal_command(command)?;
    command.program = path_text(&resolve_regular_file(
        Path::new(&command.program),
        "sandbox executable",
    )?)?;
    let cwd = command
        .cwd
        .as_deref()
        .ok_or_else(|| backend_error("sandboxed commands require an explicit working directory"))?;
    command.cwd = Some(resolve_directory(cwd, "sandbox working directory")?);
    Ok(command)
}

fn resolve_profile(
    profile: &SandboxProfile,
) -> Result<(SandboxProfile, Vec<BubblewrapMount>), SandboxError> {
    let mut profile = canonicalize_sandbox_profile(profile)?;
    let mut rules = BTreeMap::<PathBuf, SandboxPathAccess>::new();
    let mut aliases = Vec::new();
    for rule in &profile.filesystem.rules {
        let source = if rule.access == SandboxPathAccess::Deny {
            resolve_existing_path(&rule.path, "denied sandbox path")?
        } else {
            resolve_existing_path(&rule.path, "sandbox path")?
        };

        if source != rule.path && is_native_runtime_alias(&rule.path, rule.access) {
            aliases.push(BubblewrapMount {
                source: source.clone(),
                destination: rule.path.clone(),
                access: rule.access,
            });
        }
        rules
            .entry(source)
            .and_modify(|access| *access = effective_access(*access, rule.access))
            .or_insert(rule.access);
    }
    profile.filesystem.rules = rules
        .into_iter()
        .map(|(path, access)| SandboxPathRule { path, access })
        .collect();
    Ok((profile, aliases))
}

fn compile_mounts(
    profile: &SandboxProfile,
    aliases: Vec<BubblewrapMount>,
) -> Result<(Vec<BubblewrapMount>, Vec<PathBuf>), SandboxError> {
    let mut mounts = aliases;
    let mut denied = Vec::new();
    for rule in &profile.filesystem.rules {
        if rule.access == SandboxPathAccess::Deny {
            denied.push(rule.path.clone());
        } else {
            mounts.push(BubblewrapMount {
                source: rule.path.clone(),
                destination: rule.path.clone(),
                access: rule.access,
            });
        }
    }
    mounts.sort_by(|left, right| {
        path_depth(&left.destination)
            .cmp(&path_depth(&right.destination))
            .then_with(|| left.destination.cmp(&right.destination))
    });
    denied.sort_by(|left, right| {
        path_depth(left)
            .cmp(&path_depth(right))
            .then_with(|| left.cmp(right))
    });
    let alias_denials = denied
        .iter()
        .flat_map(|denied_path| {
            mounts.iter().filter_map(move |mount| {
                denied_path
                    .strip_prefix(&mount.source)
                    .ok()
                    .map(|suffix| mount.destination.join(suffix))
                    .filter(|alias_path| alias_path != denied_path)
            })
        })
        .collect::<Vec<_>>();
    denied.extend(alias_denials);
    denied.sort_by(|left, right| {
        path_depth(left)
            .cmp(&path_depth(right))
            .then_with(|| left.cmp(right))
    });
    denied.dedup();
    for denied_path in &denied {
        if !mounts
            .iter()
            .any(|mount| denied_path.starts_with(&mount.destination))
        {
            return Err(backend_error(format!(
                "denied path {} has no visible parent and cannot affect the compiled namespace",
                denied_path.display()
            )));
        }
    }
    Ok((mounts, denied))
}

fn is_native_runtime_alias(path: &Path, access: SandboxPathAccess) -> bool {
    access == SandboxPathAccess::Read
        && matches!(path.to_str(), Some("/bin" | "/sbin" | "/lib" | "/lib64"))
}

fn ensure_command_is_visible(
    command: &TerminalCommand,
    mounts: &[BubblewrapMount],
    denied: &[PathBuf],
) -> Result<(), SandboxError> {
    for required in [
        Path::new(&command.program),
        command.cwd.as_deref().expect("resolved cwd"),
    ] {
        if !mounts
            .iter()
            .any(|mount| required.starts_with(&mount.destination))
            || denied.iter().any(|path| required.starts_with(path))
        {
            return Err(backend_error(format!(
                "sandbox command path {} is not visible in the compiled namespace",
                required.display()
            )));
        }
    }
    Ok(())
}

fn merged_environment(
    profile: &SandboxProfile,
    command: &TerminalCommand,
) -> Result<BTreeMap<String, String>, SandboxError> {
    let mut environment = profile.environment.variables.clone();
    for (key, value) in &command.env {
        if let Some(profile_value) = environment.get(key)
            && profile_value != value
        {
            return Err(backend_error(format!(
                "command environment conflicts with sandbox-owned variable {key}"
            )));
        }
        environment.insert(key.clone(), value.clone());
    }
    Ok(environment)
}

fn resolve_existing_path(path: &Path, label: &str) -> Result<PathBuf, SandboxError> {
    fs::canonicalize(path).map_err(|error| {
        backend_error(format!(
            "{label} {} is unavailable: {error}",
            path.display()
        ))
    })
}

fn resolve_regular_file(path: &Path, label: &str) -> Result<PathBuf, SandboxError> {
    let path = resolve_existing_path(path, label)?;
    if !fs::metadata(&path)
        .map_err(|error| backend_error(format!("cannot inspect {label}: {error}")))?
        .is_file()
    {
        return Err(backend_error(format!("{label} is not a regular file")));
    }
    Ok(path)
}

fn resolve_directory(path: &Path, label: &str) -> Result<PathBuf, SandboxError> {
    let path = resolve_existing_path(path, label)?;
    if !fs::metadata(&path)
        .map_err(|error| backend_error(format!("cannot inspect {label}: {error}")))?
        .is_dir()
    {
        return Err(backend_error(format!("{label} is not a directory")));
    }
    Ok(path)
}

fn validate_launcher_permissions(path: &Path) -> Result<(), SandboxError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(path)
            .map_err(|error| backend_error(format!("cannot inspect bubblewrap: {error}")))?
            .permissions()
            .mode();
        if mode & 0o6022 != 0 {
            return Err(backend_error(
                "bubblewrap executable must not be setuid, setgid, group-writable, or world-writable",
            ));
        }
    }
    Ok(())
}

fn path_depth(path: &Path) -> usize {
    path.components().count()
}

fn path_text(path: &Path) -> Result<String, SandboxError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| backend_error(format!("sandbox path {} is not UTF-8", path.display())))
}

fn effective_access(left: SandboxPathAccess, right: SandboxPathAccess) -> SandboxPathAccess {
    use SandboxPathAccess as Access;
    match (left, right) {
        (Access::Deny, _) | (_, Access::Deny) => Access::Deny,
        (Access::Write, _) | (_, Access::Write) => Access::Write,
        _ => Access::Read,
    }
}

fn backend_error(message: impl Into<String>) -> SandboxError {
    SandboxError::Backend(message.into())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    #[cfg(target_os = "linux")]
    use std::process::Command;

    use hyper_term_protocol::{
        Actor, OperationId, SandboxEnvironmentPolicy, SandboxFileSystemPolicy,
        SandboxPlatformPolicy, SandboxProcessPolicy, SandboxResourceLimits,
    };
    use tempfile::TempDir;

    use super::*;

    fn fixture(temp: &TempDir) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let bwrap = temp.path().join("bwrap");
        let runtime = temp.path().join("runtime");
        let workspace = temp.path().join("workspace");
        let scratch = temp.path().join("scratch");
        fs::write(&bwrap, b"fixture").unwrap();
        fs::set_permissions(&bwrap, fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir_all(runtime.join("bin")).unwrap();
        fs::create_dir_all(workspace.join(".git")).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        fs::write(runtime.join("bin/agent"), b"fixture").unwrap();
        (bwrap, runtime, workspace, scratch)
    }

    fn request(temp: &TempDir) -> (SandboxCompileRequest, PathBuf) {
        let (bwrap, runtime, workspace, scratch) = fixture(temp);
        let command = TerminalCommand {
            program: runtime.join("bin/agent").to_string_lossy().into_owned(),
            args: vec!["--fixture".into()],
            cwd: Some(workspace.clone()),
            env: BTreeMap::from([("PATH".into(), "/runtime/bin".into())]),
        };
        let profile = SandboxProfile {
            profile_id: hyper_term_protocol::SandboxProfileId::AgentWorkspace,
            profile_revision: hyper_term_protocol::SANDBOX_PROFILE_REVISION,
            enforcement: SandboxEnforcement::Native,
            filesystem: SandboxFileSystemPolicy {
                rules: vec![
                    SandboxPathRule {
                        path: runtime,
                        access: SandboxPathAccess::Read,
                    },
                    SandboxPathRule {
                        path: workspace.clone(),
                        access: SandboxPathAccess::Write,
                    },
                    SandboxPathRule {
                        path: workspace.join(".git"),
                        access: SandboxPathAccess::Read,
                    },
                    SandboxPathRule {
                        path: scratch,
                        access: SandboxPathAccess::Write,
                    },
                ],
            },
            network: SandboxNetworkPolicy::Offline,
            environment: SandboxEnvironmentPolicy::default(),
            platform: SandboxPlatformPolicy::default(),
            process: SandboxProcessPolicy {
                allow_child_processes: true,
                allow_any_executable: true,
                allowed_executables: Vec::new(),
            },
            resources: SandboxResourceLimits::default(),
            lifetime: SandboxLifetime::OneOperation,
            additional_permissions: Default::default(),
        };
        (
            SandboxCompileRequest {
                operation_id: OperationId::new(),
                operation_revision: 1,
                actor: Actor::System,
                command,
                profile,
            },
            bwrap,
        )
    }

    #[test]
    fn compilation_is_ordered_private_offline_and_digest_bound() {
        let temp = tempfile::tempdir().unwrap();
        let (request, bwrap) = request(&temp);
        let compiled = LinuxBubblewrapLauncher::compile_for_test(&request, &bwrap).unwrap();
        assert_eq!(
            compiled.launch_plan.compiled.backend,
            SandboxBackendKind::LinuxBubblewrap
        );
        assert!(compiled.launch_plan.compiled.enforced);
        assert!(compiled.launch_plan.clear_environment);
        let args = &compiled.launch_plan.command.args;
        for required in [
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--disable-userns",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-cgroup",
            "--unshare-net",
            "--cap-drop",
            "--proc",
            "--dev",
        ] {
            assert!(args.iter().any(|argument| argument == required));
        }
        assert!(!args.iter().any(|argument| argument == "--share-net"));
        let workspace = temp.path().join("workspace").canonicalize().unwrap();
        let workspace_index = compiled
            .mounts
            .iter()
            .position(|mount| mount.destination == workspace)
            .unwrap();
        let git_index = compiled
            .mounts
            .iter()
            .position(|mount| mount.destination == workspace.join(".git"))
            .unwrap();
        assert!(workspace_index < git_index);
        assert_eq!(
            compiled.mounts[workspace_index].access,
            SandboxPathAccess::Write
        );
        assert_eq!(compiled.mounts[git_index].access, SandboxPathAccess::Read);
    }

    #[test]
    fn unsupported_authority_contracts_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        let (mut request, bwrap) = request(&temp);
        request.profile.network = SandboxNetworkPolicy::ProxyOnly {
            proxy_url: "http://127.0.0.1:43128".into(),
            allowed_hosts: vec!["api.example.test".into()],
            allowed_unix_sockets: Vec::new(),
        };
        assert!(LinuxBubblewrapLauncher::compile_for_test(&request, &bwrap).is_err());

        request.profile.network = SandboxNetworkPolicy::Offline;
        request.profile.process.allow_any_executable = false;
        assert!(LinuxBubblewrapLauncher::compile_for_test(&request, &bwrap).is_err());

        request.profile.process.allow_any_executable = true;
        request.profile.resources.max_processes = Some(8);
        assert!(LinuxBubblewrapLauncher::compile_for_test(&request, &bwrap).is_err());
    }

    #[test]
    fn invisible_or_mutable_launcher_inputs_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let (mut invisible_request, bwrap) = request(&temp);
        invisible_request
            .profile
            .filesystem
            .rules
            .retain(|rule| !Path::new(&invisible_request.command.program).starts_with(&rule.path));
        assert!(LinuxBubblewrapLauncher::compile_for_test(&invisible_request, &bwrap).is_err());

        let mutable_temp = tempfile::tempdir().unwrap();
        let (mutable_request, bwrap) = request(&mutable_temp);
        fs::set_permissions(&bwrap, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(LinuxBubblewrapLauncher::compile_for_test(&mutable_request, &bwrap).is_err());

        let privileged_temp = tempfile::tempdir().unwrap();
        let (privileged_request, bwrap) = request(&privileged_temp);
        fs::set_permissions(&bwrap, fs::Permissions::from_mode(0o4755)).unwrap();
        assert!(LinuxBubblewrapLauncher::compile_for_test(&privileged_request, &bwrap).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn real_bubblewrap_hides_host_and_denied_content_and_preserves_read_only_paths() {
        let required = std::env::var_os("HYPER_TERM_REQUIRE_BWRAP").is_some();
        if !Path::new(LINUX_BUBBLEWRAP_EXECUTABLE).is_file() {
            assert!(!required, "required /usr/bin/bwrap is unavailable");
            return;
        }

        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let scratch = temp.path().join("scratch");
        let protected = workspace.join(".git");
        let denied = workspace.join("credential.txt");
        fs::create_dir_all(&protected).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        fs::write(&denied, "host-secret").unwrap();
        fs::write(protected.join("HEAD"), "fixture").unwrap();

        let shell = fs::canonicalize("/bin/sh").unwrap();
        let script = concat!(
            "set -eu; ",
            "printf allowed > \"$1/allowed.txt\"; ",
            "! cat \"$2\" >/dev/null 2>&1; ",
            "! printf changed > \"$3/HEAD\" 2>/dev/null; ",
            "test ! -e /etc/passwd; ",
            "test ! -e /sys; ",
            "test \"$(wc -l < /proc/net/route)\" -eq 1; ",
            "test ! -s /proc/net/ipv6_route; ",
            "if test -x /usr/bin/unshare; then ! /usr/bin/unshare -Ur /usr/bin/true >/dev/null 2>&1; fi"
        );
        let mut rules = crate::native_runtime_read_paths()
            .into_iter()
            .map(|path| SandboxPathRule {
                path,
                access: SandboxPathAccess::Read,
            })
            .collect::<Vec<_>>();
        rules.extend([
            SandboxPathRule {
                path: workspace.clone(),
                access: SandboxPathAccess::Write,
            },
            SandboxPathRule {
                path: protected.clone(),
                access: SandboxPathAccess::Read,
            },
            SandboxPathRule {
                path: denied.clone(),
                access: SandboxPathAccess::Deny,
            },
            SandboxPathRule {
                path: scratch.clone(),
                access: SandboxPathAccess::Write,
            },
        ]);
        let request = SandboxCompileRequest {
            operation_id: OperationId::new(),
            operation_revision: 1,
            actor: Actor::System,
            command: TerminalCommand {
                program: shell.to_string_lossy().into_owned(),
                args: vec![
                    "-c".into(),
                    script.into(),
                    "hyper-term-linux-smoke".into(),
                    scratch.to_string_lossy().into_owned(),
                    denied.to_string_lossy().into_owned(),
                    protected.to_string_lossy().into_owned(),
                ],
                cwd: Some(workspace.clone()),
                env: BTreeMap::new(),
            },
            profile: SandboxProfile {
                profile_id: hyper_term_protocol::SandboxProfileId::AgentWorkspace,
                profile_revision: hyper_term_protocol::SANDBOX_PROFILE_REVISION,
                enforcement: SandboxEnforcement::Native,
                filesystem: SandboxFileSystemPolicy { rules },
                network: SandboxNetworkPolicy::Offline,
                environment: SandboxEnvironmentPolicy::default(),
                platform: SandboxPlatformPolicy::default(),
                process: SandboxProcessPolicy {
                    allow_child_processes: true,
                    allow_any_executable: true,
                    allowed_executables: Vec::new(),
                },
                resources: SandboxResourceLimits::default(),
                lifetime: SandboxLifetime::OneOperation,
                additional_permissions: Default::default(),
            },
        };
        let compilation = LinuxBubblewrapLauncher
            .compile_inspectable(&request)
            .unwrap();
        for alias in ["/bin", "/lib"] {
            if Path::new(alias).exists() && fs::canonicalize(alias).unwrap() != Path::new(alias) {
                assert!(
                    compilation
                        .mounts
                        .iter()
                        .any(|mount| mount.destination == Path::new(alias)),
                    "usr-merge alias {alias} must remain visible inside the empty root"
                );
            }
        }
        let plan = compilation.launch_plan;
        let status = Command::new(&plan.command.program)
            .args(&plan.command.args)
            .env_clear()
            .envs(&plan.command.env)
            .current_dir(plan.command.cwd.as_ref().unwrap())
            .status()
            .unwrap();
        assert!(
            status.success(),
            "bubblewrap negative-boundary smoke failed"
        );
        assert_eq!(
            fs::read_to_string(scratch.join("allowed.txt")).unwrap(),
            "allowed"
        );
        assert_eq!(fs::read_to_string(&denied).unwrap(), "host-secret");
        assert_eq!(
            fs::read_to_string(protected.join("HEAD")).unwrap(),
            "fixture"
        );
    }
}
