use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::*;
use crate::agent_capability::{
    AgentCapabilityBinding, AgentCapabilityPolicy, CapabilityControl, CapabilityRevocationReason,
};
use hyper_term_protocol::{
    AGENT_CAPABILITY_PROTOCOL_VERSION, AgentCapabilityEvent, AgentCapabilityFrame,
    AgentCapabilityRequest, AgentCapabilityRequestEnvelope, AgentCapabilityResponse,
    AgentCapabilityResponseEnvelope, AgentCapabilityWireError, DesktopControlToken,
    canonical_mcp_json_bytes, read_agent_capability_frame, write_agent_capability_frame,
};
use sha2::{Digest, Sha256};

use crate::DesktopControlCredential;

#[derive(Clone)]
struct ConnectionAuthority {
    control: Arc<CapabilityControl>,
    desktop_credential: DesktopControlCredential,
}

impl ConnectionAuthority {
    fn desktop(desktop_credential: DesktopControlCredential) -> Self {
        Self {
            control: CapabilityControl::desktop(),
            desktop_credential,
        }
    }

    fn authenticates(&self, credential: Option<&str>) -> bool {
        self.desktop_credential.matches(credential)
    }

    fn allows_request(&self, _request: &ControlRequest) -> bool {
        true
    }

    fn allows_terminal_input(&self) -> bool {
        true
    }

    fn allows_broadcast(&self, _response: &ControlResponse) -> bool {
        true
    }

    fn is_active(&self) -> bool {
        self.control.is_active()
    }

    fn record_invalid_request(&self) -> bool {
        self.control.record_invalid_request()
    }

    fn revoke(&self, reason: CapabilityRevocationReason) {
        self.control.revoke(reason);
    }
}

pub struct UnixServerHandle {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    control: Arc<CapabilityControl>,
    desktop_credential: Option<DesktopControlCredential>,
    thread: Option<thread::JoinHandle<()>>,
}

impl UnixServerHandle {
    pub(crate) fn revoke(&self) {
        self.stop.store(true, Ordering::Release);
        self.control
            .revoke(CapabilityRevocationReason::ServerDropped);
    }

    pub fn desktop_credential(&self) -> Option<&DesktopControlCredential> {
        self.desktop_credential.as_ref()
    }
}

impl Drop for UnixServerHandle {
    fn drop(&mut self) {
        self.revoke();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = fs::remove_file(&self.path);
    }
}

pub fn spawn_unix_server(
    path: impl AsRef<Path>,
    state: DaemonState,
) -> Result<UnixServerHandle, DaemonError> {
    spawn_unix_server_with_credential(path, state, DesktopControlCredential::generate())
}

pub fn spawn_unix_server_with_credential(
    path: impl AsRef<Path>,
    state: DaemonState,
    credential: DesktopControlCredential,
) -> Result<UnixServerHandle, DaemonError> {
    spawn_server(path, state, ConnectionAuthority::desktop(credential))
}

/// Starts a server-assigned, task-scoped endpoint for the MCP connector inside
/// an Agent provider sandbox. The connector cannot promote itself to desktop
/// authority through the wire handshake.
pub fn spawn_agent_capability_server(
    path: impl AsRef<Path>,
    state: DaemonState,
    task_id: TaskId,
) -> Result<UnixServerHandle, DaemonError> {
    let policy = AgentCapabilityPolicy::new(
        task_id,
        [
            "hyper_term.diff.review".into(),
            "hyper_term.lsp.query".into(),
            "hyper_term.genui.compile".into(),
        ],
    )?;
    spawn_agent_capability_server_with_policy(path, state, policy)
}

pub fn spawn_agent_capability_server_with_policy(
    path: impl AsRef<Path>,
    state: DaemonState,
    policy: AgentCapabilityPolicy,
) -> Result<UnixServerHandle, DaemonError> {
    policy.validate()?;
    state.require_task(policy.task_id)?;
    let task_id = policy.task_id;
    let revoke_state = state.clone();
    let control = CapabilityControl::agent(
        &policy,
        Box::new(move |reason| {
            let _ = revoke_state.revoke_pending_brokered_mcp_operations(task_id, reason.message());
        }),
    )?;
    spawn_agent_server(path, state, policy, control)
}

#[derive(Clone)]
struct AgentServerScope {
    task_id: TaskId,
    allowed_tools: Arc<[String]>,
    control: Arc<CapabilityControl>,
}

