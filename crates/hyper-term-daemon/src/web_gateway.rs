use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ORIGIN, REFERRER_POLICY,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{SinkExt, StreamExt};
use hyper_term_core::{TerminalEvent, TerminalReplay, TerminalSubscription};
#[cfg(test)]
use hyper_term_protocol::encode_terminal_web_binary;
use hyper_term_protocol::{
    ClientId, InputLeaseId, MAX_TERMINAL_CWD_BYTES, MAX_TERMINAL_TITLE_BYTES,
    MAX_TERMINAL_WEB_PAYLOAD_BYTES, TERMINAL_WEB_PROTOCOL_VERSION, TerminalAttachmentId,
    TerminalId, TerminalInputFrame, TerminalSize, TerminalWebBinaryFrame, TerminalWebClientControl,
    TerminalWebServerControl, decode_terminal_web_binary, encode_terminal_web_output,
    encode_terminal_web_snapshot,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::{DaemonError, DaemonState};

mod session_runtime;

const MIN_TOKEN_BYTES: usize = 32;
const OUTBOUND_QUEUE_MESSAGES: usize = 256;
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const SUBSCRIPTION_POLL: Duration = Duration::from_millis(50);
const DESKTOP_WORKSPACE_VERSION: u16 = 1;
const TERMINAL_METADATA_VERSION: u16 = 1;
const MAX_DESKTOP_WORKSPACE_BYTES: usize = 4 * 1024;
const MAX_DESKTOP_SESSIONS: usize = 8;
const MAX_TERMINAL_SESSION_ID: u16 = 999;
const TERMINAL_SESSION_SLOTS: usize = MAX_TERMINAL_SESSION_ID as usize + 1;
pub const DESKTOP_WORKSPACE_STATE_FILE: &str = "desktop-workspace.json";
const TERMINAL_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self' ws://127.0.0.1:* ws://[::1]:*; img-src 'self' data:; font-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

#[derive(Clone, Debug)]
pub struct TerminalGatewayConfig {
    pub bind: SocketAddr,
    pub assets: PathBuf,
    pub token: String,
    /// Authority-owned starting directory used when a trusted renderer does
    /// not request an explicit directory for a new human shell.
    pub default_cwd: Option<PathBuf>,
    /// Optional Rust-owned durable state. The snapshot deliberately contains
    /// only desktop tab intent, never gateway tokens, prompts, paths, or
    /// provider credentials.
    pub desktop_workspace_state: Option<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DesktopWorkspaceSnapshot {
    pub version: u16,
    pub revision: u64,
    pub active_session_id: u8,
    pub next_session_id: u8,
    pub selected_agent_provider: String,
    pub sessions: Vec<DesktopSessionSnapshot>,
}

impl Default for DesktopWorkspaceSnapshot {
    fn default() -> Self {
        Self {
            version: DESKTOP_WORKSPACE_VERSION,
            revision: 0,
            active_session_id: 1,
            next_session_id: 2,
            selected_agent_provider: "codex".into(),
            sessions: vec![DesktopSessionSnapshot {
                id: 1,
                mode: "terminal".into(),
                agent_provider: None,
            }],
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DesktopSessionSnapshot {
    pub id: u8,
    pub mode: String,
    pub agent_provider: Option<String>,
}

#[derive(Debug)]
struct DesktopWorkspaceStoreInner {
    snapshot: Mutex<DesktopWorkspaceSnapshot>,
    durable_path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct DesktopWorkspaceStore {
    inner: Arc<DesktopWorkspaceStoreInner>,
}

impl Default for DesktopWorkspaceStore {
    fn default() -> Self {
        Self {
            inner: Arc::new(DesktopWorkspaceStoreInner {
                snapshot: Mutex::new(DesktopWorkspaceSnapshot::default()),
                durable_path: None,
            }),
        }
    }
}

impl DesktopWorkspaceStore {
    fn open(path: PathBuf) -> Result<Self, TerminalGatewayError> {
        let snapshot = match load_desktop_workspace(&path)
            .map_err(TerminalGatewayError::WorkspaceIo)?
        {
            DesktopWorkspaceLoad::Snapshot(snapshot) => snapshot,
            DesktopWorkspaceLoad::Missing => {
                let snapshot = DesktopWorkspaceSnapshot::default();
                replace_desktop_workspace(&path, &snapshot)
                    .map_err(TerminalGatewayError::WorkspaceIo)?;
                snapshot
            }
            DesktopWorkspaceLoad::Invalid => {
                eprintln!(
                    "hyper-term: invalid desktop workspace state at {}; restoring the default Terminal layout",
                    path.display()
                );
                let snapshot = DesktopWorkspaceSnapshot::default();
                replace_desktop_workspace(&path, &snapshot)
                    .map_err(TerminalGatewayError::WorkspaceIo)?;
                snapshot
            }
        };
        Ok(Self {
            inner: Arc::new(DesktopWorkspaceStoreInner {
                snapshot: Mutex::new(snapshot),
                durable_path: Some(path),
            }),
        })
    }

    pub fn snapshot_json(&self) -> Result<String, TerminalGatewayError> {
        let snapshot = self
            .inner
            .snapshot
            .lock()
            .map_err(|_| TerminalGatewayError::WorkspaceState)?;
        serde_json::to_string(&*snapshot).map_err(|_| TerminalGatewayError::WorkspaceState)
    }

    fn update(&self, next: DesktopWorkspaceSnapshot) -> Result<(), DesktopWorkspaceUpdateError> {
        validate_desktop_workspace(&next)?;
        let mut current = self
            .inner
            .snapshot
            .lock()
            .map_err(|_| DesktopWorkspaceUpdateError::Unavailable)?;
        if next.revision < current.revision {
            return Err(DesktopWorkspaceUpdateError::Stale);
        }
        if next.revision == current.revision && next != *current {
            return Err(DesktopWorkspaceUpdateError::Conflict);
        }
        if next == *current {
            return Ok(());
        }
        if let Some(path) = &self.inner.durable_path {
            replace_desktop_workspace(path, &next)
                .map_err(|_| DesktopWorkspaceUpdateError::Unavailable)?;
        }
        *current = next;
        Ok(())
    }
}

enum DesktopWorkspaceLoad {
    Missing,
    Invalid,
    Snapshot(DesktopWorkspaceSnapshot),
}

fn load_desktop_workspace(path: &Path) -> Result<DesktopWorkspaceLoad, std::io::Error> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DesktopWorkspaceLoad::Missing);
        }
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_DESKTOP_WORKSPACE_BYTES as u64
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Ok(DesktopWorkspaceLoad::Invalid);
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let mut encoded = Vec::with_capacity(metadata.len() as usize);
    Read::by_ref(&mut file)
        .take(MAX_DESKTOP_WORKSPACE_BYTES as u64 + 1)
        .read_to_end(&mut encoded)?;
    if encoded.len() > MAX_DESKTOP_WORKSPACE_BYTES {
        return Ok(DesktopWorkspaceLoad::Invalid);
    }
    let Ok(snapshot) = serde_json::from_slice::<DesktopWorkspaceSnapshot>(&encoded) else {
        return Ok(DesktopWorkspaceLoad::Invalid);
    };
    if validate_desktop_workspace(&snapshot).is_err() {
        return Ok(DesktopWorkspaceLoad::Invalid);
    }
    Ok(DesktopWorkspaceLoad::Snapshot(snapshot))
}

fn replace_desktop_workspace(
    path: &Path,
    snapshot: &DesktopWorkspaceSnapshot,
) -> Result<(), std::io::Error> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "desktop workspace state requires a parent directory",
        )
    })?;
    let parent_metadata = fs::symlink_metadata(parent)?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "desktop workspace parent is not a regular directory",
        ));
    }
    let mut encoded = serde_json::to_vec(snapshot)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()))?;
    encoded.push(b'\n');
    if encoded.len() > MAX_DESKTOP_WORKSPACE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "desktop workspace state exceeds its byte budget",
        ));
    }
    let temporary = parent.join(format!(".desktop-workspace-{}.tmp", Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        file.write_all(&encoded)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        File::open(parent)?.sync_all()?;
        Ok::<(), std::io::Error>(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[derive(Debug)]
pub struct TerminalGatewayHandle {
    address: SocketAddr,
    desktop_workspace: DesktopWorkspaceStore,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), std::io::Error>>>,
}

impl TerminalGatewayHandle {
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn desktop_workspace(&self) -> DesktopWorkspaceStore {
        self.desktop_workspace.clone()
    }

    pub async fn shutdown(mut self) -> Result<(), TerminalGatewayError> {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(task) = self.task.take() {
            task.await??;
        }
        Ok(())
    }
}

impl Drop for TerminalGatewayHandle {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

#[derive(Debug, Error)]
pub enum TerminalGatewayError {
    #[error("terminal gateway must bind to a loopback address, got {0}")]
    NonLoopbackBind(SocketAddr),
    #[error("terminal gateway token must contain at least {MIN_TOKEN_BYTES} bytes")]
    WeakToken,
    #[error("terminal gateway asset directory is invalid: {0}")]
    InvalidAssets(PathBuf),
    #[error("terminal gateway I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("terminal gateway task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("terminal gateway desktop workspace state is unavailable")]
    WorkspaceState,
    #[error("terminal gateway desktop workspace I/O error: {0}")]
    WorkspaceIo(std::io::Error),
}

#[derive(Clone)]
struct GatewayRuntime {
    daemon: DaemonState,
    assets: Arc<PathBuf>,
    token: Arc<str>,
    origin: Arc<str>,
    default_cwd: Option<PathBuf>,
    attachments: Arc<Mutex<HashMap<TerminalAttachmentId, Attachment>>>,
    session_operations: Arc<[Mutex<()>; TERMINAL_SESSION_SLOTS]>,
    desktop_workspace: DesktopWorkspaceStore,
}

#[derive(Clone)]
struct Attachment {
    session_id: u16,
    terminal_id: TerminalId,
    client_id: ClientId,
    next_input_sequence: u64,
    resize_generation: u64,
    active_connection: Option<Uuid>,
    metadata_revision: u64,
    title: Option<String>,
    cwd: Option<String>,
}

#[derive(Debug, Serialize)]
struct TerminalMetadataSnapshot {
    version: u16,
    sessions: Vec<TerminalSessionMetadata>,
}

#[derive(Debug, Serialize)]
struct TerminalSessionMetadata {
    session_id: u16,
    revision: u64,
    title: Option<String>,
    cwd: Option<String>,
}

struct ActiveAttachment {
    session_id: u16,
    attachment_id: TerminalAttachmentId,
    connection_id: Uuid,
    terminal_id: TerminalId,
    client_id: ClientId,
    lease_id: InputLeaseId,
    next_input_sequence: u64,
    resize_generation: u64,
    metadata_revision: u64,
}

#[derive(Debug, Error)]
enum ConnectionError {
    #[error("the first terminal message must be a hello control message")]
    HelloRequired,
    #[error("terminal protocol version {0} is unsupported")]
    UnsupportedProtocol(u16),
    #[error("terminal attachment is already connected")]
    AttachmentBusy,
    #[error("terminal attachment belongs to a different desktop tab")]
    AttachmentSessionMismatch,
    #[error("terminal desktop tab id {0} is invalid")]
    InvalidSessionId(u16),
    #[error("terminal desktop tab {0} is unavailable for cwd inheritance")]
    InheritedSessionUnavailable(u16),
    #[error("terminal input sequence {actual} does not match expected {expected}")]
    InputSequence { expected: u64, actual: u64 },
    #[error("terminal resize generation {actual} does not match expected {expected}")]
    ResizeGeneration { expected: u64, actual: u64 },
    #[error("terminal metadata is invalid")]
    InvalidMetadata,
    #[error("terminal WebSocket message is invalid: {0}")]
    InvalidMessage(String),
    #[error("terminal attachment state is unavailable")]
    AttachmentState,
    #[error(transparent)]
    Daemon(#[from] DaemonError),
}

impl ConnectionError {
    fn code(&self) -> &'static str {
        match self {
            Self::HelloRequired => "hello_required",
            Self::UnsupportedProtocol(_) => "protocol",
            Self::AttachmentBusy => "attachment_busy",
            Self::AttachmentSessionMismatch => "attachment_session",
            Self::InvalidSessionId(_) => "session_id",
            Self::InheritedSessionUnavailable(_) => "inherit_session",
            Self::InputSequence { .. } => "input_sequence",
            Self::ResizeGeneration { .. } => "resize_generation",
            Self::InvalidMetadata => "metadata",
            Self::InvalidMessage(_) => "invalid_message",
            Self::AttachmentState => "attachment_state",
            Self::Daemon(_) => "daemon",
        }
    }

    fn control(&self) -> TerminalWebServerControl {
        TerminalWebServerControl::Error {
            code: self.code().into(),
            message: self.to_string(),
        }
    }
}

#[derive(Deserialize)]
struct AuthQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
struct CloseSessionQuery {
    token: Option<String>,
    session_id: Option<u16>,
}

#[derive(Debug, Eq, PartialEq)]
enum DesktopWorkspaceUpdateError {
    Invalid,
    Stale,
    Conflict,
    Unavailable,
}

enum Outbound {
    Binary(Vec<u8>),
    Control(TerminalWebServerControl),
    End,
}

pub async fn spawn_terminal_gateway(
    config: TerminalGatewayConfig,
    daemon: DaemonState,
) -> Result<TerminalGatewayHandle, TerminalGatewayError> {
    if !config.bind.ip().is_loopback() {
        return Err(TerminalGatewayError::NonLoopbackBind(config.bind));
    }
    if config.token.len() < MIN_TOKEN_BYTES {
        return Err(TerminalGatewayError::WeakToken);
    }
    let assets = config
        .assets
        .canonicalize()
        .map_err(|_| TerminalGatewayError::InvalidAssets(config.assets.clone()))?;
    if !assets.is_dir() || !assets.join("index.html").is_file() {
        return Err(TerminalGatewayError::InvalidAssets(assets));
    }

    let listener = TcpListener::bind(config.bind).await?;
    let address = listener.local_addr()?;
    let desktop_workspace_store = match config.desktop_workspace_state {
        Some(path) => DesktopWorkspaceStore::open(path)?,
        None => DesktopWorkspaceStore::default(),
    };
    let runtime = GatewayRuntime {
        daemon,
        assets: Arc::new(assets),
        token: Arc::from(config.token),
        origin: Arc::from(format!("http://{address}")),
        default_cwd: config.default_cwd,
        attachments: Arc::new(Mutex::new(HashMap::new())),
        session_operations: Arc::new(std::array::from_fn(|_| Mutex::new(()))),
        desktop_workspace: desktop_workspace_store.clone(),
    };
    let router = Router::new()
        .route("/terminal", get(upgrade_terminal))
        .route("/terminal/session/close", post(close_terminal_session))
        .route("/terminal/sessions/metadata", get(get_terminal_metadata))
        .route(
            "/desktop/workspace",
            get(get_desktop_workspace).post(update_desktop_workspace),
        )
        .fallback(get(serve_asset))
        .with_state(runtime);
    let (shutdown_sender, shutdown_receiver) = oneshot::channel();
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = shutdown_receiver.await;
            })
            .await
    });
    Ok(TerminalGatewayHandle {
        address,
        desktop_workspace: desktop_workspace_store,
        shutdown: Some(shutdown_sender),
        task: Some(task),
    })
}

