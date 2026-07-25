use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use hyper_term_drivers::{MaterializedHttpAuthorization, MaterializedProcessEnvironment};
use hyper_term_protocol::{
    CredentialExposure, CredentialLeaseReceipt, CredentialRequirement, OperationId, SecretReference,
};
use thiserror::Error;
use uuid::Uuid;

const MAX_SECRET_BYTES: usize = 64 * 1024;

pub trait SecretProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    fn resolve(
        &self,
        reference: &SecretReference,
        audience: &str,
    ) -> Result<ResolvedSecret, CredentialBrokerError>;
}

pub struct ResolvedSecret {
    value: String,
    version: Option<String>,
}

impl ResolvedSecret {
    pub fn new(value: String, version: Option<String>) -> Result<Self, CredentialBrokerError> {
        if value.is_empty() || value.len() > MAX_SECRET_BYTES || value.contains('\0') {
            return Err(CredentialBrokerError::InvalidSecretValue);
        }
        Ok(Self { value, version })
    }

    #[cfg(test)]
    pub(crate) fn value_for_test(&self) -> &str {
        &self.value
    }

    #[cfg(test)]
    pub(crate) fn version_for_test(&self) -> Option<&str> {
        self.version.as_deref()
    }
}

impl Drop for ResolvedSecret {
    fn drop(&mut self) {
        unsafe { self.value.as_bytes_mut().fill(0) };
    }
}

#[derive(Clone, Default)]
pub struct CredentialBroker {
    providers: Arc<Mutex<HashMap<String, Arc<dyn SecretProvider>>>>,
}

