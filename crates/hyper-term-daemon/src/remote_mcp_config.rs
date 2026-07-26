use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hyper_term_core::{ExecutionContextInputs, compile_execution_context};
use hyper_term_drivers::RemoteMcpServerConfig;
use hyper_term_protocol::{
    BindingLifetime, BindingScope, CollisionPolicy, CredentialExposure, CredentialRequirement,
    EXECUTION_CONTEXT_SCHEMA_VERSION, EnvironmentPlan, ExecutionContextSpec, ExecutionMode,
    McpInteractionBudget, RuntimeEnvironmentSpec, SandboxEnforcement, SandboxEnvironmentPolicy,
    SandboxFileSystemPolicy, SandboxLifetime, SandboxNetworkPolicy, SandboxPlatformPolicy,
    SandboxProcessPolicy, SandboxProfile, SandboxResourceLimits, SecretReference,
    WorkspaceContextSpec,
};
use serde::Deserialize;
use thiserror::Error;

use crate::private_fs::ensure_private_directory;
use crate::{
    CredentialBroker, CredentialBrokerError, HostEnvironmentSecretProvider, LinuxSecretServiceItem,
    LinuxSecretServiceSecretProvider, MacosKeychainItem, MacosKeychainSecretProvider,
};

const CONFIG_VERSION: u16 = 1;
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
const MAX_SERVERS: usize = 32;
const MAX_TOOL_CALLS: u16 = 1024;
const MAX_OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_WALL_TIME_MS: u64 = 15 * 60 * 1000;
const HOST_ENV_PROVIDER_ID: &str = "host-env";
const MACOS_KEYCHAIN_PROVIDER_ID: &str = "macos-keychain";
const LINUX_SECRET_SERVICE_PROVIDER_ID: &str = "linux-secret-service";

