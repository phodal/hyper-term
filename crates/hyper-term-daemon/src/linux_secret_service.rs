use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::io::Read;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt as _;
#[cfg(all(test, target_os = "linux"))]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

use hyper_term_protocol::SecretReference;

use crate::{CredentialBrokerError, ResolvedSecret, SecretProvider};

const PROVIDER_ID: &str = "linux-secret-service";
#[cfg(target_os = "linux")]
const SECRET_TOOL_EXECUTABLE: &str = "/usr/bin/secret-tool";
#[cfg(target_os = "linux")]
const DEFAULT_LOOKUP_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_ATTRIBUTES: usize = 8;
const MAX_ATTRIBUTE_NAME_BYTES: usize = 64;
const MAX_ATTRIBUTE_VALUE_BYTES: usize = 256;
#[cfg(target_os = "linux")]
const MAX_SECRET_BYTES: u64 = 64 * 1024;
#[cfg(target_os = "linux")]
const MAX_DIAGNOSTIC_BYTES: u64 = 4 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinuxSecretServiceItem {
    pub attributes: BTreeMap<String, String>,
}

impl LinuxSecretServiceItem {
    pub fn new(attributes: BTreeMap<String, String>) -> Result<Self, CredentialBrokerError> {
        if attributes.is_empty()
            || attributes.len() > MAX_ATTRIBUTES
            || attributes
                .iter()
                .any(|(name, value)| !valid_attribute_name(name) || !valid_attribute_value(value))
        {
            return Err(CredentialBrokerError::InvalidProvider);
        }
        Ok(Self { attributes })
    }
}

pub struct LinuxSecretServiceSecretProvider {
    allowed: BTreeMap<String, LinuxSecretServiceItem>,
    #[cfg(target_os = "linux")]
    secret_tool_executable: PathBuf,
    #[cfg(target_os = "linux")]
    lookup_timeout: Duration,
}

impl LinuxSecretServiceSecretProvider {
    pub fn new(
        allowed: BTreeMap<String, LinuxSecretServiceItem>,
    ) -> Result<Self, CredentialBrokerError> {
        validate_allowed(&allowed)?;
        Ok(Self {
            allowed,
            #[cfg(target_os = "linux")]
            secret_tool_executable: PathBuf::from(SECRET_TOOL_EXECUTABLE),
            #[cfg(target_os = "linux")]
            lookup_timeout: DEFAULT_LOOKUP_TIMEOUT,
        })
    }

    #[cfg(all(test, target_os = "linux"))]
    fn new_for_test(
        allowed: BTreeMap<String, LinuxSecretServiceItem>,
        secret_tool_executable: PathBuf,
        lookup_timeout: Duration,
    ) -> Result<Self, CredentialBrokerError> {
        validate_allowed(&allowed)?;
        if !secret_tool_executable.is_absolute() || !secret_tool_executable.is_file() {
            return Err(CredentialBrokerError::InvalidProvider);
        }
        Ok(Self {
            allowed,
            secret_tool_executable,
            lookup_timeout,
        })
    }

    #[cfg(target_os = "linux")]
    fn resolve_item(
        &self,
        item: &LinuxSecretServiceItem,
    ) -> Result<ResolvedSecret, CredentialBrokerError> {
        let metadata = std::fs::metadata(&self.secret_tool_executable)
            .map_err(CredentialBrokerError::ProviderIo)?;
        if !metadata.is_file() {
            return Err(CredentialBrokerError::ProviderUnsupported);
        }
        let uid = unsafe { libc::geteuid() };
        let runtime_directory = format!("/run/user/{uid}");
        let bus_address = format!("unix:path={runtime_directory}/bus");
        let mut command = Command::new(&self.secret_tool_executable);
        command
            .env_clear()
            .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
            .env("XDG_RUNTIME_DIR", runtime_directory)
            .env("LANG", "C.UTF-8")
            .args(["lookup", "--"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        for (name, value) in &item.attributes {
            command.arg(name).arg(value);
        }
        let mut child = command.spawn().map_err(CredentialBrokerError::ProviderIo)?;
        let stdout = child
            .stdout
            .take()
            .ok_or(CredentialBrokerError::ProviderFailed)?;
        let stderr = child
            .stderr
            .take()
            .ok_or(CredentialBrokerError::ProviderFailed)?;
        let stdout_reader = bounded_reader(stdout, MAX_SECRET_BYTES + 1);
        let stderr_reader = bounded_reader(stderr, MAX_DIAGNOSTIC_BYTES + 1);
        let deadline = Instant::now() + self.lookup_timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => {
                    terminate_lookup(&mut child);
                    zero_reader_result(stdout_reader);
                    zero_reader_result(stderr_reader);
                    return Err(CredentialBrokerError::ProviderTimedOut);
                }
                Err(error) => {
                    terminate_lookup(&mut child);
                    zero_reader_result(stdout_reader);
                    zero_reader_result(stderr_reader);
                    return Err(CredentialBrokerError::ProviderIo(error));
                }
            }
        };
        let mut stdout = join_reader(stdout_reader)?;
        let mut stderr = join_reader(stderr_reader)?;
        if !status.success() {
            let missing = status.code() == Some(1) && stdout.is_empty() && stderr.is_empty();
            stdout.fill(0);
            stderr.fill(0);
            return if missing {
                Err(CredentialBrokerError::SecretUnavailable)
            } else {
                Err(CredentialBrokerError::ProviderFailed)
            };
        }
        stderr.fill(0);
        if stdout.is_empty() || stdout.len() as u64 > MAX_SECRET_BYTES {
            stdout.fill(0);
            return Err(CredentialBrokerError::InvalidSecretValue);
        }
        let value = match String::from_utf8(stdout) {
            Ok(value) => value,
            Err(error) => {
                let mut bytes = error.into_bytes();
                bytes.fill(0);
                return Err(CredentialBrokerError::InvalidSecretValue);
            }
        };
        ResolvedSecret::new(value, None)
    }
}

