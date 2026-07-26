use std::fmt;
use std::sync::Arc;

use uuid::Uuid;

const DESKTOP_CONTROL_CREDENTIAL_BYTES: usize = 64;

/// A launch-scoped credential for hyperd's privileged desktop control plane.
///
/// The value is deliberately absent from `Debug` output and must never be
/// forwarded to a WebView or an Agent provider. The desktop supervisor creates
/// a fresh value for each launch and keeps it inside the Rust authority layer.
#[derive(Clone)]
pub struct DesktopControlCredential(Arc<str>);

impl DesktopControlCredential {
    pub fn generate() -> Self {
        let first = Uuid::new_v4().simple();
        let second = Uuid::new_v4().simple();
        Self(Arc::from(format!("{first}{second}")))
    }

    pub fn from_secret(secret: impl Into<String>) -> Result<Self, DesktopControlCredentialError> {
        let secret = secret.into();
        if secret.len() != DESKTOP_CONTROL_CREDENTIAL_BYTES
            || !secret.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(DesktopControlCredentialError);
        }
        Ok(Self(Arc::from(secret.to_ascii_lowercase())))
    }

    /// Exposes the credential only for a trusted HTRM client handshake.
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    pub(crate) fn matches(&self, candidate: Option<&str>) -> bool {
        let Some(candidate) = candidate else {
            return false;
        };
        constant_time_eq(self.0.as_bytes(), candidate.as_bytes())
    }
}

impl fmt::Debug for DesktopControlCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DesktopControlCredential([redacted])")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DesktopControlCredentialError;

impl fmt::Display for DesktopControlCredentialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("desktop control credential must be exactly 64 hexadecimal bytes")
    }
}

impl std::error::Error for DesktopControlCredentialError {}

fn constant_time_eq(expected: &[u8], candidate: &[u8]) -> bool {
    let mut difference = expected.len() ^ candidate.len();
    let maximum = expected.len().max(candidate.len());
    for index in 0..maximum {
        let left = expected.get(index).copied().unwrap_or_default();
        let right = candidate.get(index).copied().unwrap_or_default();
        difference |= usize::from(left ^ right);
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_credentials_are_valid_unique_and_redacted() {
        let first = DesktopControlCredential::generate();
        let second = DesktopControlCredential::generate();
        assert_eq!(
            first.expose_secret().len(),
            DESKTOP_CONTROL_CREDENTIAL_BYTES
        );
        assert_ne!(first.expose_secret(), second.expose_secret());
        assert_eq!(format!("{first:?}"), "DesktopControlCredential([redacted])");
        assert!(first.matches(Some(first.expose_secret())));
        assert!(!first.matches(Some(second.expose_secret())));
        assert!(!first.matches(None));
    }

    #[test]
    fn imported_credentials_have_a_strict_bounded_shape() {
        assert!(DesktopControlCredential::from_secret("a".repeat(64)).is_ok());
        assert!(DesktopControlCredential::from_secret("a".repeat(63)).is_err());
        assert!(DesktopControlCredential::from_secret("z".repeat(64)).is_err());
    }
}