impl CredentialBroker {
    pub fn register(&self, provider: Arc<dyn SecretProvider>) -> Result<(), CredentialBrokerError> {
        let provider_id = provider.provider_id().to_owned();
        if !valid_identifier(&provider_id) {
            return Err(CredentialBrokerError::InvalidProvider);
        }
        let mut providers = self
            .providers
            .lock()
            .map_err(|_| CredentialBrokerError::StatePoisoned)?;
        if providers.insert(provider_id.clone(), provider).is_some() {
            return Err(CredentialBrokerError::DuplicateProvider(provider_id));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn materialize_process_environment(
        &self,
        operation_id: OperationId,
        operation_revision: u64,
        issued_at_ms: u64,
        expires_at_ms: u64,
        runtime_temp: &Path,
        requirements: &[CredentialRequirement],
    ) -> Result<MaterializedProcessEnvironment, CredentialBrokerError> {
        if operation_revision == 0 || expires_at_ms <= issued_at_ms {
            return Err(CredentialBrokerError::InvalidLease);
        }
        let runtime_temp = private_runtime_directory(runtime_temp)?;
        let mut variables = PendingVariables::default();
        let mut receipts = Vec::with_capacity(requirements.len());
        let mut private_files = PendingPrivateFiles::default();
        for requirement in requirements {
            let provider = self.provider(&requirement.reference.provider_id)?;
            let secret = provider.resolve(&requirement.reference, &requirement.audience)?;
            if let Some(required) = &requirement.reference.version
                && secret.version.as_ref() != Some(required)
            {
                return Err(CredentialBrokerError::VersionMismatch);
            }
            let injected = match &requirement.exposure {
                CredentialExposure::Environment { name } if name == &requirement.target_name => {
                    secret.value.clone()
                }
                CredentialExposure::PrivateFile { relative_path } => {
                    let path = write_private_secret(&runtime_temp, relative_path, &secret.value)?;
                    private_files.0.push(path.clone());
                    path.to_str()
                        .ok_or(CredentialBrokerError::InvalidPrivateFileTarget)?
                        .to_owned()
                }
                _ => return Err(CredentialBrokerError::InvalidExposure),
            };
            if variables
                .0
                .insert(requirement.target_name.clone(), injected)
                .is_some()
            {
                return Err(CredentialBrokerError::DuplicateTarget(
                    requirement.target_name.clone(),
                ));
            }
            receipts.push(CredentialLeaseReceipt {
                lease_id: Uuid::new_v4().to_string(),
                operation_id,
                operation_revision,
                binding_id: requirement.binding_id.clone(),
                target_name: requirement.target_name.clone(),
                provider_id: requirement.reference.provider_id.clone(),
                secret_id: requirement.reference.secret_id.clone(),
                provider_version: secret.version.clone(),
                audience: requirement.audience.clone(),
                scope: requirement.scope,
                lifetime: requirement.lifetime,
                exposure: requirement.exposure.clone(),
                issued_at_ms,
                expires_at_ms,
            });
        }
        MaterializedProcessEnvironment::new(
            std::mem::take(&mut variables.0),
            receipts,
            std::mem::take(&mut private_files.0),
        )
        .map_err(CredentialBrokerError::Plan)
    }

    pub fn materialize_http_authorization(
        &self,
        operation_id: OperationId,
        operation_revision: u64,
        issued_at_ms: u64,
        expires_at_ms: u64,
        requirement: &CredentialRequirement,
    ) -> Result<MaterializedHttpAuthorization, CredentialBrokerError> {
        if operation_revision == 0
            || expires_at_ms <= issued_at_ms
            || requirement.scope != hyper_term_protocol::BindingScope::Server
            || requirement.lifetime != hyper_term_protocol::BindingLifetime::Server
            || !requirement
                .target_name
                .eq_ignore_ascii_case("authorization")
            || !matches!(
                &requirement.exposure,
                CredentialExposure::HttpHeader { name }
                    if name.eq_ignore_ascii_case("authorization")
            )
        {
            return Err(CredentialBrokerError::InvalidExposure);
        }
        let provider = self.provider(&requirement.reference.provider_id)?;
        let secret = provider.resolve(&requirement.reference, &requirement.audience)?;
        if let Some(required) = &requirement.reference.version
            && secret.version.as_ref() != Some(required)
        {
            return Err(CredentialBrokerError::VersionMismatch);
        }
        let receipt = CredentialLeaseReceipt {
            lease_id: Uuid::new_v4().to_string(),
            operation_id,
            operation_revision,
            binding_id: requirement.binding_id.clone(),
            target_name: requirement.target_name.clone(),
            provider_id: requirement.reference.provider_id.clone(),
            secret_id: requirement.reference.secret_id.clone(),
            provider_version: secret.version.clone(),
            audience: requirement.audience.clone(),
            scope: requirement.scope,
            lifetime: requirement.lifetime,
            exposure: requirement.exposure.clone(),
            issued_at_ms,
            expires_at_ms,
        };
        MaterializedHttpAuthorization::new(secret.value.clone(), receipt)
            .map_err(CredentialBrokerError::RemotePlan)
    }

    fn provider(
        &self,
        provider_id: &str,
    ) -> Result<Arc<dyn SecretProvider>, CredentialBrokerError> {
        self.providers
            .lock()
            .map_err(|_| CredentialBrokerError::StatePoisoned)?
            .get(provider_id)
            .cloned()
            .ok_or_else(|| CredentialBrokerError::ProviderMissing(provider_id.to_owned()))
    }
}

pub struct HostEnvironmentSecretProvider {
    provider_id: String,
    allowed: BTreeMap<String, String>,
}

impl HostEnvironmentSecretProvider {
    pub fn new(
        provider_id: String,
        allowed: BTreeMap<String, String>,
    ) -> Result<Self, CredentialBrokerError> {
        if !valid_identifier(&provider_id)
            || allowed.is_empty()
            || allowed.iter().any(|(secret_id, variable)| {
                !valid_identifier(secret_id) || !valid_environment_name(variable)
            })
        {
            return Err(CredentialBrokerError::InvalidProvider);
        }
        Ok(Self {
            provider_id,
            allowed,
        })
    }
}

impl SecretProvider for HostEnvironmentSecretProvider {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    fn resolve(
        &self,
        reference: &SecretReference,
        _audience: &str,
    ) -> Result<ResolvedSecret, CredentialBrokerError> {
        let variable = self
            .allowed
            .get(&reference.secret_id)
            .ok_or(CredentialBrokerError::SecretNotAllowed)?;
        let value =
            std::env::var(variable).map_err(|_| CredentialBrokerError::SecretUnavailable)?;
        ResolvedSecret::new(value, None)
    }
}

pub struct PrivateFileSecretProvider {
    provider_id: String,
    root: PathBuf,
}

impl PrivateFileSecretProvider {
    pub fn new(provider_id: String, root: PathBuf) -> Result<Self, CredentialBrokerError> {
        if !valid_identifier(&provider_id) {
            return Err(CredentialBrokerError::InvalidProvider);
        }
        let root = root.canonicalize().map_err(CredentialBrokerError::Io)?;
        if !root.is_dir() {
            return Err(CredentialBrokerError::InvalidProviderRoot);
        }
        Ok(Self { provider_id, root })
    }
}

impl SecretProvider for PrivateFileSecretProvider {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    fn resolve(
        &self,
        reference: &SecretReference,
        _audience: &str,
    ) -> Result<ResolvedSecret, CredentialBrokerError> {
        let relative = Path::new(&reference.secret_id);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(CredentialBrokerError::SecretNotAllowed);
        }
        let path = self.root.join(relative);
        let metadata = fs::symlink_metadata(&path).map_err(CredentialBrokerError::Io)?;
        if !metadata.file_type().is_file() {
            return Err(CredentialBrokerError::InvalidSecretFile);
        }
        #[cfg(unix)]
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(CredentialBrokerError::InvalidSecretFile);
        }
        let canonical = path.canonicalize().map_err(CredentialBrokerError::Io)?;
        if !canonical.starts_with(&self.root) {
            return Err(CredentialBrokerError::SecretNotAllowed);
        }
        let bytes = fs::read(canonical).map_err(CredentialBrokerError::Io)?;
        if bytes.len() > MAX_SECRET_BYTES {
            return Err(CredentialBrokerError::InvalidSecretValue);
        }
        let value =
            String::from_utf8(bytes).map_err(|_| CredentialBrokerError::InvalidSecretValue)?;
        ResolvedSecret::new(value.trim_end_matches(['\r', '\n']).to_owned(), None)
    }
}

