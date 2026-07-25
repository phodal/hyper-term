#[cfg(target_os = "macos")]
use std::path::Path;
use std::path::PathBuf;

use hyper_term_core::{SandboxCompileRequest, SandboxError, SandboxLaunchPlan, SandboxLauncher};
use hyper_term_protocol::SandboxBackendKind;
use serde::Serialize;

#[cfg(target_os = "linux")]
use crate::LinuxBubblewrapLauncher;
#[cfg(target_os = "linux")]
use crate::probe_linux_bubblewrap;
#[cfg(target_os = "macos")]
use crate::{MACOS_SEATBELT_EXECUTABLE, MacOsSeatbeltLauncher};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeSandboxProviderStatus {
    Ready,
    BackendUnavailable,
    ProxyOnlyUnsupported,
    PlatformUnsupported,
}

impl NativeSandboxProviderStatus {
    pub fn is_ready(self) -> bool {
        self == Self::Ready
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeSandboxCapabilities {
    pub backend: Option<SandboxBackendKind>,
    pub offline_ready: bool,
    pub provider_status: NativeSandboxProviderStatus,
}

/// Probes the native backend before providers are advertised as startable.
/// Provider refreshes intentionally rerun this probe so repairing the host
/// sandbox does not require restarting the daemon. Final launches still
/// recompile and revalidate the exact operation profile; this is readiness
/// evidence, not an authority lease.
pub fn native_sandbox_capabilities() -> NativeSandboxCapabilities {
    probe_native_sandbox_capabilities()
}

fn probe_native_sandbox_capabilities() -> NativeSandboxCapabilities {
    #[cfg(target_os = "macos")]
    {
        let available = Path::new(MACOS_SEATBELT_EXECUTABLE).is_file();
        NativeSandboxCapabilities {
            backend: Some(SandboxBackendKind::MacOsSeatbelt),
            offline_ready: available,
            provider_status: if available {
                NativeSandboxProviderStatus::Ready
            } else {
                NativeSandboxProviderStatus::BackendUnavailable
            },
        }
    }
    #[cfg(target_os = "linux")]
    {
        let available = probe_linux_bubblewrap().is_ok();
        NativeSandboxCapabilities {
            backend: Some(SandboxBackendKind::LinuxBubblewrap),
            offline_ready: available,
            provider_status: if available {
                NativeSandboxProviderStatus::ProxyOnlyUnsupported
            } else {
                NativeSandboxProviderStatus::BackendUnavailable
            },
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        NativeSandboxCapabilities {
            backend: None,
            offline_ready: false,
            provider_status: NativeSandboxProviderStatus::PlatformUnsupported,
        }
    }
}

/// Selects the native enforcement backend from the host platform.
///
/// The dispatcher has no compatibility fallback. A platform without a
/// qualified backend receives an explicit error while ordinary user terminals
/// remain outside this Agent-only port.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeSandboxLauncher;

impl SandboxLauncher for NativeSandboxLauncher {
    fn compile(&self, request: &SandboxCompileRequest) -> Result<SandboxLaunchPlan, SandboxError> {
        #[cfg(target_os = "macos")]
        {
            MacOsSeatbeltLauncher.compile(request)
        }
        #[cfg(target_os = "linux")]
        {
            LinuxBubblewrapLauncher.compile(request)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = request;
            Err(SandboxError::Backend(
                "no qualified native sandbox backend is available on this platform".into(),
            ))
        }
    }
}

/// Read-only runtime roots selected by Rust for the current native platform.
/// Callers still add the exact executable, workspace, and scratch paths.
pub fn native_runtime_read_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    const CANDIDATES: &[&str] = &["/System", "/usr", "/bin", "/sbin", "/Library"];
    #[cfg(target_os = "linux")]
    const CANDIDATES: &[&str] = &["/usr", "/bin", "/sbin", "/lib", "/lib64"];
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    const CANDIDATES: &[&str] = &[];

    CANDIDATES
        .iter()
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_runtime_roots_exist_and_are_absolute() {
        let roots = native_runtime_read_paths();
        assert!(!roots.is_empty());
        assert!(roots.iter().all(|path| path.is_absolute() && path.exists()));
    }

    #[test]
    fn native_capability_probe_matches_the_selected_backend() {
        let capabilities = native_sandbox_capabilities();
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                capabilities.backend,
                Some(SandboxBackendKind::MacOsSeatbelt)
            );
            assert!(capabilities.offline_ready);
            assert_eq!(
                capabilities.provider_status,
                NativeSandboxProviderStatus::Ready
            );
        }
        #[cfg(target_os = "linux")]
        if std::env::var_os("HYPER_TERM_REQUIRE_BWRAP").is_some() {
            assert!(capabilities.offline_ready);
            assert_eq!(
                capabilities.provider_status,
                NativeSandboxProviderStatus::ProxyOnlyUnsupported
            );
        }
    }
}