pub struct RemoteMcpHostConfiguration {
    pub servers: Vec<RemoteMcpServerConfig>,
    pub credential_broker: CredentialBroker,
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
    endpoint: String,
    #[serde(default)]
    oauth_resource: Option<String>,
    #[serde(default)]
    auth_audience: Option<String>,
    #[serde(default)]
    requested_scopes: Vec<String>,
    #[serde(default)]
    credential: Option<CredentialEntry>,
    budget: BudgetEntry,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialEntry {
    secret_id: String,
    #[serde(default)]
    environment: Option<String>,
    #[serde(default)]
    macos_keychain: Option<MacosKeychainCredential>,
    #[serde(default)]
    linux_secret_service: Option<LinuxSecretServiceCredential>,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MacosKeychainCredential {
    service: String,
    account: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinuxSecretServiceCredential {
    attributes: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BudgetEntry {
    tool_calls: u16,
    output_bytes: u64,
    wall_time_ms: u64,
}

pub fn load_remote_mcp_host_config(
    path: &Path,
    workspace: &Path,
    runtime_root: &Path,
) -> Result<RemoteMcpHostConfiguration, RemoteMcpHostConfigError> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    let link_metadata = std::fs::symlink_metadata(path)?;
    if link_metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_CONFIG_BYTES
    {
        return Err(RemoteMcpHostConfigError::UnsafeConfigFile);
    }
    #[cfg(unix)]
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(RemoteMcpHostConfigError::UnsafeConfigFile);
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(RemoteMcpHostConfigError::UnsafeConfigFile);
    }
    let config: ConfigFile = serde_json::from_slice(&bytes)?;
    if config.version != CONFIG_VERSION
        || config.servers.is_empty()
        || config.servers.len() > MAX_SERVERS
    {
        return Err(RemoteMcpHostConfigError::InvalidConfig);
    }

    let workspace = workspace
        .canonicalize()
        .map_err(|_| RemoteMcpHostConfigError::InvalidWorkspace)?;
    if !workspace.is_dir() {
        return Err(RemoteMcpHostConfigError::InvalidWorkspace);
    }
    ensure_private_directory(runtime_root)?;
    let runtime_root = runtime_root
        .canonicalize()
        .map_err(|_| RemoteMcpHostConfigError::InvalidRuntimeRoot)?;

    let mut server_ids = HashSet::new();
    let mut allowed_environment = BTreeMap::new();
    let mut allowed_keychain = BTreeMap::new();
    let mut allowed_secret_service = BTreeMap::new();
    let mut servers = Vec::with_capacity(config.servers.len());
    for entry in config.servers {
        if !valid_identifier(&entry.server_id) || !server_ids.insert(entry.server_id.clone()) {
            return Err(RemoteMcpHostConfigError::InvalidServerId);
        }
        if entry.budget.tool_calls == 0
            || entry.budget.tool_calls > MAX_TOOL_CALLS
            || entry.budget.output_bytes == 0
            || entry.budget.output_bytes > MAX_OUTPUT_BYTES
            || entry.budget.wall_time_ms == 0
            || entry.budget.wall_time_ms > MAX_WALL_TIME_MS
        {
            return Err(RemoteMcpHostConfigError::InvalidBudget);
        }
        if entry.auth_audience.is_some() != entry.credential.is_some() {
            return Err(RemoteMcpHostConfigError::InvalidCredentialBinding);
        }

        let server_root = runtime_root.join(&entry.server_id);
        let runtime_home = server_root.join("home");
        let runtime_temp = server_root.join("tmp");
        ensure_private_directory(&server_root)?;
        ensure_private_directory(&runtime_home)?;
        ensure_private_directory(&runtime_temp)?;
        let credential = entry
            .credential
            .map(|credential| {
                if !valid_identifier(&credential.secret_id) || credential.version.is_some() {
                    return Err(RemoteMcpHostConfigError::InvalidCredentialBinding);
                }
                let provider_id = match (
                    credential.environment,
                    credential.macos_keychain,
                    credential.linux_secret_service,
                ) {
                    (Some(environment), None, None) => {
                        if !valid_environment_name(&environment) {
                            return Err(RemoteMcpHostConfigError::InvalidCredentialBinding);
                        }
                        match allowed_environment.entry(credential.secret_id.clone()) {
                            std::collections::btree_map::Entry::Vacant(slot) => {
                                slot.insert(environment);
                            }
                            std::collections::btree_map::Entry::Occupied(slot)
                                if slot.get() == &environment => {}
                            std::collections::btree_map::Entry::Occupied(_) => {
                                return Err(RemoteMcpHostConfigError::InvalidCredentialBinding);
                            }
                        }
                        HOST_ENV_PROVIDER_ID
                    }
                    (None, Some(keychain), None) => {
                        if !cfg!(target_os = "macos") {
                            return Err(RemoteMcpHostConfigError::UnsupportedCredentialProvider);
                        }
                        let item = MacosKeychainItem::new(keychain.service, keychain.account)?;
                        match allowed_keychain.entry(credential.secret_id.clone()) {
                            std::collections::btree_map::Entry::Vacant(slot) => {
                                slot.insert(item);
                            }
                            std::collections::btree_map::Entry::Occupied(slot)
                                if slot.get() == &item => {}
                            std::collections::btree_map::Entry::Occupied(_) => {
                                return Err(RemoteMcpHostConfigError::InvalidCredentialBinding);
                            }
                        }
                        MACOS_KEYCHAIN_PROVIDER_ID
                    }
                    (None, None, Some(secret_service)) => {
                        if !cfg!(target_os = "linux") {
                            return Err(RemoteMcpHostConfigError::UnsupportedCredentialProvider);
                        }
                        let item = LinuxSecretServiceItem::new(secret_service.attributes)?;
                        match allowed_secret_service.entry(credential.secret_id.clone()) {
                            std::collections::btree_map::Entry::Vacant(slot) => {
                                slot.insert(item);
                            }
                            std::collections::btree_map::Entry::Occupied(slot)
                                if slot.get() == &item => {}
                            std::collections::btree_map::Entry::Occupied(_) => {
                                return Err(RemoteMcpHostConfigError::InvalidCredentialBinding);
                            }
                        }
                        LINUX_SECRET_SERVICE_PROVIDER_ID
                    }
                    _ => {
                        return Err(RemoteMcpHostConfigError::InvalidCredentialBinding);
                    }
                };
                Ok(CredentialRequirement {
                    binding_id: format!("remote-mcp:{}:authorization", entry.server_id),
                    reference: SecretReference {
                        provider_id: provider_id.into(),
                        secret_id: credential.secret_id,
                        version: None,
                    },
                    target_name: "Authorization".into(),
                    audience: entry.auth_audience.clone().unwrap_or_default(),
                    scope: BindingScope::Server,
                    lifetime: BindingLifetime::Server,
                    exposure: CredentialExposure::HttpHeader {
                        name: "Authorization".into(),
                    },
                })
            })
            .transpose()?;

        let budget = McpInteractionBudget {
            recursion_depth_remaining: 0,
            tool_calls_remaining: entry.budget.tool_calls,
            model_calls_remaining: 0,
            process_count_remaining: 0,
            output_bytes_remaining: entry.budget.output_bytes,
            wall_time_ms_remaining: entry.budget.wall_time_ms,
        };
        let spec = ExecutionContextSpec {
            schema_version: EXECUTION_CONTEXT_SCHEMA_VERSION,
            context_id: format!("remote-mcp:{}:1", entry.server_id),
            context_revision: 1,
            mode: ExecutionMode::Hermetic,
            workspace: WorkspaceContextSpec {
                root: workspace.clone(),
                working_directory: workspace.clone(),
                runtime_home: runtime_home.canonicalize()?,
                runtime_temp: runtime_temp.canonicalize()?,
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
            credentials: credential.into_iter().collect(),
            sandbox: Some(SandboxProfile {
                profile_id: hyper_term_protocol::SandboxProfileId::AgentReadOnly,
                profile_revision: hyper_term_protocol::SANDBOX_PROFILE_REVISION,
                enforcement: SandboxEnforcement::Native,
                filesystem: SandboxFileSystemPolicy::default(),
                network: SandboxNetworkPolicy::Offline,
                environment: SandboxEnvironmentPolicy::default(),
                platform: SandboxPlatformPolicy::default(),
                process: SandboxProcessPolicy::default(),
                resources: SandboxResourceLimits {
                    wall_time_ms: Some(entry.budget.wall_time_ms),
                    max_processes: Some(1),
                    max_output_bytes: Some(entry.budget.output_bytes),
                    ..SandboxResourceLimits::default()
                },
                lifetime: SandboxLifetime::OneTask,
                additional_permissions: Default::default(),
            }),
        };
        let (execution_context, _) =
            compile_execution_context(&spec, &ExecutionContextInputs::default())?;
        servers.push(RemoteMcpServerConfig {
            server_id: entry.server_id,
            endpoint: entry.endpoint,
            oauth_resource: entry.oauth_resource,
            auth_audience: entry.auth_audience,
            requested_scopes: entry.requested_scopes,
            interaction_budget: budget,
            execution_context,
        });
    }

    let credential_broker = CredentialBroker::default();
    if !allowed_environment.is_empty() {
        credential_broker.register(Arc::new(HostEnvironmentSecretProvider::new(
            HOST_ENV_PROVIDER_ID.into(),
            allowed_environment,
        )?))?;
    }
    if !allowed_keychain.is_empty() {
        credential_broker.register(Arc::new(MacosKeychainSecretProvider::new(
            allowed_keychain,
        )?))?;
    }
    if !allowed_secret_service.is_empty() {
        credential_broker.register(Arc::new(LinuxSecretServiceSecretProvider::new(
            allowed_secret_service,
        )?))?;
    }
    Ok(RemoteMcpHostConfiguration {
        servers,
        credential_broker,
    })
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_environment_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
        })
}

#[derive(Debug, Error)]
pub enum RemoteMcpHostConfigError {
    #[error("remote MCP host config I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("remote MCP host config JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("remote MCP host config must be a private regular file of bounded size")]
    UnsafeConfigFile,
    #[error("remote MCP host config version, server count, or shape is invalid")]
    InvalidConfig,
    #[error("remote MCP host config workspace is invalid")]
    InvalidWorkspace,
    #[error("remote MCP host config runtime root is invalid")]
    InvalidRuntimeRoot,
    #[error("remote MCP server id is invalid or duplicated")]
    InvalidServerId,
    #[error("remote MCP interaction budget is invalid")]
    InvalidBudget,
    #[error("remote MCP credential binding is invalid")]
    InvalidCredentialBinding,
    #[error("remote MCP credential provider is unsupported on this platform")]
    UnsupportedCredentialProvider,
    #[error("remote MCP execution context is invalid: {0}")]
    ExecutionContext(#[from] hyper_term_core::ExecutionContextError),
    #[error("remote MCP credential broker is invalid: {0}")]
    CredentialBroker(#[from] CredentialBrokerError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_config(path: &Path, content: &str, mode: u32) {
        std::fs::write(path, content).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn private_config_compiles_redacted_remote_servers_and_env_allowlist() {
        let temporary = tempfile::tempdir().unwrap();
        let workspace = temporary.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let config = temporary.path().join("remote-mcp.json");
        write_config(
            &config,
            r#"{"version":1,"servers":[{"server_id":"docs","endpoint":"https://mcp.example.test/rpc","oauth_resource":"https://mcp.example.test","auth_audience":"mcp.example.test","requested_scopes":["tools.call"],"credential":{"secret_id":"docs-token","environment":"HYPER_DOCS_TOKEN"},"budget":{"tool_calls":8,"output_bytes":1048576,"wall_time_ms":60000}}]}"#,
            0o600,
        );
        let loaded =
            load_remote_mcp_host_config(&config, &workspace, &temporary.path().join("runtime"))
                .unwrap();
        assert_eq!(loaded.servers.len(), 1);
        let server = &loaded.servers[0];
        assert_eq!(server.server_id, "docs");
        assert_eq!(server.execution_context.credential_bindings.len(), 1);
        let serialized = serde_json::to_string(&server.execution_context).unwrap();
        assert!(serialized.contains("docs-token"));
        assert!(serialized.contains("host-env"));
        assert!(!serialized.contains("HYPER_DOCS_TOKEN"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn private_config_compiles_a_redacted_macos_keychain_reference() {
        let temporary = tempfile::tempdir().unwrap();
        let workspace = temporary.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let config = temporary.path().join("remote-mcp.json");
        write_config(
            &config,
            r#"{"version":1,"servers":[{"server_id":"docs","endpoint":"https://mcp.example.test/rpc","oauth_resource":"https://mcp.example.test","auth_audience":"mcp.example.test","requested_scopes":["tools.call"],"credential":{"secret_id":"docs-token","macos_keychain":{"service":"dev.hyper-term.remote-mcp.docs","account":"docs"}},"budget":{"tool_calls":8,"output_bytes":1048576,"wall_time_ms":60000}}]}"#,
            0o600,
        );
        let loaded =
            load_remote_mcp_host_config(&config, &workspace, &temporary.path().join("runtime"))
                .unwrap();
        let serialized = serde_json::to_string(&loaded.servers[0].execution_context).unwrap();
        assert!(serialized.contains("macos-keychain"));
        assert!(serialized.contains("docs-token"));
        assert!(!serialized.contains("dev.hyper-term.remote-mcp.docs"));
        assert!(!serialized.contains("account"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn private_config_compiles_a_redacted_linux_secret_service_reference() {
        let temporary = tempfile::tempdir().unwrap();
        let workspace = temporary.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let config = temporary.path().join("remote-mcp.json");
        write_config(
            &config,
            r#"{"version":1,"servers":[{"server_id":"docs","endpoint":"https://mcp.example.test/rpc","oauth_resource":"https://mcp.example.test","auth_audience":"mcp.example.test","requested_scopes":["tools.call"],"credential":{"secret_id":"docs-token","linux_secret_service":{"attributes":{"service":"dev.hyper-term.remote-mcp.docs","account":"docs"}}},"budget":{"tool_calls":8,"output_bytes":1048576,"wall_time_ms":60000}}]}"#,
            0o600,
        );
        let loaded =
            load_remote_mcp_host_config(&config, &workspace, &temporary.path().join("runtime"))
                .unwrap();
        let serialized = serde_json::to_string(&loaded.servers[0].execution_context).unwrap();
        assert!(serialized.contains("linux-secret-service"));
        assert!(serialized.contains("docs-token"));
        assert!(!serialized.contains("dev.hyper-term.remote-mcp.docs"));
        assert!(!serialized.contains("account"));
    }

    #[test]
    fn config_rejects_group_readable_files_and_secret_id_remapping() {
        let temporary = tempfile::tempdir().unwrap();
        let workspace = temporary.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let config = temporary.path().join("remote-mcp.json");
        let content = r#"{"version":1,"servers":[{"server_id":"one","endpoint":"https://one.example/rpc","auth_audience":"one","credential":{"secret_id":"shared","environment":"TOKEN_ONE"},"budget":{"tool_calls":1,"output_bytes":1,"wall_time_ms":1}},{"server_id":"two","endpoint":"https://two.example/rpc","auth_audience":"two","credential":{"secret_id":"shared","environment":"TOKEN_TWO"},"budget":{"tool_calls":1,"output_bytes":1,"wall_time_ms":1}}]}"#;
        write_config(&config, content, 0o640);
        assert!(matches!(
            load_remote_mcp_host_config(&config, &workspace, &temporary.path().join("runtime")),
            Err(RemoteMcpHostConfigError::UnsafeConfigFile)
        ));
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            load_remote_mcp_host_config(&config, &workspace, &temporary.path().join("runtime")),
            Err(RemoteMcpHostConfigError::InvalidCredentialBinding)
        ));

        let mixed = r#"{"version":1,"servers":[{"server_id":"one","endpoint":"https://one.example/rpc","auth_audience":"one","credential":{"secret_id":"one","environment":"TOKEN_ONE","macos_keychain":{"service":"dev.hyper-term.one","account":"one"}},"budget":{"tool_calls":1,"output_bytes":1,"wall_time_ms":1}}]}"#;
        write_config(&config, mixed, 0o600);
        assert!(matches!(
            load_remote_mcp_host_config(&config, &workspace, &temporary.path().join("runtime")),
            Err(RemoteMcpHostConfigError::InvalidCredentialBinding)
        ));

        let invented_version = r#"{"version":1,"servers":[{"server_id":"one","endpoint":"https://one.example/rpc","auth_audience":"one","credential":{"secret_id":"one","environment":"TOKEN_ONE","version":"v1"},"budget":{"tool_calls":1,"output_bytes":1,"wall_time_ms":1}}]}"#;
        write_config(&config, invented_version, 0o600);
        assert!(matches!(
            load_remote_mcp_host_config(&config, &workspace, &temporary.path().join("runtime")),
            Err(RemoteMcpHostConfigError::InvalidCredentialBinding)
        ));
    }
}
