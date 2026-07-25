//! Desktop-only assembly for the reviewed remote MCP host configuration.
//!
//! Keeping this outside the supervisor preserves the supervisor's lifecycle
//! focus while the daemon library continues to own parsing and authority.

use std::path::Path;

use hyper_term_daemon::{AgentRemoteMcpConfig, load_remote_mcp_host_config};

pub(super) fn load_desktop_remote_mcp(
    config_path: Option<&Path>,
    workspace: &Path,
    state_directory: &Path,
) -> Result<Option<AgentRemoteMcpConfig>, String> {
    config_path
        .map(|path| {
            load_remote_mcp_host_config(
                path,
                workspace,
                &state_directory.join("agent-runtime/remote-mcp"),
            )
            .map(|config| AgentRemoteMcpConfig {
                servers: config.servers,
                credential_broker: config.credential_broker,
            })
            .map_err(|error| format!("cannot load remote MCP config: {error}"))
        })
        .transpose()
}