async fn get_terminal_metadata(
    State(runtime): State<GatewayRuntime>,
    Query(query): Query<AuthQuery>,
) -> Response {
    if !authorized(&runtime, query.token.as_deref()) {
        return status_response(
            StatusCode::UNAUTHORIZED,
            "terminal gateway token is invalid",
        );
    }
    let Ok(attachments) = runtime.attachments.lock() else {
        return status_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "terminal metadata is unavailable",
        );
    };
    let mut sessions = attachments
        .values()
        .filter(|attachment| attachment.metadata_revision > 0)
        .map(|attachment| TerminalSessionMetadata {
            session_id: attachment.session_id,
            revision: attachment.metadata_revision,
            title: attachment.title.clone(),
            cwd: attachment.cwd.clone(),
        })
        .collect::<Vec<_>>();
    sessions.sort_unstable_by_key(|session| session.session_id);
    let Ok(body) = serde_json::to_vec(&TerminalMetadataSnapshot {
        version: TERMINAL_METADATA_VERSION,
        sessions,
    }) else {
        return status_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "terminal metadata is unavailable",
        );
    };
    secure_response(
        StatusCode::OK,
        "application/json; charset=utf-8",
        Body::from(body),
    )
}

async fn get_desktop_workspace(
    State(runtime): State<GatewayRuntime>,
    Query(query): Query<AuthQuery>,
) -> Response {
    if !authorized(&runtime, query.token.as_deref()) {
        return status_response(
            StatusCode::UNAUTHORIZED,
            "terminal gateway token is invalid",
        );
    }
    match runtime.desktop_workspace.snapshot_json() {
        Ok(snapshot) => secure_response(
            StatusCode::OK,
            "application/json; charset=utf-8",
            Body::from(snapshot),
        ),
        Err(_) => status_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "desktop workspace state is unavailable",
        ),
    }
}

