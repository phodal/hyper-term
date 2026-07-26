//! Option parsing helpers and non-authoritative desktop launch values.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use uuid::Uuid;

pub(super) const DESKTOP_HELP: &str = "Hyper Term desktop host\n\nUsage: hyper-term-desktop [OPTIONS]\n\n\
Options:\n  --ui PATH                 Native renderer executable\n  \
--terminal-assets PATH    Built terminal renderer directory\n  \
--workbench-assets PATH   Built trusted artifact Workbench directory\n  \
--bug-capsule PATH        Open a bounded replay-only Bug Capsule\n  \
--state-dir PATH          Durable Hyper Term state\n  \
--shell-cwd PATH          Initial directory for new shells\n  \
--codex PATH              Codex executable for Agent sessions\n  \
--codex-auth PATH         Private Codex auth.json for isolated Agent sessions\n  \
--local-mcp-config PATH  Private host-owned local stdio MCP configuration\n  \
--remote-mcp-config PATH Private host-owned remote MCP server configuration\n  \
--codex-acp PATH          Codex ACP adapter executable\n  \
--claude-agent-acp PATH   Claude Agent ACP adapter executable\n  \
--claude PATH             Claude Code executable used by Claude ACP\n  \
--copilot PATH            GitHub Copilot CLI used through ACP\n  \
--deno-runtime PATH       Pinned Deno executable for brokered Agent tools\n  \
--genui-script PATH       Bundled GenUI compiler service\n  \
--genui-wasm PATH         Pinned esbuild-wasm compiler binary\n  \
--genui-preview PATH      Bundled isolated GenUI preview capsule\n  \
--lima PATH               Explicit limactl executable for Tier 2 tasks\n  \
--lima-image PATH         Local VZ-compatible image for Tier 2 tasks\n  \
--lima-image-sha256 HEX   Pinned SHA-256 for the Tier 2 image\n  \
--verify-bundle           Verify this packaged application and exit\n  \
-h, --help                Show this help";

pub(super) fn required_path(
    arguments: &mut impl Iterator<Item = OsString>,
    option: &str,
) -> Result<PathBuf, String> {
    arguments
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| format!("{option} requires a path"))
}

pub(super) fn required_value(
    arguments: &mut impl Iterator<Item = OsString>,
    option: &str,
) -> Result<String, String> {
    arguments
        .next()
        .ok_or_else(|| format!("{option} requires a value"))?
        .into_string()
        .map_err(|_| format!("{option} requires a valid UTF-8 value"))
}

pub(super) fn default_state_directory(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Hyper Term")
    } else {
        home.join(".local/state/hyper-term")
    }
}

pub(super) fn acp_environment(
    home: &Path,
    executable: &Path,
) -> Result<BTreeMap<String, OsString>, String> {
    let mut path_entries = Vec::with_capacity(5);
    if let Some(parent) = executable.parent() {
        path_entries.push(parent.to_owned());
    }
    for path in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        let path = PathBuf::from(path);
        if !path_entries.contains(&path) {
            path_entries.push(path);
        }
    }
    let path = std::env::join_paths(path_entries)
        .map_err(|error| format!("cannot construct ACP runtime PATH: {error}"))?;
    Ok(BTreeMap::from([
        ("HOME".into(), home.as_os_str().to_owned()),
        ("PATH".into(), path),
        ("TERM".into(), "dumb".into()),
        ("USER".into(), desktop_user_name(home)),
        ("LOGNAME".into(), desktop_user_name(home)),
    ]))
}

fn desktop_user_name(home: &Path) -> OsString {
    std::env::var_os("USER")
        .or_else(|| std::env::var_os("LOGNAME"))
        .or_else(|| home.file_name().map(OsStr::to_owned))
        .unwrap_or_else(|| "hyper-term".into())
}

pub(super) fn desktop_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}