fn spawn_agent_server(
    path: impl AsRef<Path>,
    state: DaemonState,
    policy: AgentCapabilityPolicy,
    control: Arc<CapabilityControl>,
) -> Result<UnixServerHandle, DaemonError> {
    let path = path.as_ref().to_path_buf();
    let listener = bind_socket(&path)?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let scope = AgentServerScope {
        task_id: policy.task_id,
        allowed_tools: Arc::from(policy.allowed_tools),
        control: Arc::clone(&control),
    };
    let thread_path = path.clone();
    let thread = thread::Builder::new()
        .name("hyperd-agent-capability-accept".into())
        .spawn(move || {
            let _cleanup = SocketCleanup(thread_path);
            accept_agent_until_stopped(listener, state, scope, thread_stop)
        })?;
    Ok(UnixServerHandle {
        path,
        stop,
        control,
        desktop_credential: None,
        thread: Some(thread),
    })
}

fn spawn_server(
    path: impl AsRef<Path>,
    state: DaemonState,
    authority: ConnectionAuthority,
) -> Result<UnixServerHandle, DaemonError> {
    let path = path.as_ref().to_path_buf();
    let listener = bind_socket(&path)?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_authority = authority.clone();
    let thread_path = path.clone();
    let thread = thread::Builder::new()
        .name("hyperd-accept".into())
        .spawn(move || {
            let _cleanup = SocketCleanup(thread_path);
            accept_until_stopped(listener, state, thread_authority, thread_stop)
        })?;
    Ok(UnixServerHandle {
        path,
        stop,
        control: authority.control,
        desktop_credential: Some(authority.desktop_credential),
        thread: Some(thread),
    })
}

pub fn run_unix_server(
    path: impl AsRef<Path>,
    state: DaemonState,
    credential: DesktopControlCredential,
) -> Result<(), DaemonError> {
    let path = path.as_ref().to_path_buf();
    let listener = bind_socket(&path)?;
    let _cleanup = SocketCleanup(path);
    let authority = ConnectionAuthority::desktop(credential);
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => spawn_connection(stream, state.clone(), authority.clone())?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

struct SocketCleanup(PathBuf);

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn bind_socket(path: &Path) -> Result<UnixListener, DaemonError> {
    if let Some(parent) = path.parent() {
        crate::private_fs::ensure_private_directory(parent)?;
    }
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if !metadata.file_type().is_socket() {
            return Err(DaemonError::UnsafeSocketPath(path.to_path_buf()));
        }
        if UnixStream::connect(path).is_ok() {
            return Err(DaemonError::SocketInUse(path.to_path_buf()));
        }
        fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

fn accept_until_stopped(
    listener: UnixListener,
    state: DaemonState,
    authority: ConnectionAuthority,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Acquire) && authority.is_active() {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = spawn_connection(stream, state.clone(), authority.clone());
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                authority.revoke(CapabilityRevocationReason::ListenerFailed);
                break;
            }
        }
    }
}

fn spawn_connection(
    stream: UnixStream,
    state: DaemonState,
    authority: ConnectionAuthority,
) -> Result<(), DaemonError> {
    // A nonblocking listener can yield a nonblocking accepted socket on
    // some Unix hosts. Each connection has its own reader thread, so keep
    // the framed protocol blocking and avoid treating a handshake race as
    // an invalid frame.
    stream.set_nonblocking(false)?;
    if !peer_uid_matches_process(&stream)? {
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return Ok(());
    }
    let Some(connection) = authority.control.register_connection(&stream)? else {
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return Ok(());
    };
    thread::Builder::new()
        .name("hyperd-client".into())
        .spawn(move || {
            let _connection = connection;
            let _ = handle_connection(stream, state, authority);
        })?;
    Ok(())
}

fn accept_agent_until_stopped(
    listener: UnixListener,
    state: DaemonState,
    scope: AgentServerScope,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Acquire) && scope.control.is_active() {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = spawn_agent_connection(stream, state.clone(), scope.clone());
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                scope
                    .control
                    .revoke(CapabilityRevocationReason::ListenerFailed);
                break;
            }
        }
    }
}

fn spawn_agent_connection(
    stream: UnixStream,
    state: DaemonState,
    scope: AgentServerScope,
) -> Result<(), DaemonError> {
    stream.set_nonblocking(false)?;
    if !peer_uid_matches_process(&stream)? {
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return Ok(());
    }
    let Some(connection) = scope.control.register_connection(&stream)? else {
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return Ok(());
    };
    thread::Builder::new()
        .name("hyperd-agent-capability-client".into())
        .spawn(move || {
            let _connection = connection;
            let _ = handle_agent_connection(stream, state, scope);
        })?;
    Ok(())
}

