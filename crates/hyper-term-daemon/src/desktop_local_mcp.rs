//! Desktop-only assembly for the reviewed local stdio MCP host configuration.

use std::path::Path;

use hyper_term_daemon::load_local_mcp_host_config;
use hyper_term_drivers::LocalMcpServerConfig;

pub(super) fn load_desktop_local_mcp(
    config_path: Option<&Path>,
    workspace: &Path,
    state_directory: &Path,
) -> Result<Vec<LocalMcpServerConfig>, String> {
    config_path
        .map(|path| {
            load_local_mcp_host_config(
                path,
                workspace,
                &state_directory.join("agent-runtime/local-mcp"),
            )
            .map_err(|error| format!("cannot load local MCP config: {error}"))
        })
        .transpose()
        .map(Option::unwrap_or_default)
}
