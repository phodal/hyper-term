use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use hyper_term_core::{ExecutionContextInputs, compile_execution_context};
use hyper_term_drivers::{LocalMcpServerConfig, sha256_file};
use hyper_term_protocol::{
    CollisionPolicy, EXECUTION_CONTEXT_SCHEMA_VERSION, EnvironmentPlan, ExecutionContextSpec,
    ExecutionMode, LocalMcpCredentialScope, LocalMcpServerLifecycle, RuntimeEnvironmentSpec,
    SANDBOX_PROFILE_REVISION, SandboxEnforcement, SandboxEnvironmentPolicy,
    SandboxFileSystemPolicy, SandboxLifetime, SandboxNetworkPolicy, SandboxPathAccess,
    SandboxPathRule, SandboxPlatformPolicy, SandboxProcessPolicy, SandboxProfile, SandboxProfileId,
    SandboxResourceLimits, WorkspaceContextSpec,
};
use hyper_term_sandbox::native_runtime_read_paths;
use serde::Deserialize;
use thiserror::Error;

use crate::private_fs::ensure_private_directory;

const CONFIG_VERSION: u16 = 1;
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
const MAX_SERVERS: usize = 32;
const MAX_ARGUMENTS: usize = 64;
const MAX_ARGUMENT_BYTES: usize = 16 * 1024;
const MAX_ARGUMENT_TOTAL_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum ConfiguredProfile {
    #[default]
    ReadOnly,
    Workspace,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    version: u16,
    servers: Vec<ServerEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerEntry {
    server_id: String,
    executable: PathBuf,
    executable_sha256: String,
    #[serde(default)]
    arguments: Vec<String>,
    #[serde(default)]
    working_directory: Option<PathBuf>,
    #[serde(default)]
    profile: ConfiguredProfile,
    #[serde(default)]
    allow_child_processes: bool,
    #[serde(default)]
    roots_snapshot_sha256: Option<String>,
}

/// Loads a private, host-owned local stdio MCP catalog for the desktop.
/// Workspace files cannot widen this catalog and the renderer never sees a
/// process-spawn handle.
pub fn load_local_mcp_host_config(
    path: &Path,
    workspace: &Path,
    runtime_root: &Path,
) -> Result<Vec<LocalMcpServerConfig>, LocalMcpHostConfigError> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    let link_metadata = std::fs::symlink_metadata(path)?;
    if link_metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_CONFIG_BYTES
    {
        return Err(LocalMcpHostConfigError::UnsafeConfigFile);
    }
    #[cfg(unix)]
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(LocalMcpHostConfigError::UnsafeConfigFile);
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(LocalMcpHostConfigError::UnsafeConfigFile);
    }
    let config: ConfigFile = serde_json::from_slice(&bytes)?;
    if config.version != CONFIG_VERSION
        || config.servers.is_empty()
        || config.servers.len() > MAX_SERVERS
    {
        return Err(LocalMcpHostConfigError::InvalidConfig);
    }

    let workspace = workspace
        .canonicalize()
        .map_err(|_| LocalMcpHostConfigError::InvalidWorkspace)?;
    if !workspace.is_dir() {
        return Err(LocalMcpHostConfigError::InvalidWorkspace);
    }
    ensure_private_directory(runtime_root)?;
    let runtime_root = runtime_root
        .canonicalize()
        .map_err(|_| LocalMcpHostConfigError::InvalidRuntimeRoot)?;

    let mut server_ids = HashSet::new();
    let mut servers = Vec::with_capacity(config.servers.len());
    for entry in config.servers {
        if !valid_identifier(&entry.server_id) || !server_ids.insert(entry.server_id.clone()) {
            return Err(LocalMcpHostConfigError::InvalidServerId);
        }
        validate_digest(&entry.executable_sha256)?;
        if let Some(digest) = &entry.roots_snapshot_sha256 {
            validate_digest(digest)?;
        }
        validate_arguments(&entry.arguments)?;

        if !entry.executable.is_absolute()
            || std::fs::symlink_metadata(&entry.executable)?
                .file_type()
                .is_symlink()
        {
            return Err(LocalMcpHostConfigError::InvalidExecutable);
        }
        let executable = entry
            .executable
            .canonicalize()
            .map_err(|_| LocalMcpHostConfigError::InvalidExecutable)?;
        if !executable.is_file() || sha256_file(&executable)? != entry.executable_sha256 {
            return Err(LocalMcpHostConfigError::ExecutableDigestMismatch);
        }
        let working_directory = entry
            .working_directory
            .unwrap_or_else(|| workspace.clone())
            .canonicalize()
            .map_err(|_| LocalMcpHostConfigError::InvalidWorkingDirectory)?;
        if !working_directory.is_dir() || !working_directory.starts_with(&workspace) {
            return Err(LocalMcpHostConfigError::InvalidWorkingDirectory);
        }

        let server_root = runtime_root.join(&entry.server_id);
        let runtime_home = server_root.join("home");
        let runtime_temp = server_root.join("tmp");
        ensure_private_directory(&server_root)?;
        ensure_private_directory(&runtime_home)?;
        ensure_private_directory(&runtime_temp)?;
        let runtime_home = runtime_home.canonicalize()?;
        let runtime_temp = runtime_temp.canonicalize()?;

        let mut rules = native_runtime_read_paths()
            .into_iter()
            .map(|path| SandboxPathRule {
                path,
                access: SandboxPathAccess::Read,
            })
            .collect::<Vec<_>>();
        rules.extend([
            SandboxPathRule {
                path: executable.clone(),
                access: SandboxPathAccess::Read,
            },
            SandboxPathRule {
                path: workspace.clone(),
                access: match entry.profile {
                    ConfiguredProfile::ReadOnly => SandboxPathAccess::Read,
                    ConfiguredProfile::Workspace => SandboxPathAccess::Write,
                },
            },
            SandboxPathRule {
                path: runtime_home.clone(),
                access: SandboxPathAccess::Write,
            },
            SandboxPathRule {
                path: runtime_temp.clone(),
                access: SandboxPathAccess::Write,
            },
        ]);
        if entry.profile == ConfiguredProfile::Workspace {
            for metadata in [".git", ".hg", ".svn", ".jj"] {
                rules.push(SandboxPathRule {
                    path: workspace.join(metadata),
                    access: SandboxPathAccess::Read,
                });
            }
        }
        let profile = SandboxProfile {
            profile_id: match entry.profile {
                ConfiguredProfile::ReadOnly => SandboxProfileId::AgentReadOnly,
                ConfiguredProfile::Workspace => SandboxProfileId::AgentWorkspace,
            },
            profile_revision: SANDBOX_PROFILE_REVISION,
            enforcement: SandboxEnforcement::Native,
            filesystem: SandboxFileSystemPolicy { rules },
            network: SandboxNetworkPolicy::Offline,
            environment: SandboxEnvironmentPolicy::default(),
            platform: SandboxPlatformPolicy::default(),
            process: SandboxProcessPolicy {
                allow_child_processes: entry.allow_child_processes,
                allow_any_executable: entry.allow_child_processes,
                allowed_executables: if entry.allow_child_processes {
                    Vec::new()
                } else {
                    vec![executable.clone()]
                },
            },
            resources: SandboxResourceLimits::default(),
            lifetime: SandboxLifetime::OneTask,
            additional_permissions: Default::default(),
        };
        let spec = ExecutionContextSpec {
            schema_version: EXECUTION_CONTEXT_SCHEMA_VERSION,
            context_id: format!("local-mcp:{}:1", entry.server_id),
            context_revision: 1,
            mode: ExecutionMode::Hermetic,
            workspace: WorkspaceContextSpec {
                root: workspace.clone(),
                working_directory: working_directory.clone(),
                runtime_home,
                runtime_temp,
            },
            runtime: RuntimeEnvironmentSpec {
                path: vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")],
                locale: "C.UTF-8".into(),
                timezone: "UTC".into(),
                terminal: "dumb".into(),
            },
            shell: None,
            environment: EnvironmentPlan {
                bindings: Vec::new(),
                collision_policy: CollisionPolicy::Deny,
            },
            credentials: Vec::new(),
            sandbox: Some(profile),
        };
        let (execution_context, _) =
            compile_execution_context(&spec, &ExecutionContextInputs::default())?;
        servers.push(LocalMcpServerConfig {
            server_id: entry.server_id,
            executable,
            executable_sha256: entry.executable_sha256,
            arguments: entry.arguments.into_iter().map(OsString::from).collect(),
            working_directory,
            execution_context,
            roots_snapshot_sha256: entry.roots_snapshot_sha256,
            lifecycle: LocalMcpServerLifecycle::OneTask,
            credential_scope: LocalMcpCredentialScope::ServerLifetime,
        });
    }
    Ok(servers)
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn validate_digest(value: &str) -> Result<(), LocalMcpHostConfigError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(LocalMcpHostConfigError::InvalidDigest);
    }
    Ok(())
}