#[derive(Clone)]
struct AgentCapabilityWriter {
    stream: Arc<Mutex<UnixStream>>,
}

impl AgentCapabilityWriter {
    fn new(stream: UnixStream) -> Self {
        Self {
            stream: Arc::new(Mutex::new(stream)),
        }
    }

    fn response(
        &self,
        request_id: Option<RequestId>,
        response: AgentCapabilityResponse,
    ) -> Result<(), DaemonError> {
        write_agent_capability_frame(
            &mut *lock(&self.stream)?,
            &AgentCapabilityFrame::Response(AgentCapabilityResponseEnvelope {
                request_id,
                response,
            }),
        )
        .map_err(agent_wire_error)
    }
}

fn handle_agent_connection(
    stream: UnixStream,
    state: DaemonState,
    scope: AgentServerScope,
) -> Result<(), DaemonError> {
    let mut reader = stream.try_clone()?;
    let writer = AgentCapabilityWriter::new(stream);
    let hello_request = match read_agent_capability_frame(&mut reader).map_err(agent_wire_error)? {
        AgentCapabilityFrame::Request(AgentCapabilityRequestEnvelope {
            request_id,
            request: AgentCapabilityRequest::Hello { protocol_version },
        }) => {
            if protocol_version != AGENT_CAPABILITY_PROTOCOL_VERSION {
                writer.response(
                    Some(request_id),
                    AgentCapabilityResponse::Error {
                        code: "unsupported_protocol".into(),
                        message: format!(
                            "connector requested {protocol_version}, daemon supports {AGENT_CAPABILITY_PROTOCOL_VERSION}"
                        ),
                    },
                )?;
                return Ok(());
            }
            request_id
        }
        AgentCapabilityFrame::Request(envelope) => {
            writer.response(
                Some(envelope.request_id),
                AgentCapabilityResponse::Error {
                    code: "hello_required".into(),
                    message: "the first Agent capability request must be Hello".into(),
                },
            )?;
            scope.control.record_invalid_request();
            return Ok(());
        }
        AgentCapabilityFrame::Response(_) => {
            scope.control.record_invalid_request();
            return Ok(());
        }
    };
    if !scope.control.is_active() {
        writer.response(Some(hello_request), agent_capability_revoked())?;
        return Ok(());
    }

    let control_events = state.subscribe_control()?;
    writer.response(
        Some(hello_request),
        AgentCapabilityResponse::Welcome {
            protocol_version: AGENT_CAPABILITY_PROTOCOL_VERSION,
            daemon_instance: state.instance_id(),
        },
    )?;

    let event_writer = writer.clone();
    let event_scope = scope.clone();
    thread::Builder::new()
        .name("hyperd-agent-capability-events".into())
        .spawn(move || {
            while let Ok(response) = control_events.recv() {
                let event = match agent_capability_event(&event_scope, &response) {
                    Ok(Some(event)) => event,
                    Ok(None) => continue,
                    Err(_) => break,
                };
                if event_writer
                    .response(None, AgentCapabilityResponse::Event { event })
                    .is_err()
                {
                    break;
                }
            }
        })?;

    loop {
        let frame = match read_agent_capability_frame(&mut reader) {
            Ok(frame) => frame,
            Err(AgentCapabilityWireError::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                ) =>
            {
                break;
            }
            Err(_) => {
                scope.control.record_invalid_request();
                break;
            }
        };
        let AgentCapabilityFrame::Request(envelope) = frame else {
            writer.response(
                None,
                AgentCapabilityResponse::Error {
                    code: "invalid_client_frame".into(),
                    message: "connector sent a daemon-only frame".into(),
                },
            )?;
            if scope.control.record_invalid_request() {
                break;
            }
            continue;
        };
        if !handle_agent_request(&state, &scope, &writer, envelope)? {
            break;
        }
    }
    Ok(())
}