fn private_runtime_directory(path: &Path) -> Result<PathBuf, CredentialBrokerError> {
    fs::create_dir_all(path).map_err(CredentialBrokerError::Io)?;
    let metadata = fs::symlink_metadata(path).map_err(CredentialBrokerError::Io)?;
    if !metadata.file_type().is_dir() {
        return Err(CredentialBrokerError::InvalidPrivateFileTarget);
    }
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(CredentialBrokerError::Io)?;
    let canonical = path.canonicalize().map_err(CredentialBrokerError::Io)?;
    if !canonical.is_dir() {
        return Err(CredentialBrokerError::InvalidPrivateFileTarget);
    }
    Ok(canonical)
}

#[derive(Default)]
struct PendingPrivateFiles(Vec<PathBuf>);

impl Drop for PendingPrivateFiles {
    fn drop(&mut self) {
        for path in self.0.drain(..) {
            let _ = fs::remove_file(path);
        }
    }
}

#[derive(Default)]
struct PendingVariables(BTreeMap<String, String>);

impl Drop for PendingVariables {
    fn drop(&mut self) {
        for value in self.0.values_mut() {
            unsafe { value.as_bytes_mut().fill(0) };
        }
    }
}

fn write_private_secret(
    root: &Path,
    relative: &Path,
    value: &str,
) -> Result<PathBuf, CredentialBrokerError> {
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(CredentialBrokerError::InvalidPrivateFileTarget);
    }
    let path = root.join(relative);
    let parent_relative = relative
        .parent()
        .ok_or(CredentialBrokerError::InvalidPrivateFileTarget)?;
    let mut parent = root.to_path_buf();
    for component in parent_relative.components() {
        let Component::Normal(component) = component else {
            return Err(CredentialBrokerError::InvalidPrivateFileTarget);
        };
        parent.push(component);
        match fs::symlink_metadata(&parent) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => return Err(CredentialBrokerError::InvalidPrivateFileTarget),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&parent).map_err(CredentialBrokerError::Io)?;
            }
            Err(error) => return Err(CredentialBrokerError::Io(error)),
        }
        #[cfg(unix)]
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))
            .map_err(CredentialBrokerError::Io)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&path).map_err(CredentialBrokerError::Io)?;
    file.write_all(value.as_bytes())
        .map_err(CredentialBrokerError::Io)?;
    file.sync_all().map_err(CredentialBrokerError::Io)?;
    Ok(path)
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_environment_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[derive(Debug, Error)]
pub enum CredentialBrokerError {
    #[error("credential provider is invalid")]
    InvalidProvider,
    #[error("credential provider root is invalid")]
    InvalidProviderRoot,
    #[error("credential provider is already registered: {0}")]
    DuplicateProvider(String),
    #[error("credential provider is unavailable: {0}")]
    ProviderMissing(String),
    #[error("credential provider is unsupported on this platform")]
    ProviderUnsupported,
    #[error("credential provider lookup failed")]
    ProviderFailed,
    #[error("credential provider lookup timed out")]
    ProviderTimedOut,
    #[error("credential provider process failed: {0}")]
    ProviderIo(#[source] std::io::Error),
    #[error("credential reference is not allowlisted")]
    SecretNotAllowed,
    #[error("credential value is unavailable")]
    SecretUnavailable,
    #[error("credential value is invalid or exceeds its bound")]
    InvalidSecretValue,
    #[error("credential file is not a private regular file")]
    InvalidSecretFile,
    #[error("credential provider version does not match the reviewed reference")]
    VersionMismatch,
    #[error("credential lease identity or lifetime is invalid")]
    InvalidLease,
    #[error("credential exposure does not match its reviewed target")]
    InvalidExposure,
    #[error("credential target is duplicated: {0}")]
    DuplicateTarget(String),
    #[error("private credential target is invalid")]
    InvalidPrivateFileTarget,
    #[error("credential broker state is unavailable")]
    StatePoisoned,
    #[error("credential materialization I/O failed: {0}")]
    Io(#[source] std::io::Error),
    #[error("credential launch plan is invalid: {0}")]
    Plan(#[source] hyper_term_drivers::LocalMcpPlanError),
    #[error("credential HTTP plan is invalid: {0}")]
    RemotePlan(#[source] hyper_term_drivers::RemoteMcpPlanError),
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hyper_term_protocol::{BindingLifetime, BindingScope};
    use tempfile::tempdir;

    use super::*;

    struct FixtureProvider {
        resolutions: Arc<AtomicUsize>,
    }

    impl SecretProvider for FixtureProvider {
        fn provider_id(&self) -> &str {
            "fixture"
        }

        fn resolve(
            &self,
            reference: &SecretReference,
            audience: &str,
        ) -> Result<ResolvedSecret, CredentialBrokerError> {
            if audience != "reviewed-server" {
                return Err(CredentialBrokerError::SecretNotAllowed);
            }
            self.resolutions.fetch_add(1, Ordering::SeqCst);
            ResolvedSecret::new(
                format!("raw-secret-{}", reference.secret_id),
                Some("v1".into()),
            )
        }
    }

    #[test]
    fn materialization_is_late_redacted_and_cleans_private_files() {
        let directory = tempdir().unwrap();
        let runtime_temp = directory.path().join("runtime");
        let resolutions = Arc::new(AtomicUsize::new(0));
        let broker = CredentialBroker::default();
        broker
            .register(Arc::new(FixtureProvider {
                resolutions: Arc::clone(&resolutions),
            }))
            .unwrap();
        assert_eq!(resolutions.load(Ordering::SeqCst), 0);
        let operation_id = OperationId::new();
        let requirements = vec![requirement(
            "token-file",
            "token",
            "FIXTURE_TOKEN_FILE",
            CredentialExposure::PrivateFile {
                relative_path: "credentials/token".into(),
            },
        )];

        let materialized = broker
            .materialize_process_environment(
                operation_id,
                4,
                100,
                200,
                &runtime_temp,
                &requirements,
            )
            .unwrap();
        assert_eq!(resolutions.load(Ordering::SeqCst), 1);
        let target = runtime_temp.join("credentials/token");
        assert_eq!(fs::read_to_string(&target).unwrap(), "raw-secret-token");
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let receipt = serde_json::to_string(materialized.credential_receipts()).unwrap();
        assert!(receipt.contains("token-file"));
        assert!(!receipt.contains("raw-secret-token"));

        drop(materialized);
        assert!(!target.exists());
    }

    #[test]
    fn wrong_audience_and_version_fail_without_a_receipt() {
        let directory = tempdir().unwrap();
        let broker = CredentialBroker::default();
        broker
            .register(Arc::new(FixtureProvider {
                resolutions: Arc::new(AtomicUsize::new(0)),
            }))
            .unwrap();
        let mut wrong_audience = requirement(
            "token",
            "token",
            "FIXTURE_TOKEN",
            CredentialExposure::Environment {
                name: "FIXTURE_TOKEN".into(),
            },
        );
        wrong_audience.audience = "other-server".into();
        assert!(matches!(
            broker.materialize_process_environment(
                OperationId::new(),
                1,
                100,
                200,
                &directory.path().join("runtime-a"),
                &[wrong_audience],
            ),
            Err(CredentialBrokerError::SecretNotAllowed)
        ));

        let mut wrong_version = requirement(
            "token",
            "token",
            "FIXTURE_TOKEN",
            CredentialExposure::Environment {
                name: "FIXTURE_TOKEN".into(),
            },
        );
        wrong_version.reference.version = Some("v2".into());
        assert!(matches!(
            broker.materialize_process_environment(
                OperationId::new(),
                1,
                100,
                200,
                &directory.path().join("runtime-b"),
                &[wrong_version],
            ),
            Err(CredentialBrokerError::VersionMismatch)
        ));
    }

    #[test]
    fn http_authorization_is_late_and_only_redacted_metadata_is_serializable() {
        let resolutions = Arc::new(AtomicUsize::new(0));
        let broker = CredentialBroker::default();
        broker
            .register(Arc::new(FixtureProvider {
                resolutions: Arc::clone(&resolutions),
            }))
            .unwrap();
        let mut request = requirement(
            "oauth-token",
            "oauth",
            "Authorization",
            CredentialExposure::HttpHeader {
                name: "Authorization".into(),
            },
        );
        request.scope = BindingScope::Server;
        assert_eq!(resolutions.load(Ordering::SeqCst), 0);
        let materialized = broker
            .materialize_http_authorization(OperationId::new(), 4, 100, 200, &request)
            .unwrap();
        assert_eq!(resolutions.load(Ordering::SeqCst), 1);
        let receipt = serde_json::to_string(materialized.credential_receipts()).unwrap();
        assert!(receipt.contains("oauth-token"));
        assert!(receipt.contains("http_header"));
        assert!(receipt.contains("Authorization"));
        assert!(!receipt.contains("raw-secret-oauth"));
    }

    #[cfg(unix)]
    #[test]
    fn private_file_delivery_rejects_symlinked_parent_and_cleans_partial_output() {
        use std::os::unix::fs::symlink;

        let directory = tempdir().unwrap();
        let runtime = directory.path().join("runtime");
        let outside = directory.path().join("outside");
        fs::create_dir_all(&runtime).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, runtime.join("credentials")).unwrap();
        let broker = CredentialBroker::default();
        broker
            .register(Arc::new(FixtureProvider {
                resolutions: Arc::new(AtomicUsize::new(0)),
            }))
            .unwrap();
        let request = requirement(
            "token-file",
            "token",
            "FIXTURE_TOKEN_FILE",
            CredentialExposure::PrivateFile {
                relative_path: "credentials/token".into(),
            },
        );
        assert!(matches!(
            broker.materialize_process_environment(
                OperationId::new(),
                1,
                100,
                200,
                &runtime,
                &[request],
            ),
            Err(CredentialBrokerError::InvalidPrivateFileTarget)
        ));
        assert!(!outside.join("token").exists());
    }

    fn requirement(
        binding_id: &str,
        secret_id: &str,
        target_name: &str,
        exposure: CredentialExposure,
    ) -> CredentialRequirement {
        CredentialRequirement {
            binding_id: binding_id.into(),
            reference: SecretReference {
                provider_id: "fixture".into(),
                secret_id: secret_id.into(),
                version: Some("v1".into()),
            },
            target_name: target_name.into(),
            audience: "reviewed-server".into(),
            scope: BindingScope::ProcessTree,
            lifetime: BindingLifetime::Server,
            exposure,
        }
    }
}