fn validate_arguments(arguments: &[String]) -> Result<(), LocalMcpHostConfigError> {
    if arguments.len() > MAX_ARGUMENTS
        || arguments.iter().any(|argument| {
            argument.is_empty()
                || argument.len() > MAX_ARGUMENT_BYTES
                || argument.as_bytes().contains(&0)
        })
        || arguments.iter().map(String::len).sum::<usize>() > MAX_ARGUMENT_TOTAL_BYTES
    {
        return Err(LocalMcpHostConfigError::InvalidArguments);
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum LocalMcpHostConfigError {
    #[error("local MCP host config I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("local MCP host config JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("local MCP host config must be a private regular file of bounded size")]
    UnsafeConfigFile,
    #[error("local MCP host config version, server count, or shape is invalid")]
    InvalidConfig,
    #[error("local MCP host config workspace is invalid")]
    InvalidWorkspace,
    #[error("local MCP host config runtime root is invalid")]
    InvalidRuntimeRoot,
    #[error("local MCP server id is invalid or duplicated")]
    InvalidServerId,
    #[error("local MCP executable must be an absolute non-symlink regular file")]
    InvalidExecutable,
    #[error("local MCP executable digest does not match the host config")]
    ExecutableDigestMismatch,
    #[error("local MCP SHA-256 digest is invalid")]
    InvalidDigest,
    #[error("local MCP arguments exceed their bounded contract")]
    InvalidArguments,
    #[error("local MCP working directory must be inside the configured workspace")]
    InvalidWorkingDirectory,
    #[error("local MCP execution context is invalid: {0}")]
    ExecutionContext(#[from] hyper_term_core::ExecutionContextError),
    #[error("local MCP executable digest failed: {0}")]
    Driver(#[from] hyper_term_drivers::DriverError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn write_private(path: &Path, contents: &str) {
        std::fs::write(path, contents).unwrap();
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o600);
        std::fs::set_permissions(path, permissions).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn loads_digest_pinned_offline_server() {
        let temporary = tempfile::tempdir().unwrap();
        let workspace = temporary.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let executable = PathBuf::from("/bin/sh").canonicalize().unwrap();
        let digest = sha256_file(&executable).unwrap();
        let config = temporary.path().join("local-mcp.json");
        write_private(
            &config,
            &serde_json::json!({
                "version": 1,
                "servers": [{
                    "server_id": "fixture",
                    "executable": executable,
                    "executable_sha256": digest,
                    "arguments": ["-c", "exit 0"],
                    "profile": "read_only"
                }]
            })
            .to_string(),
        );
        let servers =
            load_local_mcp_host_config(&config, &workspace, &temporary.path().join("runtime"))
                .unwrap();
        assert_eq!(servers.len(), 1);
        let profile = servers[0]
            .execution_context
            .requested_sandbox
            .as_ref()
            .unwrap();
        assert_eq!(profile.profile_id, SandboxProfileId::AgentReadOnly);
        assert_eq!(profile.network, SandboxNetworkPolicy::Offline);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_group_readable_config_and_digest_mismatch() {
        let temporary = tempfile::tempdir().unwrap();
        let workspace = temporary.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let executable = PathBuf::from("/bin/sh").canonicalize().unwrap();
        let config = temporary.path().join("local-mcp.json");
        std::fs::write(
            &config,
            serde_json::json!({
                "version": 1,
                "servers": [{
                    "server_id": "fixture",
                    "executable": executable,
                    "executable_sha256": "0".repeat(64)
                }]
            })
            .to_string(),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&config).unwrap().permissions();
        permissions.set_mode(0o644);
        std::fs::set_permissions(&config, permissions).unwrap();
        assert!(matches!(
            load_local_mcp_host_config(&config, &workspace, &temporary.path().join("runtime-a")),
            Err(LocalMcpHostConfigError::UnsafeConfigFile)
        ));
        write_private(
            &config,
            &serde_json::json!({
                "version": 1,
                "servers": [{
                    "server_id": "fixture",
                    "executable": executable,
                    "executable_sha256": "0".repeat(64)
                }]
            })
            .to_string(),
        );
        assert!(matches!(
            load_local_mcp_host_config(&config, &workspace, &temporary.path().join("runtime-b")),
            Err(LocalMcpHostConfigError::ExecutableDigestMismatch)
        ));
    }
}