fn handle_agent_request(
    state: &DaemonState,
    scope: &AgentServerScope,
    writer: &AgentCapabilityWriter,
    envelope: AgentCapabilityRequestEnvelope,
) -> Result<bool, DaemonError> {
    let request_id = envelope.request_id;
    let (response, invalid) = match envelope.request {
        AgentCapabilityRequest::Hello { .. } => (
            AgentCapabilityResponse::Error {
                code: "duplicate_hello".into(),
                message: "Hello may only be sent once per capability connection".into(),
            },
            true,
        ),
        AgentCapabilityRequest::ProposeTool {
            connector_request_id,
            tool_name,
            arguments,
            proposal_digest,
        } => match propose_agent_tool(
            state,
            scope,
            connector_request_id,
            tool_name,
            arguments,
            proposal_digest,
        ) {
            Ok(response) => (response, false),
            Err(error) => (
                agent_error_response(&error),
                is_capability_scope_error(&error),
            ),
        },
        AgentCapabilityRequest::RunAuthorizedTool {
            connector_request_id,
            operation_id,
            expected_revision,
            tool_name,
            proposal_digest,
            arguments,
        } => match run_agent_tool(
            state,
            scope,
            connector_request_id,
            operation_id,
            expected_revision,
            tool_name,
            proposal_digest,
            arguments,
        ) {
            Ok(response) => (response, false),
            Err(error) => (
                agent_error_response(&error),
                is_capability_scope_error(&error),
            ),
        },
    };
    writer.response(Some(request_id), response)?;
    Ok(!(invalid && scope.control.record_invalid_request()))
}

