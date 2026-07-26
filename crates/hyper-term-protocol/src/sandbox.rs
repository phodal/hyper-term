use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use thiserror::Error;

use crate::{Actor, OperationId, SandboxLeaseId};

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum DigestError {
    #[error("a SHA-256 digest must contain exactly 64 lowercase hexadecimal characters")]
    InvalidSha256,
}

macro_rules! sha256_digest {
    ($name:ident) => {
        #[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub struct $name(String);

        impl $name {
            pub fn parse(value: impl Into<String>) -> Result<Self, DigestError> {
                let value = value.into();
                if value.len() != 64
                    || !value
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                {
                    return Err(DigestError::InvalidSha256);
                }
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let value = String::deserialize(deserializer)?;
                Self::parse(value).map_err(de::Error::custom)
            }
        }
    };
}

sha256_digest!(ActionDigest);
sha256_digest!(ApprovalDetailDigest);
sha256_digest!(ContextDigest);
sha256_digest!(EnvironmentPlanDigest);
sha256_digest!(McpArgumentsDigest);
sha256_digest!(McpCapabilitiesDigest);
sha256_digest!(McpCatalogDigest);
sha256_digest!(McpRuntimeIdentityDigest);
sha256_digest!(McpToolContractDigest);
sha256_digest!(McpToolResultDigest);
sha256_digest!(SandboxProfileDigest);

pub const SANDBOX_PROFILE_REVISION: u64 = 1;