async fn update_desktop_workspace(
    State(runtime): State<GatewayRuntime>,
    Query(query): Query<AuthQuery>,
    body: Bytes,
) -> Response {
    if !authorized(&runtime, query.token.as_deref()) {
        return status_response(
            StatusCode::UNAUTHORIZED,
            "terminal gateway token is invalid",
        );
    }
    if body.len() > MAX_DESKTOP_WORKSPACE_BYTES {
        return status_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "desktop workspace snapshot is too large",
        );
    }
    let Ok(snapshot) = serde_json::from_slice::<DesktopWorkspaceSnapshot>(&body) else {
        return status_response(
            StatusCode::BAD_REQUEST,
            "desktop workspace snapshot is invalid",
        );
    };
    match runtime.desktop_workspace.update(snapshot) {
        Ok(()) => secure_response(
            StatusCode::NO_CONTENT,
            "text/plain; charset=utf-8",
            Body::empty(),
        ),
        Err(DesktopWorkspaceUpdateError::Invalid) => status_response(
            StatusCode::BAD_REQUEST,
            "desktop workspace snapshot is invalid",
        ),
        Err(DesktopWorkspaceUpdateError::Stale | DesktopWorkspaceUpdateError::Conflict) => {
            status_response(
                StatusCode::CONFLICT,
                "desktop workspace snapshot revision conflicts",
            )
        }
        Err(DesktopWorkspaceUpdateError::Unavailable) => status_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "desktop workspace state is unavailable",
        ),
    }
}

fn validate_desktop_workspace(
    snapshot: &DesktopWorkspaceSnapshot,
) -> Result<(), DesktopWorkspaceUpdateError> {
    if snapshot.version != DESKTOP_WORKSPACE_VERSION
        || snapshot.sessions.is_empty()
        || snapshot.sessions.len() > MAX_DESKTOP_SESSIONS
        || snapshot.active_session_id == 0
        || snapshot.next_session_id == 0
        || !valid_agent_provider(&snapshot.selected_agent_provider)
    {
        return Err(DesktopWorkspaceUpdateError::Invalid);
    }
    let mut session_ids = HashSet::with_capacity(snapshot.sessions.len());
    for session in &snapshot.sessions {
        if session.id == 0 || !session_ids.insert(session.id) {
            return Err(DesktopWorkspaceUpdateError::Invalid);
        }
        match (session.mode.as_str(), session.agent_provider.as_deref()) {
            ("terminal", None) => {}
            ("agent", Some(provider)) if valid_agent_provider(provider) => {}
            _ => return Err(DesktopWorkspaceUpdateError::Invalid),
        }
    }
    if !session_ids.contains(&snapshot.active_session_id)
        || session_ids.contains(&snapshot.next_session_id)
    {
        return Err(DesktopWorkspaceUpdateError::Invalid);
    }
    Ok(())
}

fn valid_agent_provider(provider: &str) -> bool {
    matches!(
        provider,
        "codex" | "codex-acp" | "claude-acp" | "copilot-acp"
    )
}

fn authorized(runtime: &GatewayRuntime, token: Option<&str>) -> bool {
    constant_time_eq(
        token.unwrap_or_default().as_bytes(),
        runtime.token.as_bytes(),
    )
}

async fn close_terminal_session(
    State(runtime): State<GatewayRuntime>,
    Query(query): Query<CloseSessionQuery>,
) -> Response {
    if !constant_time_eq(
        query.token.as_deref().unwrap_or_default().as_bytes(),
        runtime.token.as_bytes(),
    ) {
        return status_response(
            StatusCode::UNAUTHORIZED,
            "terminal gateway token is invalid",
        );
    }
    let Some(session_id @ 1..=MAX_TERMINAL_SESSION_ID) = query.session_id else {
        return status_response(StatusCode::BAD_REQUEST, "terminal session id is invalid");
    };
    match runtime.close_session(session_id) {
        Ok(()) => secure_response(
            StatusCode::NO_CONTENT,
            "text/plain; charset=utf-8",
            Body::empty(),
        ),
        Err(_) => status_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "terminal session close failed",
        ),
    }
}

async fn upgrade_terminal(
    State(runtime): State<GatewayRuntime>,
    Query(auth): Query<AuthQuery>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !constant_time_eq(
        auth.token.as_deref().unwrap_or_default().as_bytes(),
        runtime.token.as_bytes(),
    ) {
        return status_response(
            StatusCode::UNAUTHORIZED,
            "terminal gateway token is invalid",
        );
    }
    if headers.get(ORIGIN).and_then(|value| value.to_str().ok()) != Some(runtime.origin.as_ref()) {
        return status_response(StatusCode::FORBIDDEN, "terminal gateway origin is invalid");
    }

    upgrade
        .max_message_size(hyper_term_protocol::MAX_TERMINAL_WEB_PAYLOAD_BYTES + 1024)
        .on_upgrade(move |socket| terminal_connection(socket, runtime))
        .into_response()
}