fn propose_agent_tool(
    state: &DaemonState,
    scope: &AgentServerScope,
    connector_request_id: hyper_term_protocol::AgentCapabilityRequestId,
    tool_name: String,
    arguments: serde_json::Value,
    proposal_digest: String,
) -> Result<AgentCapabilityResponse, DaemonError> {
    if !scope
        .allowed_tools
        .iter()
        .any(|allowed| allowed == &tool_name)
    {
        return Err(DaemonError::AgentCapabilityBindingMismatch);
    }
    let (expected_proposal_digest, arguments_digest) = capability_digests(&tool_name, &arguments)?;
    if proposal_digest != expected_proposal_digest {
        return Err(DaemonError::AgentCapabilityBindingMismatch);
    }
    scope.control.reserve_request(&connector_request_id)?;
    let record = match state.propose_brokered_mcp_tool(scope.task_id, tool_name.clone(), arguments)
    {
        Ok(record) => record,
        Err(error) => {
            scope.control.release_request(&connector_request_id);
            return Err(error);
        }
    };
    scope.control.bind_operation(
        record.operation_id,
        AgentCapabilityBinding {
            connector_request_id: connector_request_id.clone(),
            tool_name,
            proposal_digest,
            arguments_digest,
        },
    )?;
    Ok(AgentCapabilityResponse::ProposalAccepted {
        connector_request_id,
        operation_id: record.operation_id,
        revision: record.revision,
        state: record.state,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_agent_tool(
    state: &DaemonState,
    scope: &AgentServerScope,
    connector_request_id: hyper_term_protocol::AgentCapabilityRequestId,
    operation_id: OperationId,
    expected_revision: u64,
    tool_name: String,
    proposal_digest: String,
    arguments: serde_json::Value,
) -> Result<AgentCapabilityResponse, DaemonError> {
    let binding = scope
        .control
        .operation_binding(operation_id)?
        .ok_or(DaemonError::AgentCapabilityBindingMismatch)?;
    let (expected_proposal_digest, arguments_digest) = capability_digests(&tool_name, &arguments)?;
    if binding.connector_request_id != connector_request_id
        || binding.tool_name != tool_name
        || binding.proposal_digest != proposal_digest
        || binding.proposal_digest != expected_proposal_digest
        || binding.arguments_digest != arguments_digest
        || !scope
            .allowed_tools
            .iter()
            .any(|allowed| allowed == &tool_name)
    {
        return Err(DaemonError::AgentCapabilityBindingMismatch);
    }
    let execution = state.run_authorized_brokered_mcp_tool(
        scope.task_id,
        operation_id,
        expected_revision,
        tool_name,
        proposal_digest,
        arguments,
    )?;
    if execution.outcome != OperationOutcome::UnknownExecution {
        scope.control.mark_operation_terminal(operation_id)?;
    }
    Ok(AgentCapabilityResponse::ToolExecuted {
        connector_request_id,
        operation_id,
        execution,
    })
}

fn capability_digests(
    tool_name: &str,
    arguments: &serde_json::Value,
) -> Result<(String, String), DaemonError> {
    let encoded_arguments = canonical_mcp_json_bytes(arguments)
        .map_err(|error| DaemonError::BrokeredMcpRuntime(error.to_string()))?;
    let proposal = serde_json::json!({"name": tool_name, "arguments": arguments});
    let encoded_proposal = canonical_mcp_json_bytes(&proposal)
        .map_err(|error| DaemonError::BrokeredMcpRuntime(error.to_string()))?;
    Ok((
        sha256_hex(&encoded_proposal),
        sha256_hex(&encoded_arguments),
    ))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn agent_capability_event(
    scope: &AgentServerScope,
    response: &ControlResponse,
) -> Result<Option<AgentCapabilityEvent>, DaemonError> {
    let ControlResponse::Event { event } = response else {
        return Ok(None);
    };
    if event.task_id != scope.task_id {
        return Ok(None);
    }
    let Some(operation_id) = event.operation_id else {
        return Ok(None);
    };
    let Some(binding) = scope.control.operation_binding(operation_id)? else {
        return Ok(None);
    };
    Ok(match &event.payload {
        DomainEvent::PermissionDecided {
            operation_revision,
            decision,
            ..
        } => Some(AgentCapabilityEvent::PermissionDecided {
            connector_request_id: binding.connector_request_id,
            operation_id,
            operation_revision: *operation_revision,
            decision: *decision,
        }),
        DomainEvent::OperationStateChanged { revision, to, .. } => {
            if to.is_terminal() {
                scope.control.mark_operation_terminal(operation_id)?;
            }
            Some(AgentCapabilityEvent::OperationStateChanged {
                connector_request_id: binding.connector_request_id,
                operation_id,
                revision: *revision,
                state: *to,
            })
        }
        _ => None,
    })
}

fn is_capability_scope_error(error: &DaemonError) -> bool {
    matches!(
        error,
        DaemonError::AgentCapabilityBindingMismatch
            | DaemonError::AgentCapabilityStatePoisoned
            | DaemonError::InvalidAgentCapabilityPolicy
    )
}

fn agent_error_response(error: &DaemonError) -> AgentCapabilityResponse {
    AgentCapabilityResponse::Error {
        code: error.code().into(),
        message: error.to_string(),
    }
}

fn agent_capability_revoked() -> AgentCapabilityResponse {
    AgentCapabilityResponse::Error {
        code: "capability_revoked".into(),
        message: "Agent MCP capability is no longer active".into(),
    }
}

fn agent_wire_error(error: AgentCapabilityWireError) -> DaemonError {
    DaemonError::BrokeredMcpRuntime(error.to_string())
}

#[derive(Clone)]
struct ConnectionWriter {
    stream: Arc<Mutex<UnixStream>>,
}

impl ConnectionWriter {
    fn new(stream: UnixStream) -> Self {
        Self {
            stream: Arc::new(Mutex::new(stream)),
        }
    }

    fn send(&self, frame: &WireFrame) -> Result<(), DaemonError> {
        write_frame(&mut *lock(&self.stream)?, frame)?;
        Ok(())
    }

    fn response(
        &self,
        request_id: Option<RequestId>,
        response: ControlResponse,
    ) -> Result<(), DaemonError> {
        self.send(&WireFrame::Response(ControlResponseEnvelope {
            request_id,
            response,
        }))
    }
}

fn handle_connection(
    stream: UnixStream,
    state: DaemonState,
    authority: ConnectionAuthority,
) -> Result<(), DaemonError> {
    let mut reader = stream.try_clone()?;
    let writer = ConnectionWriter::new(stream);
    let (client_id, hello_request) = match read_frame(&mut reader)? {
        WireFrame::Request(ControlRequestEnvelope {
            request_id,
            request:
                ControlRequest::Hello {
                    client_id,
                    protocol_version,
                    credential,
                },
        }) => {
            if protocol_version != PROTOCOL_VERSION {
                writer.response(
                    Some(request_id),
                    ControlResponse::Error {
                        code: "unsupported_protocol".into(),
                        message: format!(
                            "client requested {protocol_version}, daemon supports {PROTOCOL_VERSION}"
                        ),
                    },
                )?;
                return Ok(());
            }
            if !authority.authenticates(credential.as_ref().map(DesktopControlToken::expose_secret))
            {
                let code = if credential.is_some() {
                    "authentication_failed"
                } else {
                    "upgrade_required"
                };
                writer.response(
                    Some(request_id),
                    ControlResponse::Error {
                        code: code.into(),
                        message: "authenticated desktop control Hello is required".into(),
                    },
                )?;
                return Ok(());
            }
            (client_id, request_id)
        }
        _ => return Err(DaemonError::HelloRequired),
    };
    if !authority.is_active() {
        let _ = writer.response(Some(hello_request), capability_revoked());
        return Ok(());
    }
    // Register the event stream before acknowledging the handshake. A
    // client may act as soon as `connect` returns, so sending `Welcome`
    // first leaves a window where authority events can be lost.
    let control = state.subscribe_control()?;
    writer.response(
        Some(hello_request),
        ControlResponse::Welcome {
            protocol_version: PROTOCOL_VERSION,
            daemon_instance: state.instance_id(),
        },
    )?;
    let _lease_cleanup = ClientLeaseCleanup {
        state: state.clone(),
        client_id,
    };

    let control_writer = writer.clone();
    let event_authority = authority.clone();
    thread::Builder::new()
        .name(format!("hyperd-events-{client_id}"))
        .spawn(move || {
            while let Ok(response) = control.recv() {
                if !event_authority.allows_broadcast(&response) {
                    continue;
                }
                if control_writer.response(None, response).is_err() {
                    break;
                }
            }
        })?;

    loop {
        let frame = match read_frame(&mut reader) {
            Ok(frame) => frame,
            Err(WireError::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                ) =>
            {
                break;
            }
            Err(error) => {
                let _ = writer.response(
                    None,
                    ControlResponse::Error {
                        code: "invalid_frame".into(),
                        message: error.to_string(),
                    },
                );
                break;
            }
        };
        match frame {
            WireFrame::Request(request) => {
                if !handle_request(&state, &writer, client_id, &authority, request)? {
                    break;
                }
            }
            WireFrame::TerminalInput(frame) => {
                if !authority.allows_terminal_input() {
                    writer.response(None, authority_denied())?;
                    if authority.record_invalid_request() {
                        break;
                    }
                } else if let Err(error) = state.write_terminal_input(client_id, frame) {
                    writer.response(None, error_response(&error))?;
                }
            }
            WireFrame::Response(_)
            | WireFrame::TerminalOutput(_)
            | WireFrame::TerminalSnapshot(_) => {
                writer.response(
                    None,
                    ControlResponse::Error {
                        code: "invalid_client_frame".into(),
                        message: "client sent a daemon-only frame".into(),
                    },
                )?;
                if authority.record_invalid_request() {
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn peer_uid_matches_process(stream: &UnixStream) -> io::Result<bool> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(credentials.uid == unsafe { libc::geteuid() })
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
fn peer_uid_matches_process(stream: &UnixStream) -> io::Result<bool> {
    let mut uid = 0;
    let mut gid = 0;
    let result = unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut uid, &raw mut gid) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid == unsafe { libc::geteuid() })
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
fn peer_uid_matches_process(_stream: &UnixStream) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "peer credential verification is unavailable on this Unix platform",
    ))
}

struct ClientLeaseCleanup {
    state: DaemonState,
    client_id: ClientId,
}

impl Drop for ClientLeaseCleanup {
    fn drop(&mut self) {
        self.state.release_client(self.client_id);
    }
}

fn handle_request(
    state: &DaemonState,
    writer: &ConnectionWriter,
    session_client_id: ClientId,
    authority: &ConnectionAuthority,
    envelope: ControlRequestEnvelope,
) -> Result<bool, DaemonError> {
    let request_id = envelope.request_id;
    if !authority.allows_request(&envelope.request) {
        writer.response(Some(request_id), authority_denied())?;
        return Ok(!authority.record_invalid_request());
    }
    if let ControlRequest::SubscribeTerminal {
        terminal_id,
        after_sequence,
    } = envelope.request
    {
        match state.terminal_subscription(terminal_id, after_sequence) {
            Ok(subscription) => {
                writer.response(
                    Some(request_id),
                    ControlResponse::TerminalSubscribed {
                        terminal_id,
                        after_sequence,
                    },
                )?;
                spawn_terminal_forwarder(writer.clone(), terminal_id, subscription)?;
            }
            Err(error) => writer.response(Some(request_id), error_response(&error))?,
        }
        return Ok(true);
    }

    let response =
        match envelope.request {
            ControlRequest::Hello { .. } => Err(DaemonError::DuplicateHello),
            ControlRequest::CreateTask { title } => state
                .create_task(title)
                .map(|task_id| ControlResponse::TaskCreated { task_id }),
            ControlRequest::RecordTaskContract {
                task_id,
                expected_revision,
                draft,
            } => state
                .record_task_contract(task_id, expected_revision, draft)
                .map(|contract| ControlResponse::TaskContractRecorded { contract }),
            ControlRequest::GetTaskContract { task_id } => state
                .task_contract(task_id)
                .map(|contract| ControlResponse::TaskContractSnapshot { contract }),
            ControlRequest::RecordModelDisclosure { task_id, receipt } => state
                .record_model_disclosure(task_id, receipt)
                .map(|()| ControlResponse::Ack),
            ControlRequest::GetAttentionInbox => state
                .attention_inbox()
                .map(|inbox| ControlResponse::AttentionInbox { inbox }),
            ControlRequest::AcknowledgeAttention {
                key,
                acknowledged_at_ms,
            } => state
                .acknowledge_attention(key, acknowledged_at_ms)
                .map(|()| ControlResponse::Ack),
            ControlRequest::ControlTask { command } => state
                .control_task(command)
                .map(|result| ControlResponse::TaskControlled { result }),
            ControlRequest::AcquireResourceLease {
                task_id,
                expected_task_revision,
                resource,
                ttl_ms,
                now_ms,
            } => state
                .acquire_resource_lease(task_id, expected_task_revision, resource, ttl_ms, now_ms)
                .map(|lease| ControlResponse::ResourceLeaseGranted { lease }),
            ControlRequest::ReleaseResourceLease {
                task_id,
                lease_id,
                reason,
            } => state
                .release_resource_lease(task_id, lease_id, reason)
                .map(|()| ControlResponse::Ack),
            ControlRequest::DeclareTaskDependency {
                task_id,
                dependency_task_id,
            } => state
                .declare_task_dependency(task_id, dependency_task_id)
                .map(|()| ControlResponse::Ack),
            ControlRequest::GetTaskGraph => state
                .task_graph()
                .map(|graph| ControlResponse::TaskGraph { graph }),
            ControlRequest::GetLedgerReadModel { view } => state
                .ledger_read_model(view)
                .map(|model| ControlResponse::LedgerReadModel { model }),
            ControlRequest::SearchLedger { query } => state
                .search_ledger(&query)
                .map(|entries| ControlResponse::LedgerSearchResults { entries }),
            ControlRequest::ExportEvidenceBundle { task_id } => state
                .export_evidence_bundle(task_id)
                .map(|bundle| ControlResponse::EvidenceBundle { bundle }),
            ControlRequest::ProposeSafeReplay {
                task_id,
                operation_id,
                review_only,
                preconditions,
            } => state
                .propose_safe_replay(task_id, operation_id, review_only, preconditions)
                .map(|proposal| ControlResponse::ReplayProposed { proposal }),
            ControlRequest::ProposeOperation {
                task_id,
                kind,
                action,
                summary,
                risk,
                required_capabilities,
            } => state
                .propose_operation(task_id, kind, action, summary, risk, required_capabilities)
                .map(|record| ControlResponse::OperationUpdated {
                    operation_id: record.operation_id,
                    revision: record.revision,
                    state: record.state,
                }),
            ControlRequest::ProposeContractOperation {
                task_id,
                contract,
                kind,
                action,
                summary,
                risk,
                required_capabilities,
            } => state
                .propose_contract_operation(
                    task_id,
                    crate::ContractOperationProposal {
                        contract,
                        kind,
                        action,
                        summary,
                        risk,
                        required_capabilities,
                    },
                )
                .map(|record| ControlResponse::OperationUpdated {
                    operation_id: record.operation_id,
                    revision: record.revision,
                    state: record.state,
                }),
            ControlRequest::DecidePermission {
                task_id,
                operation_id,
                expected_revision,
                approval_detail_digest,
                decision,
            } => state
                .decide_permission_bound(
                    task_id,
                    operation_id,
                    expected_revision,
                    &approval_detail_digest,
                    decision,
                )
                .map(|record| ControlResponse::OperationUpdated {
                    operation_id: record.operation_id,
                    revision: record.revision,
                    state: record.state,
                }),
            ControlRequest::BeginOperation {
                task_id,
                operation_id,
                expected_revision,
            } => state
                .begin_operation(task_id, operation_id, expected_revision)
                .map(|record| ControlResponse::OperationUpdated {
                    operation_id: record.operation_id,
                    revision: record.revision,
                    state: record.state,
                }),
            ControlRequest::CompleteOperation {
                task_id,
                operation_id,
                expected_revision,
                completion,
            } => state
                .complete_operation(task_id, operation_id, expected_revision, completion)
                .map(|record| ControlResponse::OperationUpdated {
                    operation_id: record.operation_id,
                    revision: record.revision,
                    state: record.state,
                }),
            ControlRequest::AcceptGenUiArtifact {
                task_id,
                operation_id,
                expected_revision,
                candidate,
            } => state
                .accept_genui_artifact(task_id, operation_id, expected_revision, candidate)
                .map(|artifact| ControlResponse::GenUiArtifactAccepted { artifact }),
            ControlRequest::DispatchTerminal {
                task_id,
                operation_id,
                expected_revision,
                size,
            } => state
                .dispatch_terminal(task_id, operation_id, expected_revision, size)
                .map(|terminal_id| ControlResponse::TerminalCreated { terminal_id }),
            ControlRequest::OpenUserShell { cwd, size } => state
                .open_user_shell(cwd, size)
                .map(|terminal_id| ControlResponse::TerminalCreated { terminal_id }),
            ControlRequest::OpenRecordedUserShell { task_id, cwd, size } => state
                .open_recorded_user_shell(task_id, cwd, size)
                .map(|terminal_id| ControlResponse::TerminalCreated { terminal_id }),
            ControlRequest::ResizeTerminal {
                terminal_id,
                generation,
                size,
            } => state
                .resize_terminal(terminal_id, generation, size)
                .map(|()| ControlResponse::Ack),
            ControlRequest::CloseTerminal { terminal_id } => state
                .close_terminal(terminal_id)
                .map(|()| ControlResponse::Ack),
            ControlRequest::AcquireInputLease {
                terminal_id,
                client_id,
            } => {
                if client_id != session_client_id {
                    Err(DaemonError::ClientIdentityMismatch)
                } else {
                    state.acquire_input_lease(terminal_id, client_id).map(
                        |(lease_id, generation)| ControlResponse::InputLeaseGranted {
                            terminal_id,
                            lease_id,
                            generation,
                        },
                    )
                }
            }
            ControlRequest::ReleaseInputLease {
                terminal_id,
                lease_id,
            } => state
                .release_input_lease(terminal_id, lease_id, session_client_id)
                .map(|()| ControlResponse::Ack),
            ControlRequest::GetBlockSnapshot { task_id } => state
                .block_snapshot(task_id)
                .map(|document| ControlResponse::BlockSnapshot { document }),
            ControlRequest::SubscribeTerminal { .. } => unreachable!("handled above"),
        };
    writer.response(
        Some(request_id),
        match response {
            Ok(response) => response,
            Err(error) => error_response(&error),
        },
    )?;
    Ok(true)
}

fn spawn_terminal_forwarder(
    writer: ConnectionWriter,
    terminal_id: TerminalId,
    subscription: TerminalSubscription,
) -> Result<(), DaemonError> {
    thread::Builder::new()
        .name(format!("hyperd-stream-{terminal_id}"))
        .spawn(move || {
            let replay_result = match subscription.replay {
                TerminalReplay::Chunks(chunks) => chunks.into_iter().try_for_each(|chunk| {
                    writer.send(&WireFrame::TerminalOutput(TerminalDataFrame {
                        terminal_id,
                        sequence: chunk.sequence,
                        bytes: chunk.bytes.to_vec(),
                    }))
                }),
                TerminalReplay::SnapshotRequired(snapshot) => {
                    writer.send(&WireFrame::TerminalSnapshot(TerminalSnapshotFrame {
                        terminal_id,
                        base_sequence: snapshot.base_sequence,
                        next_sequence: snapshot.next_sequence,
                        total_bytes: snapshot.total_bytes,
                        bytes: snapshot.tail,
                    }))
                }
            };
            if replay_result.is_err() {
                return;
            }
            if let Some(exit) = subscription.exit {
                let _ = writer.response(
                    None,
                    ControlResponse::TerminalExited {
                        terminal_id,
                        exit_code: exit.exit_code,
                    },
                );
                return;
            }
            while let Ok(event) = subscription.receiver.recv() {
                let result = match event {
                    TerminalEvent::Output(chunk) => {
                        writer.send(&WireFrame::TerminalOutput(TerminalDataFrame {
                            terminal_id,
                            sequence: chunk.sequence,
                            bytes: chunk.bytes.to_vec(),
                        }))
                    }
                    TerminalEvent::Exited(exit) => {
                        let result = writer.response(
                            None,
                            ControlResponse::TerminalExited {
                                terminal_id,
                                exit_code: exit.exit_code,
                            },
                        );
                        let _ = result;
                        break;
                    }
                    TerminalEvent::Fault(message) => writer.response(
                        None,
                        ControlResponse::Error {
                            code: "terminal_fault".into(),
                            message,
                        },
                    ),
                };
                if result.is_err() {
                    break;
                }
            }
        })?;
    Ok(())
}

fn error_response(error: &DaemonError) -> ControlResponse {
    ControlResponse::Error {
        code: error.code().into(),
        message: error.to_string(),
    }
}

fn authority_denied() -> ControlResponse {
    ControlResponse::Error {
        code: "authority_denied".into(),
        message: "request is not allowed for this connection".into(),
    }
}

fn capability_revoked() -> ControlResponse {
    ControlResponse::Error {
        code: "capability_revoked".into(),
        message: "Agent capability is expired or revoked".into(),
    }
}