#[cfg(target_os = "linux")]
fn bounded_reader(
    mut pipe: impl Read + Send + 'static,
    limit: u64,
) -> std::thread::JoinHandle<std::io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.by_ref().take(limit).read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

#[cfg(target_os = "linux")]
fn join_reader(
    reader: std::thread::JoinHandle<std::io::Result<Vec<u8>>>,
) -> Result<Vec<u8>, CredentialBrokerError> {
    reader
        .join()
        .map_err(|_| CredentialBrokerError::ProviderFailed)?
        .map_err(CredentialBrokerError::ProviderIo)
}

#[cfg(target_os = "linux")]
fn zero_reader_result(reader: std::thread::JoinHandle<std::io::Result<Vec<u8>>>) {
    if let Ok(Ok(mut bytes)) = reader.join() {
        bytes.fill(0);
    }
}

#[cfg(target_os = "linux")]
fn terminate_lookup(child: &mut std::process::Child) {
    let process_group = -(child.id() as i32);
    // SAFETY: this process group was created exclusively for this lookup.
    unsafe { libc::kill(process_group, libc::SIGKILL) };
    let _ = child.kill();
    let _ = child.wait();
}

impl SecretProvider for LinuxSecretServiceSecretProvider {
    fn provider_id(&self) -> &str {
        PROVIDER_ID
    }

    fn resolve(
        &self,
        reference: &SecretReference,
        _audience: &str,
    ) -> Result<ResolvedSecret, CredentialBrokerError> {
        let item = self
            .allowed
            .get(&reference.secret_id)
            .ok_or(CredentialBrokerError::SecretNotAllowed)?;
        #[cfg(target_os = "linux")]
        {
            self.resolve_item(item)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = item;
            Err(CredentialBrokerError::ProviderUnsupported)
        }
    }
}