async fn terminal_connection(mut socket: WebSocket, runtime: GatewayRuntime) {
    let hello = match receive_hello(&mut socket).await {
        Ok(hello) => hello,
        Err(error) => {
            let _ = send_control(&mut socket, error.control()).await;
            let _ = socket.close().await;
            return;
        }
    };
    let after_sequence = match &hello {
        TerminalWebClientControl::Hello { after_sequence, .. } => *after_sequence,
        _ => unreachable!("receive_hello returns only hello"),
    };
    let active = match runtime.activate(hello) {
        Ok(active) => active,
        Err(error) => {
            let _ = send_control(&mut socket, error.control()).await;
            let _ = socket.close().await;
            return;
        }
    };
    let subscription = match runtime
        .daemon
        .terminal_subscription(active.terminal_id, after_sequence)
    {
        Ok(subscription) => subscription,
        Err(error) => {
            let error = ConnectionError::Daemon(error);
            let _ = send_control(&mut socket, error.control()).await;
            runtime.deactivate(&active);
            let _ = socket.close().await;
            return;
        }
    };

    let ready = TerminalWebServerControl::Ready {
        protocol_version: TERMINAL_WEB_PROTOCOL_VERSION,
        attachment_id: active.attachment_id,
        terminal_id: active.terminal_id,
        next_input_sequence: active.next_input_sequence,
        resize_generation: active.resize_generation,
        metadata_revision: active.metadata_revision,
    };
    if send_control(&mut socket, ready).await.is_err()
        || send_replay(&mut socket, &subscription).await.is_err()
    {
        runtime.deactivate(&active);
        return;
    }
    if let Some(exit) = subscription.exit.clone() {
        let _ = send_control(
            &mut socket,
            TerminalWebServerControl::Exited {
                exit_code: exit.exit_code,
                signal: exit.signal,
            },
        )
        .await;
        runtime.deactivate(&active);
        let _ = socket.close().await;
        return;
    }

    let cancel = Arc::new(AtomicBool::new(false));
    let (outbound_sender, outbound_receiver) = mpsc::channel(OUTBOUND_QUEUE_MESSAGES);
    let output_task = spawn_output_pump(subscription, outbound_sender.clone(), Arc::clone(&cancel));
    let (socket_sender, socket_receiver) = socket.split();
    tokio::select! {
        _ = write_socket(socket_sender, outbound_receiver) => {}
        _ = read_socket(socket_receiver, outbound_sender, runtime.clone(), &active) => {}
    }
    cancel.store(true, Ordering::Release);
    let _ = output_task.await;
    runtime.deactivate(&active);
}

async fn receive_hello(
    socket: &mut WebSocket,
) -> Result<TerminalWebClientControl, ConnectionError> {
    let message = tokio::time::timeout(HELLO_TIMEOUT, socket.recv())
        .await
        .map_err(|_| ConnectionError::HelloRequired)?
        .ok_or(ConnectionError::HelloRequired)?
        .map_err(|error| ConnectionError::InvalidMessage(error.to_string()))?;
    let Message::Text(text) = message else {
        return Err(ConnectionError::HelloRequired);
    };
    let control = serde_json::from_str::<TerminalWebClientControl>(&text)
        .map_err(|error| ConnectionError::InvalidMessage(error.to_string()))?;
    let TerminalWebClientControl::Hello {
        protocol_version, ..
    } = control
    else {
        return Err(ConnectionError::HelloRequired);
    };
    if protocol_version != TERMINAL_WEB_PROTOCOL_VERSION {
        return Err(ConnectionError::UnsupportedProtocol(protocol_version));
    }
    Ok(control)
}

fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>, ConnectionError> {
    mutex.lock().map_err(|_| ConnectionError::AttachmentState)
}

async fn send_replay(
    socket: &mut WebSocket,
    subscription: &TerminalSubscription,
) -> Result<(), axum::Error> {
    match &subscription.replay {
        TerminalReplay::Chunks(chunks) => {
            for chunk in chunks {
                let encoded = encode_terminal_web_output(chunk.sequence, &chunk.bytes)
                    .expect("PTY chunks are bounded below the web transport limit");
                socket.send(Message::Binary(encoded.into())).await?;
            }
        }
        TerminalReplay::SnapshotRequired(snapshot) => {
            let tail = terminal_web_snapshot_tail(&snapshot.tail);
            let encoded = encode_terminal_web_snapshot(
                snapshot.base_sequence,
                snapshot.next_sequence,
                snapshot.total_bytes,
                tail,
            )
            .expect("bounded terminal snapshot tail");
            socket.send(Message::Binary(encoded.into())).await?;
        }
    }
    Ok(())
}

fn spawn_output_pump(
    subscription: TerminalSubscription,
    outbound: mpsc::Sender<Outbound>,
    cancel: Arc<AtomicBool>,
) -> JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        while !cancel.load(Ordering::Acquire) {
            match subscription.receiver.recv_timeout(SUBSCRIPTION_POLL) {
                Ok(TerminalEvent::Output(chunk)) => {
                    let encoded = encode_terminal_web_output(chunk.sequence, &chunk.bytes)
                        .expect("PTY chunks are bounded below the web transport limit");
                    if outbound.blocking_send(Outbound::Binary(encoded)).is_err() {
                        break;
                    }
                }
                Ok(TerminalEvent::Exited(exit)) => {
                    let _ = outbound.blocking_send(Outbound::Control(
                        TerminalWebServerControl::Exited {
                            exit_code: exit.exit_code,
                            signal: exit.signal,
                        },
                    ));
                    let _ = outbound.blocking_send(Outbound::End);
                    break;
                }
                Ok(TerminalEvent::Fault(message)) => {
                    let _ = outbound.blocking_send(Outbound::Control(
                        TerminalWebServerControl::Error {
                            code: "terminal_fault".into(),
                            message,
                        },
                    ));
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    // A full ordered subscriber queue is deliberately evicted
                    // by hyper-term-core so the PTY reader never blocks. Make
                    // that loss explicit to the browser and close the socket;
                    // its next attachment replays from the last acknowledged
                    // output sequence instead of remaining falsely Connected.
                    let error = TerminalWebServerControl::Error {
                        code: "output_lagged".into(),
                        message:
                            "Terminal output fell behind; reconnecting to replay missed output"
                                .into(),
                    };
                    let _ = outbound.blocking_send(Outbound::Control(error));
                    let _ = outbound.blocking_send(Outbound::End);
                    break;
                }
            }
        }
    })
}

fn terminal_web_snapshot_tail(tail: &[u8]) -> &[u8] {
    &tail[tail.len().saturating_sub(MAX_TERMINAL_WEB_PAYLOAD_BYTES)..]
}

