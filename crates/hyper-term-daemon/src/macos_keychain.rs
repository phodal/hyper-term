use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::io::Read as _;
#[cfg(target_os = "macos")]
use std::os::unix::process::CommandExt as _;
#[cfg(all(test, target_os = "macos"))]
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};

use hyper_term_protocol::SecretReference;

use crate::{CredentialBrokerError, ResolvedSecret, SecretProvider};

const PROVIDER_ID: &str = "macos-keychain";
#[cfg(target_os = "macos")]
const SECURITY_EXECUTABLE: &str = "/usr/bin/security";
#[cfg(target_os = "macos")]
const SECURITY_ITEM_NOT_FOUND: i32 = 44;
#[cfg(target_os = "macos")]
const DEFAULT_LOOKUP_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_KEYCHAIN_ATTRIBUTE_BYTES: usize = 256;
#[cfg(target_os = "macos")]
const MAX_KEYCHAIN_SECRET_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MacosKeychainItem {
    pub service: String,
    pub account: String,
}

impl MacosKeychainItem {
    pub fn new(service: String, account: String) -> Result<Self, CredentialBrokerError> {
        if !valid_keychain_attribute(&service) || !valid_keychain_attribute(&account) {
            return Err(CredentialBrokerError::InvalidProvider);
        }
        Ok(Self { service, account })
    }
}

pub struct MacosKeychainSecretProvider {
    allowed: BTreeMap<String, MacosKeychainItem>,
    #[cfg(target_os = "macos")]
    security_executable: PathBuf,
    #[cfg(target_os = "macos")]
    keychain_path: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    lookup_timeout: Duration,
}

impl MacosKeychainSecretProvider {
    pub fn new(
        allowed: BTreeMap<String, MacosKeychainItem>,
    ) -> Result<Self, CredentialBrokerError> {
        validate_allowed(&allowed)?;
        Ok(Self {
            allowed,
            #[cfg(target_os = "macos")]
            security_executable: PathBuf::from(SECURITY_EXECUTABLE),
            #[cfg(target_os = "macos")]
            keychain_path: None,
            #[cfg(target_os = "macos")]
            lookup_timeout: DEFAULT_LOOKUP_TIMEOUT,
        })
    }

    #[cfg(all(test, target_os = "macos"))]
    fn new_for_test(
        allowed: BTreeMap<String, MacosKeychainItem>,
        security_executable: PathBuf,
        keychain_path: Option<PathBuf>,
        lookup_timeout: Duration,
    ) -> Result<Self, CredentialBrokerError> {
        validate_allowed(&allowed)?;
        if !security_executable.is_absolute() || !security_executable.is_file() {
            return Err(CredentialBrokerError::InvalidProvider);
        }
        if keychain_path
            .as_deref()
            .is_some_and(|path| !path.is_absolute() || !path.is_file())
        {
            return Err(CredentialBrokerError::InvalidProvider);
        }
        Ok(Self {
            allowed,
            security_executable,
            keychain_path,
            lookup_timeout,
        })
    }

    #[cfg(target_os = "macos")]
    fn resolve_item(
        &self,
        item: &MacosKeychainItem,
    ) -> Result<ResolvedSecret, CredentialBrokerError> {
        let mut command = Command::new(&self.security_executable);
        command
            .env_clear()
            .args([
                "find-generic-password",
                "-s",
                &item.service,
                "-a",
                &item.account,
                "-w",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command.process_group(0);
        if let Some(path) = &self.keychain_path {
            command.arg(path);
        }
        let mut child = command.spawn().map_err(CredentialBrokerError::ProviderIo)?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or(CredentialBrokerError::ProviderFailed)?;
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout
                .by_ref()
                .take(MAX_KEYCHAIN_SECRET_BYTES + 1)
                .read_to_end(&mut bytes)
                .map(|_| bytes)
        });
        let deadline = Instant::now() + self.lookup_timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => {
                    terminate_security_lookup(&mut child);
                    zero_reader_result(reader);
                    return Err(CredentialBrokerError::ProviderTimedOut);
                }
                Err(error) => {
                    terminate_security_lookup(&mut child);
                    zero_reader_result(reader);
                    return Err(CredentialBrokerError::ProviderIo(error));
                }
            }
        };
        let mut bytes = reader
            .join()
            .map_err(|_| CredentialBrokerError::ProviderFailed)?
            .map_err(CredentialBrokerError::ProviderIo)?;
        if !status.success() {
            bytes.fill(0);
            return if status.code() == Some(SECURITY_ITEM_NOT_FOUND) {
                Err(CredentialBrokerError::SecretUnavailable)
            } else {
                Err(CredentialBrokerError::ProviderFailed)
            };
        }
        if bytes.is_empty() || bytes.len() as u64 > MAX_KEYCHAIN_SECRET_BYTES {
            bytes.fill(0);
            return Err(CredentialBrokerError::InvalidSecretValue);
        }
        let mut value = match String::from_utf8(bytes) {
            Ok(value) => value,
            Err(error) => {
                let mut bytes = error.into_bytes();
                bytes.fill(0);
                return Err(CredentialBrokerError::InvalidSecretValue);
            }
        };
        while matches!(value.as_bytes().last(), Some(b'\r' | b'\n')) {
            value.pop();
        }
        ResolvedSecret::new(value, None)
    }
}