fn validate_allowed(
    allowed: &BTreeMap<String, LinuxSecretServiceItem>,
) -> Result<(), CredentialBrokerError> {
    if allowed.is_empty() || allowed.keys().any(|secret_id| !valid_identifier(secret_id)) {
        return Err(CredentialBrokerError::InvalidProvider);
    }
    Ok(())
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_attribute_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ATTRIBUTE_NAME_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_attribute_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ATTRIBUTE_VALUE_BYTES
        && !value.chars().any(char::is_control)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn item() -> LinuxSecretServiceItem {
        LinuxSecretServiceItem::new(BTreeMap::from([
            ("account".into(), "docs".into()),
            ("service".into(), "dev.hyper-term.remote-mcp.docs".into()),
        ]))
        .unwrap()
    }

    fn provider(executable: &Path, timeout: Duration) -> LinuxSecretServiceSecretProvider {
        LinuxSecretServiceSecretProvider::new_for_test(
            BTreeMap::from([("docs-token".into(), item())]),
            executable.to_owned(),
            timeout,
        )
        .unwrap()
    }

    fn reference(secret_id: &str) -> SecretReference {
        SecretReference {
            provider_id: PROVIDER_ID.into(),
            secret_id: secret_id.into(),
            version: None,
        }
    }

    #[test]
    fn provider_uses_an_exact_bounded_secret_tool_lookup() {
        let temporary = tempfile::tempdir().unwrap();
        let executable = temporary.path().join("secret-tool-fixture");
        std::fs::write(
            &executable,
            "#!/bin/sh\n[ \"$1 $2 $3 $4 $5 $6\" = \"lookup -- account docs service dev.hyper-term.remote-mcp.docs\" ] || exit 2\nprintf 'secret-service-token'\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let secret = provider(&executable, Duration::from_secs(2))
            .resolve(&reference("docs-token"), "mcp.example.test")
            .unwrap();
        assert_eq!(secret.value_for_test(), "secret-service-token");
        assert_eq!(secret.version_for_test(), None);
    }

    #[test]
    fn provider_distinguishes_missing_failure_timeout_and_unallowlisted_items() {
        let temporary = tempfile::tempdir().unwrap();
        let executable = temporary.path().join("secret-tool-fixture");
        std::fs::write(&executable, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let missing = provider(&executable, Duration::from_secs(2));
        assert!(matches!(
            missing.resolve(&reference("other-token"), "mcp.example.test"),
            Err(CredentialBrokerError::SecretNotAllowed)
        ));
        assert!(matches!(
            missing.resolve(&reference("docs-token"), "mcp.example.test"),
            Err(CredentialBrokerError::SecretUnavailable)
        ));

        std::fs::write(&executable, "#!/bin/sh\nprintf 'dbus failed' >&2\nexit 1\n").unwrap();
        let failed = provider(&executable, Duration::from_secs(2));
        assert!(matches!(
            failed.resolve(&reference("docs-token"), "mcp.example.test"),
            Err(CredentialBrokerError::ProviderFailed)
        ));

        std::fs::write(&executable, "#!/bin/sh\n/bin/sleep 5\n").unwrap();
        let timed = provider(&executable, Duration::from_millis(20));
        let started = Instant::now();
        assert!(matches!(
            timed.resolve(&reference("docs-token"), "mcp.example.test"),
            Err(CredentialBrokerError::ProviderTimedOut)
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn item_rejects_empty_oversized_and_unsafe_attributes() {
        assert!(matches!(
            LinuxSecretServiceItem::new(BTreeMap::new()),
            Err(CredentialBrokerError::InvalidProvider)
        ));
        assert!(matches!(
            LinuxSecretServiceItem::new(BTreeMap::from([("unsafe name".into(), "value".into())])),
            Err(CredentialBrokerError::InvalidProvider)
        ));
        assert!(matches!(
            LinuxSecretServiceItem::new(BTreeMap::from([("account".into(), "line\nbreak".into())])),
            Err(CredentialBrokerError::InvalidProvider)
        ));
        let too_many = (0..=MAX_ATTRIBUTES)
            .map(|index| (format!("key-{index}"), "value".into()))
            .collect();
        assert!(matches!(
            LinuxSecretServiceItem::new(too_many),
            Err(CredentialBrokerError::InvalidProvider)
        ));
    }

    #[test]
    fn real_temporary_secret_service_round_trips_without_persistent_storage() {
        if std::env::var_os("HYPER_TERM_REAL_SECRET_SERVICE").is_none() {
            return;
        }
        let service = format!("dev.hyper-term.secret-service-test.{}", std::process::id());
        let attributes = BTreeMap::from([
            ("account".into(), "docs".into()),
            ("service".into(), service.clone()),
        ]);
        let mut store = secret_tool_command();
        store
            .args([
                "store",
                "--label=Hyper Term Secret Service test",
                "--collection=session",
                "--",
                "account",
                "docs",
                "service",
                &service,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = store.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"temporary-secret-service-token")
            .unwrap();
        assert!(child.wait().unwrap().success());

        let provider = LinuxSecretServiceSecretProvider::new(BTreeMap::from([(
            "docs-token".into(),
            LinuxSecretServiceItem::new(attributes).unwrap(),
        )]))
        .unwrap();
        let secret = provider
            .resolve(&reference("docs-token"), "mcp.example.test")
            .unwrap();
        assert_eq!(secret.value_for_test(), "temporary-secret-service-token");
        drop(secret);

        assert!(
            secret_tool_command()
                .args(["clear", "--", "account", "docs", "service", &service])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
    }

    fn secret_tool_command() -> Command {
        let uid = unsafe { libc::geteuid() };
        let runtime_directory = format!("/run/user/{uid}");
        let mut command = Command::new(SECRET_TOOL_EXECUTABLE);
        command
            .env_clear()
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={runtime_directory}/bus"),
            )
            .env("XDG_RUNTIME_DIR", runtime_directory)
            .env("LANG", "C.UTF-8");
        command
    }
}