async fn write_socket(
    mut socket: futures_util::stream::SplitSink<WebSocket, Message>,
    mut outbound: mpsc::Receiver<Outbound>,
) {
    while let Some(message) = outbound.recv().await {
        let result = match message {
            Outbound::Binary(bytes) => socket.send(Message::Binary(bytes.into())).await,
            Outbound::Control(control) => {
                let Ok(json) = serde_json::to_string(&control) else {
                    break;
                };
                socket.send(Message::Text(json.into())).await
            }
            Outbound::End => break,
        };
        if result.is_err() {
            break;
        }
    }
    let _ = socket.close().await;
}

async fn read_socket(
    mut socket: futures_util::stream::SplitStream<WebSocket>,
    outbound: mpsc::Sender<Outbound>,
    runtime: GatewayRuntime,
    active: &ActiveAttachment,
) {
    while let Some(message) = socket.next().await {
        let result = match message {
            Ok(Message::Binary(bytes)) => match decode_terminal_web_binary(&bytes) {
                Ok(TerminalWebBinaryFrame::Input { sequence, bytes }) => {
                    runtime.accept_input(active, sequence, bytes)
                }
                Ok(_) => Err(ConnectionError::InvalidMessage(
                    "client may send only binary input frames".into(),
                )),
                Err(error) => Err(ConnectionError::InvalidMessage(error.to_string())),
            },
            Ok(Message::Text(text)) => match serde_json::from_str(&text) {
                Ok(TerminalWebClientControl::Resize { generation, size }) => {
                    runtime.accept_resize(active, generation, size)
                }
                Ok(TerminalWebClientControl::Metadata {
                    revision,
                    title,
                    cwd,
                }) => runtime.accept_metadata(active, revision, title, cwd),
                Ok(TerminalWebClientControl::Close) => {
                    let result = runtime.close_attachment(active);
                    if result.is_ok() {
                        let _ = outbound.send(Outbound::End).await;
                    }
                    return;
                }
                Ok(TerminalWebClientControl::Hello { .. }) => Err(ConnectionError::InvalidMessage(
                    "hello may be sent only once".into(),
                )),
                Err(error) => Err(ConnectionError::InvalidMessage(error.to_string())),
            },
            Ok(Message::Close(_)) | Err(_) => return,
            Ok(Message::Ping(_) | Message::Pong(_)) => Ok(()),
        };
        if let Err(error) = result {
            let _ = outbound.send(Outbound::Control(error.control())).await;
            let _ = outbound.send(Outbound::End).await;
            return;
        }
    }
}

fn valid_display_metadata(value: Option<&str>, maximum: usize, absolute_path: bool) -> bool {
    let Some(value) = value else { return true };
    !value.is_empty()
        && value.len() <= maximum
        && (!absolute_path || value.starts_with('/'))
        && !value.chars().any(char::is_control)
}

async fn send_control(
    socket: &mut WebSocket,
    control: TerminalWebServerControl,
) -> Result<(), axum::Error> {
    let json = serde_json::to_string(&control).expect("server controls serialize");
    socket.send(Message::Text(json.into())).await
}

async fn serve_asset(State(runtime): State<GatewayRuntime>, uri: Uri) -> Response {
    let relative = uri.path().trim_start_matches('/');
    let relative = if relative.is_empty() {
        Path::new("index.html")
    } else {
        Path::new(relative)
    };
    if uri.path().contains('%')
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return status_response(StatusCode::BAD_REQUEST, "invalid asset path");
    }
    let candidate = runtime.assets.join(relative);
    let Ok(candidate) = candidate.canonicalize() else {
        return status_response(StatusCode::NOT_FOUND, "asset not found");
    };
    if !candidate.starts_with(runtime.assets.as_ref()) || !candidate.is_file() {
        return status_response(StatusCode::NOT_FOUND, "asset not found");
    }
    let Ok(bytes) = tokio::fs::read(&candidate).await else {
        return status_response(StatusCode::NOT_FOUND, "asset not found");
    };
    let content_type = match candidate.extension().and_then(|value| value.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    };
    secure_response(StatusCode::OK, content_type, Body::from(bytes))
}

fn status_response(status: StatusCode, message: &'static str) -> Response {
    secure_response(status, "text/plain; charset=utf-8", Body::from(message))
}

