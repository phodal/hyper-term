#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Command;

#[cfg(target_os = "macos")]
use hyper_term_core::{SandboxCompileRequest, SandboxLauncher};
use hyper_term_daemon::{
    AgentCapabilityClient, AgentCapabilityClientError, AgentCapabilityPolicy,
    BrokeredMcpRuntimeConfig, ControlClient, DaemonState, spawn_agent_capability_server,
    spawn_agent_capability_server_with_policy,
};
#[cfg(target_os = "macos")]
use hyper_term_daemon::{ControlClientError, spawn_unix_server};
#[cfg(target_os = "macos")]
use hyper_term_protocol::{
    Actor, SandboxEnforcement, SandboxEnvironmentPolicy, SandboxFileSystemPolicy, SandboxLifetime,
    SandboxNetworkPolicy, SandboxPathAccess, SandboxPathRule, SandboxProcessPolicy, SandboxProfile,
    SandboxResourceLimits, TerminalCommand,
};
use hyper_term_protocol::{
    AgentCapabilityRequest, AgentCapabilityRequestId, AgentCapabilityResponse, BlockPayload,
    OperationId, OperationOutcome, OperationState, TaskId, canonical_mcp_json_bytes,
};
#[cfg(target_os = "macos")]
use hyper_term_sandbox::MacOsSeatbeltLauncher;
use sha2::{Digest, Sha256};
use tempfile::tempdir;

const TIMEOUT: Duration = Duration::from_secs(3);