/// Stable identities for the built-in policy starting points described by
/// ADR 0014. The resolved rules remain part of the signed profile so an
/// identity can never stand in for the actual authority granted.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxProfileId {
    AgentReadOnly,
    #[default]
    AgentWorkspace,
    AgentNetworkedBuild,
    AgentIsolatedRun,
    DangerFullAccess,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxProfileNetworkClass {
    Offline,
    ProxyOnly,
    Host,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuiltInSandboxProfile {
    pub profile_id: SandboxProfileId,
    pub profile_revision: u64,
    pub enforcement: SandboxEnforcement,
    pub network: SandboxProfileNetworkClass,
    pub intended_use: &'static str,
}

pub const BUILT_IN_SANDBOX_PROFILES: [BuiltInSandboxProfile; 5] = [
    BuiltInSandboxProfile {
        profile_id: SandboxProfileId::AgentReadOnly,
        profile_revision: SANDBOX_PROFILE_REVISION,
        enforcement: SandboxEnforcement::Native,
        network: SandboxProfileNetworkClass::Offline,
        intended_use: "inspection, planning, search, and static analysis",
    },
    BuiltInSandboxProfile {
        profile_id: SandboxProfileId::AgentWorkspace,
        profile_revision: SANDBOX_PROFILE_REVISION,
        enforcement: SandboxEnforcement::Native,
        network: SandboxProfileNetworkClass::Offline,
        intended_use: "workspace editing and local checks",
    },
    BuiltInSandboxProfile {
        profile_id: SandboxProfileId::AgentNetworkedBuild,
        profile_revision: SANDBOX_PROFILE_REVISION,
        enforcement: SandboxEnforcement::Native,
        network: SandboxProfileNetworkClass::ProxyOnly,
        intended_use: "explicit dependency or API access through the broker proxy",
    },
    BuiltInSandboxProfile {
        profile_id: SandboxProfileId::AgentIsolatedRun,
        profile_revision: SANDBOX_PROFILE_REVISION,
        enforcement: SandboxEnforcement::IsolatedTask,
        network: SandboxProfileNetworkClass::Offline,
        intended_use: "opaque agents, migrations, and untrusted builds",
    },
    BuiltInSandboxProfile {
        profile_id: SandboxProfileId::DangerFullAccess,
        profile_revision: SANDBOX_PROFILE_REVISION,
        enforcement: SandboxEnforcement::Native,
        network: SandboxProfileNetworkClass::Host,
        intended_use: "exceptional exact human-authorized host execution",
    },
];

impl SandboxProfileId {
    pub fn built_in(self) -> &'static BuiltInSandboxProfile {
        match self {
            Self::AgentReadOnly => &BUILT_IN_SANDBOX_PROFILES[0],
            Self::AgentWorkspace => &BUILT_IN_SANDBOX_PROFILES[1],
            Self::AgentNetworkedBuild => &BUILT_IN_SANDBOX_PROFILES[2],
            Self::AgentIsolatedRun => &BUILT_IN_SANDBOX_PROFILES[3],
            Self::DangerFullAccess => &BUILT_IN_SANDBOX_PROFILES[4],
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxEnforcement {
    Native,
    IsolatedTask,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxBackendKind {
    MacOsSeatbelt,
    LimaVm,
    LinuxBubblewrap,
    WindowsRestrictedToken,
    TestOnlyUnenforced,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxPathAccess {
    Read,
    Write,
    Deny,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxPathRule {
    pub path: PathBuf,
    pub access: SandboxPathAccess,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxFileSystemPolicy {
    #[serde(default)]
    pub rules: Vec<SandboxPathRule>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SandboxNetworkPolicy {
    Offline,
    ProxyOnly {
        proxy_url: String,
        #[serde(default)]
        allowed_hosts: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allowed_unix_sockets: Vec<PathBuf>,
    },
    Host,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxEnvironmentPolicy {
    pub clear_inherited: bool,
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
}

impl Default for SandboxEnvironmentPolicy {
    fn default() -> Self {
        Self {
            clear_inherited: true,
            variables: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxProcessPolicy {
    pub allow_child_processes: bool,
    /// Allows any executable already visible through the filesystem policy.
    /// This is required for user-approved shell scripts whose child commands
    /// cannot be reduced to a static executable list before execution.
    #[serde(default)]
    pub allow_any_executable: bool,
    #[serde(default)]
    pub allowed_executables: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxResourceLimits {
    pub wall_time_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cpu_time_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_memory_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_disk_bytes: Option<u64>,
    pub max_processes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_open_files: Option<u32>,
    pub max_output_bytes: Option<u64>,
}

/// Platform capabilities that cannot be expressed through portable
/// filesystem, network, environment, or process rules.
///
/// These capabilities are deny-by-default and must be selected by Rust for an
/// exact provider. Presentation code cannot add them at launch time.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxPlatformPolicy {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub macos_mach_services: Vec<String>,
}

impl SandboxPlatformPolicy {
    pub fn is_empty(&self) -> bool {
        self.macos_mach_services.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxLifetime {
    #[default]
    OneOperation,
    OneTask,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SandboxNetworkGrant {
    Host { host: String },
    UnixSocket { path: PathBuf },
}

/// A secret grant names a broker binding and audience, never secret bytes.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct SandboxSecretGrant {
    pub binding_id: String,
    pub audience: String,
}

/// A bounded elevation that was explicitly approved and is incorporated into
/// the canonical profile digest and one-use capability lease.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct AdditionalPermissions {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filesystem: Vec<SandboxPathRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network: Vec<SandboxNetworkGrant>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<SandboxSecretGrant>,
    #[serde(default)]
    pub scope: SandboxLifetime,
}

impl AdditionalPermissions {
    pub fn is_empty(&self) -> bool {
        self.filesystem.is_empty() && self.network.is_empty() && self.secrets.is_empty()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxProfile {
    #[serde(default)]
    pub profile_id: SandboxProfileId,
    #[serde(default = "default_sandbox_profile_revision")]
    pub profile_revision: u64,
    pub enforcement: SandboxEnforcement,
    pub filesystem: SandboxFileSystemPolicy,
    pub network: SandboxNetworkPolicy,
    pub environment: SandboxEnvironmentPolicy,
    #[serde(default, skip_serializing_if = "SandboxPlatformPolicy::is_empty")]
    pub platform: SandboxPlatformPolicy,
    pub process: SandboxProcessPolicy,
    pub resources: SandboxResourceLimits,
    pub lifetime: SandboxLifetime,
    #[serde(default, skip_serializing_if = "AdditionalPermissions::is_empty")]
    pub additional_permissions: AdditionalPermissions,
}

const fn default_sandbox_profile_revision() -> u64 {
    SANDBOX_PROFILE_REVISION
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CompiledSandboxProfile {
    pub backend: SandboxBackendKind,
    pub enforced: bool,
    pub profile: SandboxProfile,
    pub profile_digest: SandboxProfileDigest,
    pub action_digest: ActionDigest,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CapabilityLease {
    pub lease_id: SandboxLeaseId,
    pub operation_id: OperationId,
    pub operation_revision: u64,
    pub action_digest: ActionDigest,
    pub profile_digest: SandboxProfileDigest,
    pub actor: Actor,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    pub one_use: bool,
}

/// Binds an existing one-use sandbox lease to the exact resolved execution
/// context that supplied its environment and enforcement inputs.
///
/// This is a new wrapper instead of a field added to `CapabilityLease`, so
/// older durable lease events retain their versioned serialized shape.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ExecutionCapabilityLease {
    pub context_digest: ContextDigest,
    pub lease: CapabilityLease,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxOutcome {
    Succeeded,
    Failed,
    Violated,
    Denied,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxExecutionClass {
    Transparent,
    SandboxedOpaque,
    RemoteOpaque,
    UnsandboxedUserAuthority,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxExecutableIdentity {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxResourceSummary {
    pub limits: SandboxResourceLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_memory_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_bytes: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxNetworkSummary {
    pub policy: SandboxNetworkPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_requests: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxViolation {
    pub code: String,
    pub message: String,
    pub resource: Option<String>,
    pub occurred_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SandboxReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Actor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<SandboxExecutableIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_digest: Option<ActionDigest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_revision: Option<String>,
    pub backend: SandboxBackendKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_version: Option<String>,
    pub enforced: bool,
    pub profile_digest: SandboxProfileDigest,
    pub action_digest: ActionDigest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<SandboxLeaseId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_scope: Option<SandboxLifetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_correlation: Option<String>,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub supervision_lost: bool,
    pub outcome: SandboxOutcome,
    pub exit_code: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_summary: Option<SandboxResourceSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_summary: Option<SandboxNetworkSummary>,
    #[serde(default)]
    pub result_digests: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_class: Option<SandboxExecutionClass>,
    #[serde(default)]
    pub violations: Vec<SandboxViolation>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_reject_ambiguous_text() {
        assert!(ActionDigest::parse("0".repeat(64)).is_ok());
        assert_eq!(
            ActionDigest::parse("A".repeat(64)),
            Err(DigestError::InvalidSha256)
        );
        assert_eq!(
            SandboxProfileDigest::parse("0".repeat(63)),
            Err(DigestError::InvalidSha256)
        );
    }

    #[test]
    fn legacy_proxy_policy_defaults_to_no_unix_socket_authority() {
        let policy: SandboxNetworkPolicy = serde_json::from_value(serde_json::json!({
            "mode": "proxy_only",
            "proxy_url": "http://127.0.0.1:43128",
            "allowed_hosts": ["api.openai.com"]
        }))
        .unwrap();
        assert_eq!(
            policy,
            SandboxNetworkPolicy::ProxyOnly {
                proxy_url: "http://127.0.0.1:43128".into(),
                allowed_hosts: vec!["api.openai.com".into()],
                allowed_unix_sockets: Vec::new(),
            }
        );
    }

    #[test]
    fn built_in_profile_ids_have_stable_wire_names() {
        assert_eq!(
            serde_json::to_string(&SandboxProfileId::AgentReadOnly).unwrap(),
            "\"agent-read-only\""
        );
        assert_eq!(
            serde_json::to_string(&SandboxProfileId::AgentWorkspace).unwrap(),
            "\"agent-workspace\""
        );
        assert_eq!(
            serde_json::to_string(&SandboxProfileId::AgentNetworkedBuild).unwrap(),
            "\"agent-networked-build\""
        );
        assert_eq!(
            serde_json::to_string(&SandboxProfileId::AgentIsolatedRun).unwrap(),
            "\"agent-isolated-run\""
        );
        assert_eq!(
            serde_json::to_string(&SandboxProfileId::DangerFullAccess).unwrap(),
            "\"danger-full-access\""
        );
        assert_eq!(BUILT_IN_SANDBOX_PROFILES.len(), 5);
        assert_eq!(
            SandboxProfileId::AgentNetworkedBuild.built_in().network,
            SandboxProfileNetworkClass::ProxyOnly
        );
        assert_eq!(
            SandboxProfileId::DangerFullAccess.built_in().network,
            SandboxProfileNetworkClass::Host
        );
    }

    #[test]
    fn legacy_receipts_default_new_audit_fields_without_inventing_evidence() {
        let receipt: SandboxReceipt = serde_json::from_value(serde_json::json!({
            "backend": "mac_os_seatbelt",
            "enforced": true,
            "profile_digest": "0".repeat(64),
            "action_digest": "1".repeat(64),
            "started_at_ms": 10,
            "finished_at_ms": 20,
            "outcome": "succeeded",
            "exit_code": 0,
            "violations": []
        }))
        .unwrap();
        assert!(receipt.operation_id.is_none());
        assert!(receipt.executable.is_none());
        assert!(receipt.resource_summary.is_none());
        assert!(receipt.execution_class.is_none());
    }
}