fn secure_response(status: StatusCode, content_type: &'static str, body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(TERMINAL_CSP),
    );
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn constant_time_eq(candidate: &[u8], expected: &[u8]) -> bool {
    if candidate.len() != expected.len() {
        return false;
    }
    let difference = candidate
        .iter()
        .zip(expected)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        });
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use hyper_term_protocol::{TerminalWebBinaryFrame, TerminalWebServerControl};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message as ClientMessage;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;

    #[test]
    fn web_snapshot_tail_never_exceeds_the_transport_frame_limit() {
        let tail = vec![7_u8; MAX_TERMINAL_WEB_PAYLOAD_BYTES * 2];
        let bounded = terminal_web_snapshot_tail(&tail);
        assert_eq!(bounded.len(), MAX_TERMINAL_WEB_PAYLOAD_BYTES);
        assert_eq!(
            bounded.as_ptr(),
            tail[MAX_TERMINAL_WEB_PAYLOAD_BYTES..].as_ptr()
        );
    }

    #[tokio::test]
    async fn disconnected_output_subscription_forces_an_explicit_replay_reconnect() {
        let (terminal_sender, terminal_receiver) = crossbeam_channel::bounded(1);
        drop(terminal_sender);
        let subscription = TerminalSubscription {
            replay: TerminalReplay::Chunks(Vec::new()),
            receiver: terminal_receiver,
            exit: None,
        };
        let (outbound_sender, mut outbound_receiver) = mpsc::channel(4);
        let task = spawn_output_pump(
            subscription,
            outbound_sender,
            Arc::new(AtomicBool::new(false)),
        );

        let Some(Outbound::Control(TerminalWebServerControl::Error { code, message })) =
            outbound_receiver.recv().await
        else {
            panic!("expected an output lag error");
        };
        assert_eq!(code, "output_lagged");
        assert!(message.contains("replay"));
        assert!(matches!(
            outbound_receiver.recv().await,
            Some(Outbound::End)
        ));
        task.await.expect("output pump");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn websocket_drives_the_real_user_shell_and_preserves_binary_output() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let assets = temporary.path().join("assets");
        std::fs::create_dir(&assets).expect("create assets");
        std::fs::write(assets.join("index.html"), "terminal").expect("write asset");
        let daemon = DaemonState::open(temporary.path().join("state")).expect("daemon");
        let daemon_probe = daemon.clone();
        let token = "0123456789abcdef0123456789abcdef".to_owned();
        let gateway = spawn_terminal_gateway(
            TerminalGatewayConfig {
                bind: "127.0.0.1:0".parse().expect("socket"),
                assets,
                token: token.clone(),
                default_cwd: Some(temporary.path().to_owned()),
                desktop_workspace_state: None,
            },
            daemon,
        )
        .await
        .expect("gateway");

        let origin = format!("http://{}", gateway.address());
        assert_websocket_rejected(
            gateway.address(),
            "0123456789abcdef0123456789abcdee",
            &origin,
            401,
        )
        .await;
        assert_websocket_rejected(gateway.address(), &token, "http://127.0.0.1:9", 403).await;
        let mut request = format!("ws://{}/terminal?token={token}", gateway.address())
            .into_client_request()
            .expect("request");
        request
            .headers_mut()
            .insert("origin", HeaderValue::from_str(&origin).expect("origin"));
        let (mut socket, _) = connect_async(request).await.expect("connect");
        let stale_attachment_id = TerminalAttachmentId::new();
        socket
            .send(ClientMessage::Text(
                serde_json::to_string(&TerminalWebClientControl::Hello {
                    protocol_version: TERMINAL_WEB_PROTOCOL_VERSION,
                    session_id: 7,
                    attachment_id: Some(stale_attachment_id),
                    after_sequence: 0,
                    size: TerminalSize {
                        cols: 80,
                        rows: 24,
                        pixel_width: 800,
                        pixel_height: 480,
                    },
                    cwd: None,
                    inherit_session_id: None,
                })
                .expect("hello")
                .into(),
            ))
            .await
            .expect("send hello");

        let (active_attachment_id, parent_terminal_id, next_input_sequence) = loop {
            let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
                .await
                .expect("ready timeout")
                .expect("ready message")
                .expect("ready frame");
            if let ClientMessage::Text(json) = message
                && let TerminalWebServerControl::Ready {
                    attachment_id,
                    terminal_id,
                    next_input_sequence,
                    ..
                } = serde_json::from_str(&json).expect("ready control")
            {
                break (attachment_id, terminal_id, next_input_sequence);
            }
        };
        assert_ne!(active_attachment_id, stale_attachment_id);
        socket
            .send(ClientMessage::Text(
                serde_json::to_string(&TerminalWebClientControl::Metadata {
                    revision: 3,
                    title: Some("cargo test".into()),
                    cwd: Some("/tmp/hyper-term".into()),
                })
                .expect("metadata")
                .into(),
            ))
            .await
            .expect("send metadata");
        socket
            .send(ClientMessage::Text(
                serde_json::to_string(&TerminalWebClientControl::Metadata {
                    revision: 2,
                    title: Some("stale title".into()),
                    cwd: Some("/tmp/stale".into()),
                })
                .expect("stale metadata")
                .into(),
            ))
            .await
            .expect("send stale metadata");
        assert_eq!(
            metadata_request(gateway.address(), "wrong-token").await.0,
            StatusCode::UNAUTHORIZED.as_u16()
        );
        let metadata_body = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let (status, body) = metadata_request(gateway.address(), &token).await;
                assert_eq!(status, StatusCode::OK.as_u16());
                let value: serde_json::Value =
                    serde_json::from_slice(&body).expect("metadata JSON");
                if value["sessions"]
                    .as_array()
                    .is_some_and(|sessions| !sessions.is_empty())
                {
                    break value;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("metadata projection timeout");
        assert_eq!(metadata_body["version"], 1);
        assert_eq!(metadata_body["sessions"][0]["session_id"], 7);
        assert_eq!(metadata_body["sessions"][0]["revision"], 3);
        assert_eq!(metadata_body["sessions"][0]["title"], "cargo test");
        assert_eq!(metadata_body["sessions"][0]["cwd"], "/tmp/hyper-term");
        socket
            .send(ClientMessage::Binary(
                encode_terminal_web_binary(&TerminalWebBinaryFrame::Input {
                    sequence: next_input_sequence,
                    bytes: b"printf '\\137\\137HYPER_TERM_GATEWAY_OK\\137\\137:%s\\n' \"$PWD\"\n"
                        .to_vec(),
                })
                .expect("input frame")
                .into(),
            ))
            .await
            .expect("send input");

        let expected = format!(
            "__HYPER_TERM_GATEWAY_OK__:{}",
            temporary
                .path()
                .canonicalize()
                .expect("canonical cwd")
                .display()
        );
        let mut transcript = Vec::new();
        while !String::from_utf8_lossy(&transcript).contains(&expected) {
            let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
                .await
                .expect("output timeout")
                .expect("output message")
                .expect("output frame");
            if let ClientMessage::Binary(bytes) = message {
                match decode_terminal_web_binary(&bytes).expect("terminal output") {
                    TerminalWebBinaryFrame::Output { bytes, .. }
                    | TerminalWebBinaryFrame::Snapshot { bytes, .. } => transcript.extend(bytes),
                    TerminalWebBinaryFrame::Input { .. } => panic!("server sent input"),
                }
            }
        }
        assert!(
            String::from_utf8_lossy(&transcript).contains(&expected),
            "default shell cwd was not applied: {}",
            String::from_utf8_lossy(&transcript)
        );

        socket
            .close(None)
            .await
            .expect("disconnect parent terminal");
        let reconnect_deadline = std::time::Instant::now() + Duration::from_secs(5);
        let reconnected_next_input_sequence = 'reconnect: loop {
            assert!(
                std::time::Instant::now() < reconnect_deadline,
                "terminal attachment did not become available for reconnect"
            );
            let mut reconnect_request =
                format!("ws://{}/terminal?token={token}", gateway.address())
                    .into_client_request()
                    .expect("reconnect request");
            reconnect_request
                .headers_mut()
                .insert("origin", HeaderValue::from_str(&origin).expect("origin"));
            let (mut candidate, _) = connect_async(reconnect_request)
                .await
                .expect("reconnect terminal");
            candidate
                .send(ClientMessage::Text(
                    serde_json::to_string(&TerminalWebClientControl::Hello {
                        protocol_version: TERMINAL_WEB_PROTOCOL_VERSION,
                        session_id: 7,
                        attachment_id: Some(active_attachment_id),
                        after_sequence: 0,
                        size: TerminalSize::default(),
                        cwd: None,
                        inherit_session_id: None,
                    })
                    .expect("reconnect hello")
                    .into(),
                ))
                .await
                .expect("send reconnect hello");
            let message = tokio::time::timeout(Duration::from_secs(2), candidate.next())
                .await
                .expect("reconnect response timeout")
                .expect("reconnect response")
                .expect("reconnect frame");
            if let ClientMessage::Text(json) = message {
                match serde_json::from_str::<TerminalWebServerControl>(&json)
                    .expect("reconnect control")
                {
                    TerminalWebServerControl::Ready {
                        attachment_id,
                        terminal_id,
                        next_input_sequence,
                        ..
                    } => {
                        assert_eq!(attachment_id, active_attachment_id);
                        assert_eq!(terminal_id, parent_terminal_id);
                        socket = candidate;
                        break 'reconnect next_input_sequence;
                    }
                    TerminalWebServerControl::Error { code, .. } if code == "attachment_busy" => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    control => panic!("unexpected reconnect control: {control:?}"),
                }
            }
        };
        assert_eq!(
            reconnected_next_input_sequence,
            next_input_sequence + 1,
            "reconnect must preserve the authority-owned input sequence"
        );

        let inherited_directory = temporary.path().join("inherited-project");
        std::fs::create_dir(&inherited_directory).expect("inherited directory");
        socket
            .send(ClientMessage::Binary(
                encode_terminal_web_binary(&TerminalWebBinaryFrame::Input {
                    sequence: reconnected_next_input_sequence,
                    bytes: format!(
                        "cd -- '{}' && printf '__HYPER_PARENT_CWD_READY__\\n'\n",
                        inherited_directory.display()
                    )
                    .into_bytes(),
                })
                .expect("cwd input frame")
                .into(),
            ))
            .await
            .expect("change parent cwd");
        let mut parent_transcript = Vec::new();
        while !String::from_utf8_lossy(&parent_transcript).contains("__HYPER_PARENT_CWD_READY__") {
            let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
                .await
                .expect("parent cwd timeout")
                .expect("parent cwd message")
                .expect("parent cwd frame");
            if let ClientMessage::Binary(bytes) = message
                && let TerminalWebBinaryFrame::Output { bytes, .. }
                | TerminalWebBinaryFrame::Snapshot { bytes, .. } =
                    decode_terminal_web_binary(&bytes).expect("parent cwd output")
            {
                parent_transcript.extend(bytes);
            }
        }
        let inherited_canonical = inherited_directory
            .canonicalize()
            .expect("canonical inherited directory");
        let inherited_deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if daemon_probe
                .terminal_working_directory(parent_terminal_id)
                .expect("query parent cwd")
                .as_deref()
                == Some(inherited_canonical.as_path())
            {
                break;
            }
            assert!(
                std::time::Instant::now() < inherited_deadline,
                "parent terminal cwd did not update"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let mut inherited_request = format!("ws://{}/terminal?token={token}", gateway.address())
            .into_client_request()
            .expect("inherited request");
        inherited_request
            .headers_mut()
            .insert("origin", HeaderValue::from_str(&origin).expect("origin"));
        let (mut inherited_socket, _) = connect_async(inherited_request)
            .await
            .expect("connect inherited terminal");
        inherited_socket
            .send(ClientMessage::Text(
                serde_json::to_string(&TerminalWebClientControl::Hello {
                    protocol_version: TERMINAL_WEB_PROTOCOL_VERSION,
                    session_id: 8,
                    attachment_id: None,
                    after_sequence: 0,
                    size: TerminalSize::default(),
                    cwd: Some(PathBuf::from("/tmp")),
                    inherit_session_id: Some(7),
                })
                .expect("inherited hello")
                .into(),
            ))
            .await
            .expect("send inherited hello");
        let inherited_input_sequence = loop {
            let message = tokio::time::timeout(Duration::from_secs(5), inherited_socket.next())
                .await
                .expect("inherited ready timeout")
                .expect("inherited ready message")
                .expect("inherited ready frame");
            if let ClientMessage::Text(json) = message
                && let TerminalWebServerControl::Ready {
                    next_input_sequence,
                    ..
                } = serde_json::from_str(&json).expect("inherited ready control")
            {
                break next_input_sequence;
            }
        };
        inherited_socket
            .send(ClientMessage::Binary(
                encode_terminal_web_binary(&TerminalWebBinaryFrame::Input {
                    sequence: inherited_input_sequence,
                    bytes: b"printf '__HYPER_INHERITED_CWD__:%s\\n' \"$PWD\"\n".to_vec(),
                })
                .expect("inherited input frame")
                .into(),
            ))
            .await
            .expect("probe inherited cwd");
        let inherited_expected =
            format!("__HYPER_INHERITED_CWD__:{}", inherited_canonical.display());
        let mut inherited_transcript = Vec::new();
        while !String::from_utf8_lossy(&inherited_transcript).contains(&inherited_expected) {
            let message = tokio::time::timeout(Duration::from_secs(5), inherited_socket.next())
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "inherited output timeout; transcript={:?}",
                        String::from_utf8_lossy(&inherited_transcript)
                    )
                })
                .expect("inherited output message")
                .expect("inherited output frame");
            if let ClientMessage::Binary(bytes) = message
                && let TerminalWebBinaryFrame::Output { bytes, .. }
                | TerminalWebBinaryFrame::Snapshot { bytes, .. } =
                    decode_terminal_web_binary(&bytes).expect("inherited output")
            {
                inherited_transcript.extend(bytes);
            }
        }

        assert_eq!(
            post_close(gateway.address(), "wrong-token", 7).await,
            StatusCode::UNAUTHORIZED.as_u16()
        );
        assert_eq!(
            post_close(gateway.address(), &token, 7).await,
            StatusCode::NO_CONTENT.as_u16()
        );
        assert!(matches!(
            daemon_probe.terminal_subscription(parent_terminal_id, 0),
            Err(DaemonError::Terminal(hyper_term_core::TerminalError::NotFound(id)))
                if id == parent_terminal_id
        ));
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(message) = socket.next().await {
                match message {
                    Ok(ClientMessage::Close(_)) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
        })
        .await
        .expect("closed socket timeout");
        gateway.shutdown().await.expect("shutdown gateway");
    }

    async fn post_close(address: SocketAddr, token: &str, session_id: u16) -> u16 {
        let mut stream = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect HTTP close");
        let request = format!(
            "POST /terminal/session/close?token={token}&session_id={session_id} HTTP/1.1\r\nHost: {address}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream
            .write_all(request.as_bytes())
            .await
            .expect("write HTTP close");
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .await
            .expect("read HTTP close");
        let status = String::from_utf8_lossy(&response);
        status
            .split_whitespace()
            .nth(1)
            .expect("HTTP status")
            .parse()
            .expect("numeric HTTP status")
    }

    async fn metadata_request(address: SocketAddr, token: &str) -> (u16, Vec<u8>) {
        let mut stream = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect terminal metadata HTTP");
        let request = format!(
            "GET /terminal/sessions/metadata?token={token} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
        );
        stream
            .write_all(request.as_bytes())
            .await
            .expect("write metadata request");
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .await
            .expect("read metadata response");
        let header_end = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("metadata HTTP response headers");
        let status = String::from_utf8_lossy(&response[..header_end])
            .split_whitespace()
            .nth(1)
            .expect("metadata HTTP status")
            .parse()
            .expect("numeric metadata HTTP status");
        (status, response[header_end + 4..].to_vec())
    }

    async fn assert_websocket_rejected(
        address: SocketAddr,
        token: &str,
        origin: &str,
        expected_status: u16,
    ) {
        let mut request = format!("ws://{address}/terminal?token={token}")
            .into_client_request()
            .expect("request");
        request.headers_mut().insert(
            "origin",
            HeaderValue::from_str(origin).expect("origin header"),
        );
        let error = connect_async(request).await.expect_err("must reject");
        let tokio_tungstenite::tungstenite::Error::Http(response) = error else {
            panic!("expected HTTP rejection, got {error}");
        };
        assert_eq!(response.status().as_u16(), expected_status);
    }

    #[tokio::test]
    async fn desktop_workspace_is_authenticated_bounded_and_revision_ordered() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let assets = temporary.path().join("assets");
        std::fs::create_dir(&assets).expect("create assets");
        std::fs::write(assets.join("index.html"), "terminal").expect("write asset");
        let daemon_state = temporary.path().join("state");
        let workspace_state = daemon_state.join(DESKTOP_WORKSPACE_STATE_FILE);
        let daemon = DaemonState::open(&daemon_state).expect("daemon");
        let token = "0123456789abcdef0123456789abcdef".to_owned();
        let gateway = spawn_terminal_gateway(
            TerminalGatewayConfig {
                bind: "127.0.0.1:0".parse().expect("socket"),
                assets: assets.clone(),
                token: token.clone(),
                default_cwd: None,
                desktop_workspace_state: Some(workspace_state.clone()),
            },
            daemon,
        )
        .await
        .expect("gateway");

        let (status, _) = workspace_request(gateway.address(), "GET", "wrong-token", &[]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());
        let (status, body) = workspace_request(gateway.address(), "GET", &token, &[]).await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(
            serde_json::from_slice::<DesktopWorkspaceSnapshot>(&body).expect("default snapshot"),
            DesktopWorkspaceSnapshot::default()
        );

        let snapshot = DesktopWorkspaceSnapshot {
            version: DESKTOP_WORKSPACE_VERSION,
            revision: 3,
            active_session_id: 2,
            next_session_id: 3,
            selected_agent_provider: "codex-acp".into(),
            sessions: vec![
                DesktopSessionSnapshot {
                    id: 1,
                    mode: "terminal".into(),
                    agent_provider: None,
                },
                DesktopSessionSnapshot {
                    id: 2,
                    mode: "agent".into(),
                    agent_provider: Some("codex-acp".into()),
                },
            ],
        };
        let encoded = serde_json::to_vec(&snapshot).expect("encode snapshot");
        let (status, _) = workspace_request(gateway.address(), "POST", &token, &encoded).await;
        assert_eq!(status, StatusCode::NO_CONTENT.as_u16());
        assert_eq!(
            serde_json::from_str::<DesktopWorkspaceSnapshot>(
                &gateway
                    .desktop_workspace()
                    .snapshot_json()
                    .expect("supervisor snapshot"),
            )
            .expect("decode supervisor snapshot"),
            snapshot
        );

        let mut stale = snapshot.clone();
        stale.revision = 2;
        let stale = serde_json::to_vec(&stale).expect("encode stale snapshot");
        let (status, _) = workspace_request(gateway.address(), "POST", &token, &stale).await;
        assert_eq!(status, StatusCode::CONFLICT.as_u16());

        let mut invalid = snapshot.clone();
        invalid.revision = 4;
        invalid.sessions[1].agent_provider = Some("unknown-agent".into());
        let invalid = serde_json::to_vec(&invalid).expect("encode invalid snapshot");
        let (status, _) = workspace_request(gateway.address(), "POST", &token, &invalid).await;
        assert_eq!(status, StatusCode::BAD_REQUEST.as_u16());

        let mut colliding = snapshot.clone();
        colliding.revision = 4;
        colliding.next_session_id = colliding.active_session_id;
        let colliding = serde_json::to_vec(&colliding).expect("encode colliding snapshot");
        let (status, _) = workspace_request(gateway.address(), "POST", &token, &colliding).await;
        assert_eq!(status, StatusCode::BAD_REQUEST.as_u16());

        let oversized = vec![b'x'; MAX_DESKTOP_WORKSPACE_BYTES + 1];
        let (status, _) = workspace_request(gateway.address(), "POST", &token, &oversized).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE.as_u16());
        gateway.shutdown().await.expect("shutdown gateway");

        let metadata = std::fs::metadata(&workspace_state).expect("workspace state metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        let durable_bytes = std::fs::read(&workspace_state).expect("read durable workspace");
        assert!(
            !durable_bytes
                .windows(token.len())
                .any(|window| window == token.as_bytes())
        );
        let reopened = spawn_terminal_gateway(
            TerminalGatewayConfig {
                bind: "127.0.0.1:0".parse().expect("socket"),
                assets: assets.clone(),
                token: token.clone(),
                default_cwd: None,
                desktop_workspace_state: Some(workspace_state.clone()),
            },
            DaemonState::open(&daemon_state).expect("reopened daemon"),
        )
        .await
        .expect("reopened gateway");
        let (status, body) = workspace_request(reopened.address(), "GET", &token, &[]).await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(
            serde_json::from_slice::<DesktopWorkspaceSnapshot>(&body)
                .expect("reopened workspace snapshot"),
            snapshot
        );
        reopened
            .shutdown()
            .await
            .expect("shutdown reopened gateway");

        std::fs::write(&workspace_state, b"{truncated").expect("corrupt workspace state");
        std::fs::set_permissions(&workspace_state, std::fs::Permissions::from_mode(0o600))
            .expect("private corrupt state");
        let recovered = spawn_terminal_gateway(
            TerminalGatewayConfig {
                bind: "127.0.0.1:0".parse().expect("socket"),
                assets,
                token: token.clone(),
                default_cwd: None,
                desktop_workspace_state: Some(workspace_state.clone()),
            },
            DaemonState::open(&daemon_state).expect("recovered daemon"),
        )
        .await
        .expect("recovered gateway");
        let (status, body) = workspace_request(recovered.address(), "GET", &token, &[]).await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(
            serde_json::from_slice::<DesktopWorkspaceSnapshot>(&body)
                .expect("recovered workspace snapshot"),
            DesktopWorkspaceSnapshot::default()
        );
        recovered
            .shutdown()
            .await
            .expect("shutdown recovered gateway");
        assert_eq!(
            serde_json::from_slice::<DesktopWorkspaceSnapshot>(
                &std::fs::read(&workspace_state).expect("read recovered state"),
            )
            .expect("decode recovered state"),
            DesktopWorkspaceSnapshot::default()
        );
    }

    async fn workspace_request(
        address: SocketAddr,
        method: &str,
        token: &str,
        body: &[u8],
    ) -> (u16, Vec<u8>) {
        let mut stream = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect workspace HTTP");
        let request = format!(
            "{method} /desktop/workspace?token={token} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream
            .write_all(request.as_bytes())
            .await
            .expect("write workspace request");
        stream.write_all(body).await.expect("write workspace body");
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .await
            .expect("read workspace response");
        let header_end = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("HTTP response headers");
        let headers = String::from_utf8_lossy(&response[..header_end]);
        let status = headers
            .split_whitespace()
            .nth(1)
            .expect("HTTP status")
            .parse()
            .expect("numeric HTTP status");
        (status, response[header_end + 4..].to_vec())
    }

    #[tokio::test]
    async fn gateway_rejects_non_loopback_and_weak_tokens() {
        let daemon = DaemonState::open(tempfile::tempdir().expect("temp").path()).expect("daemon");
        let error = spawn_terminal_gateway(
            TerminalGatewayConfig {
                bind: "0.0.0.0:0".parse().expect("socket"),
                assets: PathBuf::new(),
                token: "short".into(),
                default_cwd: None,
                desktop_workspace_state: None,
            },
            daemon,
        )
        .await
        .expect_err("public bind must fail");
        assert!(matches!(error, TerminalGatewayError::NonLoopbackBind(_)));
    }

    #[test]
    fn token_comparison_checks_every_equal_length_byte() {
        assert!(constant_time_eq(b"0123456789", b"0123456789"));
        assert!(!constant_time_eq(b"0123456788", b"0123456789"));
        assert!(!constant_time_eq(b"short", b"longer"));
    }

    #[test]
    fn terminal_metadata_validation_is_bounded_and_display_only() {
        assert!(valid_display_metadata(
            Some("cargo test"),
            MAX_TERMINAL_TITLE_BYTES,
            false
        ));
        assert!(valid_display_metadata(
            Some("/tmp/project"),
            MAX_TERMINAL_CWD_BYTES,
            true
        ));
        assert!(!valid_display_metadata(
            Some("relative"),
            MAX_TERMINAL_CWD_BYTES,
            true
        ));
        assert!(!valid_display_metadata(
            Some("bad\u{7}title"),
            MAX_TERMINAL_TITLE_BYTES,
            false
        ));
        assert!(!valid_display_metadata(
            Some(&"x".repeat(MAX_TERMINAL_TITLE_BYTES + 1)),
            MAX_TERMINAL_TITLE_BYTES,
            false,
        ));
    }
}