#[test]
#[cfg(target_os = "macos")]
fn hostile_seatbelt_provider_cannot_authenticate_desktop_control() {
    const CHILD_MARKER: &str = "HYPER_TERM_HOSTILE_CONTROL_CHILD";
    const SOCKET_ENV: &str = "HYPER_TERM_HOSTILE_CONTROL_SOCKET";

    if std::env::var_os(CHILD_MARKER).is_some() {
        let socket = PathBuf::from(std::env::var_os(SOCKET_ENV).expect("hostile socket path"));
        let error = match ControlClient::connect(&socket, TIMEOUT) {
            Ok(_) => panic!("an uncredentialed provider gained desktop authority"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            ControlClientError::HandshakeRejected(response)
                if matches!(*response, hyper_term_protocol::ControlResponse::Error { ref code, .. } if code == "upgrade_required")
        ));
        return;
    }

    let directory = tempdir().unwrap();
    let socket = directory.path().join("control").join("hyperd.sock");
    let state = DaemonState::open(directory.path().join("state")).unwrap();
    let _server = spawn_unix_server(&socket, state).unwrap();
    let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
    let runtime_rules = ["/System", "/usr", "/bin", "/sbin", "/Library"]
        .into_iter()
        .map(|path| SandboxPathRule {
            path: PathBuf::from(path),
            access: SandboxPathAccess::Read,
        });
    let profile = SandboxProfile {
        profile_id: hyper_term_protocol::SandboxProfileId::AgentNetworkedBuild,
        profile_revision: hyper_term_protocol::SANDBOX_PROFILE_REVISION,
        enforcement: SandboxEnforcement::Native,
        filesystem: SandboxFileSystemPolicy {
            rules: runtime_rules
                .chain([
                    SandboxPathRule {
                        path: executable.clone(),
                        access: SandboxPathAccess::Read,
                    },
                    SandboxPathRule {
                        path: directory.path().to_path_buf(),
                        access: SandboxPathAccess::Read,
                    },
                ])
                .collect(),
        },
        network: SandboxNetworkPolicy::ProxyOnly {
            proxy_url: "http://127.0.0.1:9".into(),
            allowed_hosts: vec!["provider.invalid".into()],
            allowed_unix_sockets: vec![socket.clone()],
        },
        environment: SandboxEnvironmentPolicy {
            clear_inherited: true,
            variables: BTreeMap::from([
                (CHILD_MARKER.into(), "1".into()),
                (SOCKET_ENV.into(), socket.to_string_lossy().into_owned()),
                ("LANG".into(), "C.UTF-8".into()),
                ("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into()),
            ]),
        },
        platform: Default::default(),
        process: SandboxProcessPolicy {
            allow_child_processes: false,
            allow_any_executable: false,
            allowed_executables: vec![executable.clone()],
        },
        resources: SandboxResourceLimits::default(),
        lifetime: SandboxLifetime::OneOperation,
        additional_permissions: Default::default(),
    };
    let plan = MacOsSeatbeltLauncher
        .compile(&SandboxCompileRequest {
            operation_id: OperationId::new(),
            operation_revision: 1,
            actor: Actor::Agent {
                adapter: "hostile-provider-regression".into(),
            },
            command: TerminalCommand {
                program: executable.to_string_lossy().into_owned(),
                args: vec![
                    "--exact".into(),
                    "hostile_seatbelt_provider_cannot_authenticate_desktop_control".into(),
                    "--nocapture".into(),
                ],
                cwd: Some(directory.path().to_path_buf()),
                env: BTreeMap::new(),
            },
            profile,
        })
        .unwrap();
    let mut command = Command::new(&plan.command.program);
    command.args(&plan.command.args).env_clear();
    command.envs(&plan.command.env);
    command.current_dir(plan.command.cwd.as_ref().unwrap());
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "hostile Seatbelt provider regression failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn agent_capability_endpoint_is_a_private_narrow_task_scoped_protocol() {
    let directory = tempdir().unwrap();
    let socket_root = directory.path().join("agent-session");
    let socket = socket_root.join("mcp.sock");
    let state = DaemonState::open(directory.path().join("state")).unwrap();
    let bound_task = state.create_task("bound Agent task".into()).unwrap();
    let other_task = state.create_task("other task".into()).unwrap();
    state
        .register_brokered_mcp_runtime(bound_task, BrokeredMcpRuntimeConfig::default())
        .unwrap();
    let policy = AgentCapabilityPolicy::new(
        bound_task,
        [
            "hyper_term.diff.review".into(),
            "hyper_term.lsp.query".into(),
            "hyper_term.genui.compile".into(),
        ],
    )
    .unwrap()
    .with_invalid_request_limit(16)
    .unwrap();
    let _server =
        spawn_agent_capability_server_with_policy(&socket, state.clone(), policy).unwrap();

    assert_eq!(
        std::fs::metadata(&socket_root)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // A client that can encode CreateTask, OpenUserShell, DecidePermission,
    // terminal input, snapshots, or generic operation transitions cannot even
    // complete the dedicated protocol handshake.
    assert!(ControlClient::connect(&socket, TIMEOUT).is_err());

    let mut client = AgentCapabilityClient::connect(&socket, TIMEOUT).unwrap();
    let connector_request_id = AgentCapabilityRequestId::Unsigned(7);
    let (operation_id, revision) = proposed_operation(&mut client, connector_request_id.clone());

    // The task is listener-bound and absent from every connector message.
    assert!(
        state
            .block_snapshot(other_task)
            .unwrap()
            .blocks
            .iter()
            .all(|block| !matches!(block.payload, BlockPayload::Operation { .. }))
    );
    assert!(
        state
            .block_snapshot(bound_task)
            .unwrap()
            .blocks
            .iter()
            .any(|block| {
                matches!(
                    block.payload,
                    BlockPayload::Operation {
                        operation_id: id,
                        state: OperationState::WaitingHuman,
                        ..
                    } if id == operation_id
                )
            })
    );

    // Connector request identity is part of the server-side binding.
    assert_capability_error(client.request(
        run_request(
            AgentCapabilityRequestId::Unsigned(8),
            operation_id,
            revision,
        ),
        TIMEOUT,
    ));

    let authorized = state
        .decide_permission(
            bound_task,
            operation_id,
            revision,
            hyper_term_protocol::PermissionDecision::AllowOnce,
        )
        .unwrap();
    let first_execution = run_authorized_diff(
        &mut client,
        connector_request_id.clone(),
        operation_id,
        authorized.revision,
    );
    assert!(!first_execution.is_error, "{first_execution:?}");
    assert_eq!(first_execution.outcome, OperationOutcome::Succeeded);
    let replayed_execution = run_authorized_diff(
        &mut client,
        connector_request_id,
        operation_id,
        authorized.revision,
    );
    assert_eq!(replayed_execution, first_execution);

    while client.recv_timeout(Duration::from_millis(20)).is_ok() {}
    state
        .append_message(
            other_task,
            hyper_term_protocol::BlockId::new(),
            hyper_term_protocol::MessageRole::Agent,
            None,
            "other task event".into(),
        )
        .unwrap();
    state
        .append_message(
            bound_task,
            hyper_term_protocol::BlockId::new(),
            hyper_term_protocol::MessageRole::Agent,
            None,
            "bound task event".into(),
        )
        .unwrap();
    assert!(matches!(
        client.recv_timeout(Duration::from_millis(100)),
        Err(AgentCapabilityClientError::Timeout)
    ));
}

#[test]
fn agent_capability_exposes_only_the_registered_tool_catalog() {
    let directory = tempdir().unwrap();
    let socket = directory.path().join("mcp.sock");
    let state = DaemonState::open(directory.path().join("state")).unwrap();
    let task_id = state
        .create_task("catalog-bound Agent task".into())
        .unwrap();
    state
        .register_brokered_mcp_runtime(task_id, BrokeredMcpRuntimeConfig::default())
        .unwrap();
    let policy = AgentCapabilityPolicy::new(task_id, ["hyper_term.diff.review".into()]).unwrap();
    let _server = spawn_agent_capability_server_with_policy(&socket, state, policy).unwrap();
    let mut client = AgentCapabilityClient::connect(&socket, TIMEOUT).unwrap();

    assert_capability_error(client.request(
        AgentCapabilityRequest::ProposeTool {
            connector_request_id: AgentCapabilityRequestId::Unsigned(1),
            tool_name: "hyper_term.genui.compile".into(),
            arguments: serde_json::json!({}),
            proposal_digest: "a".repeat(64),
        },
        TIMEOUT,
    ));
    assert!(matches!(
        client
            .request(proposal(AgentCapabilityRequestId::Unsigned(2)), TIMEOUT)
            .unwrap(),
        AgentCapabilityResponse::ProposalAccepted {
            state: OperationState::WaitingHuman,
            ..
        }
    ));
}

#[test]
fn dropping_capability_revokes_connections_and_cancels_pending_operations() {
    let directory = tempdir().unwrap();
    let socket = directory.path().join("mcp.sock");
    let state = DaemonState::open(directory.path().join("state")).unwrap();
    let task_id = state.create_task("revoked Agent task".into()).unwrap();
    state
        .register_brokered_mcp_runtime(task_id, BrokeredMcpRuntimeConfig::default())
        .unwrap();
    let server = spawn_agent_capability_server(&socket, state.clone(), task_id).unwrap();
    let mut client = AgentCapabilityClient::connect(&socket, TIMEOUT).unwrap();
    let (operation_id, revision) =
        proposed_operation(&mut client, AgentCapabilityRequestId::Unsigned(1));
    state
        .decide_permission(
            task_id,
            operation_id,
            revision,
            hyper_term_protocol::PermissionDecision::AllowOnce,
        )
        .unwrap();

    drop(server);

    wait_for_operation_state(&state, task_id, operation_id, OperationState::Cancelled);
    assert!(!socket.exists());
    assert_disconnected(&mut client);
}

#[test]
fn invalid_request_budget_revokes_the_whole_capability() {
    let directory = tempdir().unwrap();
    let socket = directory.path().join("mcp.sock");
    let state = DaemonState::open(directory.path().join("state")).unwrap();
    let task_id = state.create_task("budgeted Agent task".into()).unwrap();
    state
        .register_brokered_mcp_runtime(task_id, BrokeredMcpRuntimeConfig::default())
        .unwrap();
    let policy = AgentCapabilityPolicy::new(task_id, ["hyper_term.diff.review".into()])
        .unwrap()
        .with_invalid_request_limit(2)
        .unwrap();
    let _server =
        spawn_agent_capability_server_with_policy(&socket, state.clone(), policy).unwrap();
    let mut observer = AgentCapabilityClient::connect(&socket, TIMEOUT).unwrap();
    let (operation_id, _) =
        proposed_operation(&mut observer, AgentCapabilityRequestId::Unsigned(1));
    let mut attacker = AgentCapabilityClient::connect(&socket, TIMEOUT).unwrap();

    for _ in 0..2 {
        assert!(matches!(
            attacker.request(
                AgentCapabilityRequest::Hello {
                    protocol_version: hyper_term_protocol::AGENT_CAPABILITY_PROTOCOL_VERSION,
                },
                TIMEOUT,
            ),
            Ok(AgentCapabilityResponse::Error { .. })
        ));
    }

    wait_for_operation_state(&state, task_id, operation_id, OperationState::Cancelled);
    assert_disconnected(&mut observer);
}

#[test]
fn expired_capability_cancels_work_that_was_not_dispatched() {
    let directory = tempdir().unwrap();
    let socket = directory.path().join("mcp.sock");
    let state = DaemonState::open(directory.path().join("state")).unwrap();
    let task_id = state.create_task("expiring Agent task".into()).unwrap();
    state
        .register_brokered_mcp_runtime(task_id, BrokeredMcpRuntimeConfig::default())
        .unwrap();
    let policy = AgentCapabilityPolicy::new(task_id, ["hyper_term.diff.review".into()])
        .unwrap()
        .with_lifetime(Duration::from_millis(250))
        .unwrap();
    let _server =
        spawn_agent_capability_server_with_policy(&socket, state.clone(), policy).unwrap();
    let mut client = AgentCapabilityClient::connect(&socket, TIMEOUT).unwrap();
    let (operation_id, _) = proposed_operation(&mut client, AgentCapabilityRequestId::Unsigned(1));

    wait_for_operation_state(&state, task_id, operation_id, OperationState::Cancelled);
    assert_disconnected(&mut client);
}

fn proposed_operation(
    client: &mut AgentCapabilityClient,
    connector_request_id: AgentCapabilityRequestId,
) -> (OperationId, u64) {
    match client
        .request(proposal(connector_request_id), TIMEOUT)
        .unwrap()
    {
        AgentCapabilityResponse::ProposalAccepted {
            operation_id,
            revision,
            state: OperationState::WaitingHuman,
            ..
        } => (operation_id, revision),
        response => panic!("unexpected proposal response: {response:?}"),
    }
}

fn wait_for_operation_state(
    state: &DaemonState,
    task_id: TaskId,
    operation_id: OperationId,
    expected: OperationState,
) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if state
            .block_snapshot(task_id)
            .unwrap()
            .blocks
            .iter()
            .any(|block| {
                matches!(
                    &block.payload,
                    BlockPayload::Operation {
                        operation_id: id,
                        state,
                        ..
                    } if *id == operation_id && *state == expected
                )
            })
        {
            return;
        }
        assert!(Instant::now() < deadline, "operation was not {expected:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn assert_disconnected(client: &mut AgentCapabilityClient) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "capability connection remained open");
        match client.recv_timeout(remaining) {
            Ok(_) => continue,
            Err(AgentCapabilityClientError::Timeout) => {
                panic!("capability connection remained open until timeout")
            }
            Err(_) => return,
        }
    }
}

fn proposal(connector_request_id: AgentCapabilityRequestId) -> AgentCapabilityRequest {
    AgentCapabilityRequest::ProposeTool {
        connector_request_id,
        tool_name: "hyper_term.diff.review".into(),
        arguments: diff_arguments(),
        proposal_digest: diff_proposal_digest(),
    }
}

fn run_request(
    connector_request_id: AgentCapabilityRequestId,
    operation_id: OperationId,
    revision: u64,
) -> AgentCapabilityRequest {
    AgentCapabilityRequest::RunAuthorizedTool {
        connector_request_id,
        operation_id,
        expected_revision: revision,
        tool_name: "hyper_term.diff.review".into(),
        proposal_digest: diff_proposal_digest(),
        arguments: diff_arguments(),
    }
}

fn diff_arguments() -> serde_json::Value {
    serde_json::json!({"before": "a", "after": "b"})
}

fn diff_proposal_digest() -> String {
    Sha256::digest(
        canonical_mcp_json_bytes(&serde_json::json!({
            "name": "hyper_term.diff.review",
            "arguments": diff_arguments(),
        }))
        .unwrap(),
    )
    .iter()
    .map(|byte| format!("{byte:02x}"))
    .collect()
}

fn run_authorized_diff(
    client: &mut AgentCapabilityClient,
    connector_request_id: AgentCapabilityRequestId,
    operation_id: OperationId,
    revision: u64,
) -> hyper_term_protocol::BrokeredMcpToolExecution {
    match client
        .request(
            run_request(connector_request_id, operation_id, revision),
            TIMEOUT,
        )
        .unwrap()
    {
        AgentCapabilityResponse::ToolExecuted { execution, .. } => execution,
        response => panic!("unexpected run response: {response:?}"),
    }
}

fn assert_capability_error(response: Result<AgentCapabilityResponse, AgentCapabilityClientError>) {
    assert!(matches!(
        response.unwrap(),
        AgentCapabilityResponse::Error { code, .. } if code == "invalid_request"
    ));
}