#[cfg(target_os = "macos")]
fn terminate_security_lookup(child: &mut std::process::Child) {
    let process_group = -(child.id() as i32);
    // SAFETY: this process group was created exclusively for this lookup.
    unsafe { libc::kill(process_group, libc::SIGKILL) };
    let _ = child.kill();
    let _ = child.wait();
}

impl SecretProvider for MacosKeychainSecretProvider {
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
        #[cfg(target_os = "macos")]
        {
            self.resolve_item(item)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = item;
            Err(CredentialBrokerError::ProviderUnsupported)
        }
    }
}

fn validate_allowed(
    allowed: &BTreeMap<String, MacosKeychainItem>,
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

fn valid_keychain_attribute(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_KEYCHAIN_ATTRIBUTE_BYTES
        && !value.chars().any(char::is_control)
}

#[cfg(target_os = "macos")]
fn zero_reader_result(reader: std::thread::JoinHandle<std::io::Result<Vec<u8>>>) {
    if let Ok(Ok(mut bytes)) = reader.join() {
        bytes.fill(0);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn item() -> MacosKeychainItem {
        MacosKeychainItem::new("dev.hyper-term.remote-mcp.docs".into(), "docs".into()).unwrap()
    }

    #[test]
    fn provider_uses_an_exact_bounded_security_lookup() {
        let temporary = tempfile::tempdir().unwrap();
        let executable = temporary.path().join("security-fixture");
        std::fs::write(
            &executable,
            "#!/bin/sh\n[ \"$1 $2 $3 $4 $5 $6\" = \"find-generic-password -s dev.hyper-term.remote-mcp.docs -a docs -w\" ] || exit 2\nprintf 'keychain-secret\\n'\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let provider = MacosKeychainSecretProvider::new_for_test(
            BTreeMap::from([("docs-token".into(), item())]),
            executable,
            None,
            Duration::from_secs(30),
        )
        .unwrap();
        let secret = provider
            .resolve(
                &SecretReference {
                    provider_id: PROVIDER_ID.into(),
                    secret_id: "docs-token".into(),
                    version: None,
                },
                "mcp.example.test",
            )
            .unwrap();
        assert_eq!(secret.value_for_test(), "keychain-secret");
        assert_eq!(secret.version_for_test(), None);
    }

    #[test]
    fn provider_times_out_and_rejects_unallowlisted_items() {
        let temporary = tempfile::tempdir().unwrap();
        let executable = temporary.path().join("security-fixture");
        std::fs::write(&executable, "#!/bin/sh\n/bin/sleep 5\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let provider = MacosKeychainSecretProvider::new_for_test(
            BTreeMap::from([("docs-token".into(), item())]),
            executable,
            None,
            Duration::from_millis(20),
        )
        .unwrap();
        let started = Instant::now();
        assert!(matches!(
            provider.resolve(
                &SecretReference {
                    provider_id: PROVIDER_ID.into(),
                    secret_id: "other-token".into(),
                    version: None,
                },
                "mcp.example.test",
            ),
            Err(CredentialBrokerError::SecretNotAllowed)
        ));
        assert!(matches!(
            provider.resolve(
                &SecretReference {
                    provider_id: PROVIDER_ID.into(),
                    secret_id: "docs-token".into(),
                    version: None,
                },
                "mcp.example.test",
            ),
            Err(CredentialBrokerError::ProviderTimedOut)
        ));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "timeout must reap the complete lookup process group"
        );
    }

    #[test]
    fn real_temporary_keychain_round_trips_without_touching_the_login_keychain() {
        let temporary = tempfile::tempdir().unwrap();
        let keychain = temporary.path().join("remote-mcp-smoke.keychain-db");
        security(&["create-keychain", "-p", "fixture-password", path(&keychain)]);
        security(&["unlock-keychain", "-p", "fixture-password", path(&keychain)]);
        security(&[
            "add-generic-password",
            "-a",
            "docs",
            "-s",
            "dev.hyper-term.remote-mcp.docs",
            "-w",
            "temporary-keychain-secret",
            path(&keychain),
        ]);
        let provider = MacosKeychainSecretProvider::new_for_test(
            BTreeMap::from([("docs-token".into(), item())]),
            PathBuf::from(SECURITY_EXECUTABLE),
            Some(keychain.clone()),
            Duration::from_secs(2),
        )
        .unwrap();
        let secret = provider
            .resolve(
                &SecretReference {
                    provider_id: PROVIDER_ID.into(),
                    secret_id: "docs-token".into(),
                    version: None,
                },
                "mcp.example.test",
            )
            .unwrap();
        assert_eq!(secret.value_for_test(), "temporary-keychain-secret");
        drop(secret);
        security(&["delete-keychain", path(&keychain)]);
    }

    fn security(arguments: &[&str]) {
        assert!(
            Command::new(SECURITY_EXECUTABLE)
                .args(arguments)
                .status()
                .unwrap()
                .success()
        );
    }

    fn path(path: &Path) -> &str {
        path.to_str().unwrap()
    }
}
