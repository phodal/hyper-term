use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hyper_term_protocol::{AgentCapabilityRequestId, OperationId, TaskId};

use crate::DaemonError;

pub const DEFAULT_AGENT_CAPABILITY_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub const DEFAULT_AGENT_INVALID_REQUEST_LIMIT: usize = 8;
const MAX_AGENT_CAPABILITY_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_AGENT_INVALID_REQUEST_LIMIT: usize = 64;
const MAX_AGENT_CAPABILITY_TOOLS: usize = 16;
const MAX_AGENT_PENDING_OPERATIONS: usize = 128;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct AgentCapabilityBinding {
    pub(super) connector_request_id: AgentCapabilityRequestId,
    pub(super) tool_name: String,
    pub(super) proposal_digest: String,
    pub(super) arguments_digest: String,
}

#[derive(Default)]
struct AgentCapabilityState {
    bindings: HashMap<OperationId, AgentCapabilityBinding>,
    reserved_request_ids: HashSet<AgentCapabilityRequestId>,
    completed_bindings: VecDeque<OperationId>,
}

#[derive(Clone, Debug)]
pub struct AgentCapabilityPolicy {
    pub task_id: TaskId,
    pub allowed_tools: Vec<String>,
    pub lifetime: Duration,
    pub invalid_request_limit: usize,
}

impl AgentCapabilityPolicy {
    pub fn new(
        task_id: TaskId,
        allowed_tools: impl IntoIterator<Item = String>,
    ) -> Result<Self, DaemonError> {
        let mut unique = HashSet::new();
        let mut allowed_tools = allowed_tools
            .into_iter()
            .filter(|tool| unique.insert(tool.clone()))
            .collect::<Vec<_>>();
        allowed_tools.sort_unstable();
        let policy = Self {
            task_id,
            allowed_tools,
            lifetime: DEFAULT_AGENT_CAPABILITY_LIFETIME,
            invalid_request_limit: DEFAULT_AGENT_INVALID_REQUEST_LIMIT,
        };
        policy.validate()?;
        Ok(policy)
    }

    pub fn with_lifetime(mut self, lifetime: Duration) -> Result<Self, DaemonError> {
        self.lifetime = lifetime;
        self.validate()?;
        Ok(self)
    }

    pub fn with_invalid_request_limit(
        mut self,
        invalid_request_limit: usize,
    ) -> Result<Self, DaemonError> {
        self.invalid_request_limit = invalid_request_limit;
        self.validate()?;
        Ok(self)
    }

    pub(super) fn validate(&self) -> Result<(), DaemonError> {
        if self.allowed_tools.is_empty()
            || self.allowed_tools.len() > MAX_AGENT_CAPABILITY_TOOLS
            || self.lifetime.is_zero()
            || self.lifetime > MAX_AGENT_CAPABILITY_LIFETIME
            || self.invalid_request_limit == 0
            || self.invalid_request_limit > MAX_AGENT_INVALID_REQUEST_LIMIT
            || self
                .allowed_tools
                .iter()
                .any(|tool| !is_brokered_tool(tool))
        {
            return Err(DaemonError::InvalidAgentCapabilityPolicy);
        }
        Ok(())
    }
}

fn is_brokered_tool(tool: &str) -> bool {
    matches!(
        tool,
        "hyper_term.diff.review" | "hyper_term.lsp.query" | "hyper_term.genui.compile"
    )
}

#[derive(Clone, Copy, Debug)]
pub(super) enum CapabilityRevocationReason {
    ServerDropped,
    Expired,
    InvalidRequestBudget,
    ListenerFailed,
}

impl CapabilityRevocationReason {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::ServerDropped => "Agent MCP capability was revoked when the session stopped",
            Self::Expired => "Agent MCP capability expired before dispatch",
            Self::InvalidRequestBudget => {
                "Agent MCP capability exceeded its invalid-request budget"
            }
            Self::ListenerFailed => "Agent MCP capability listener stopped unexpectedly",
        }
    }
}

type RevocationCallback = Box<dyn FnOnce(CapabilityRevocationReason) + Send + 'static>;

pub(super) struct CapabilityControl {
    revoked: AtomicBool,
    expires_at: Option<Instant>,
    invalid_requests: AtomicUsize,
    invalid_request_limit: Option<usize>,
    next_connection_id: AtomicU64,
    connections: Mutex<HashMap<u64, UnixStream>>,
    capability_state: Mutex<AgentCapabilityState>,
    on_revoke: Mutex<Option<RevocationCallback>>,
}

impl CapabilityControl {
    pub(super) fn desktop() -> Arc<Self> {
        Arc::new(Self {
            revoked: AtomicBool::new(false),
            expires_at: None,
            invalid_requests: AtomicUsize::new(0),
            invalid_request_limit: None,
            next_connection_id: AtomicU64::new(1),
            connections: Mutex::new(HashMap::new()),
            capability_state: Mutex::new(AgentCapabilityState::default()),
            on_revoke: Mutex::new(None),
        })
    }

    pub(super) fn agent(
        policy: &AgentCapabilityPolicy,
        on_revoke: RevocationCallback,
    ) -> Result<Arc<Self>, DaemonError> {
        let expires_at = Instant::now()
            .checked_add(policy.lifetime)
            .ok_or(DaemonError::InvalidAgentCapabilityPolicy)?;
        Ok(Arc::new(Self {
            revoked: AtomicBool::new(false),
            expires_at: Some(expires_at),
            invalid_requests: AtomicUsize::new(0),
            invalid_request_limit: Some(policy.invalid_request_limit),
            next_connection_id: AtomicU64::new(1),
            connections: Mutex::new(HashMap::new()),
            capability_state: Mutex::new(AgentCapabilityState::default()),
            on_revoke: Mutex::new(Some(on_revoke)),
        }))
    }

    pub(super) fn is_active(&self) -> bool {
        if self.revoked.load(Ordering::Acquire) {
            return false;
        }
        if self
            .expires_at
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.revoke(CapabilityRevocationReason::Expired);
            return false;
        }
        true
    }

    pub(super) fn register_connection(
        self: &Arc<Self>,
        stream: &UnixStream,
    ) -> io::Result<Option<CapabilityConnectionGuard>> {
        if !self.is_active() {
            return Ok(None);
        }
        let tracked = stream.try_clone()?;
        let connection_id = self.next_connection_id.fetch_add(1, Ordering::Relaxed);
        lock_io(&self.connections)?.insert(connection_id, tracked);
        if !self.is_active() {
            lock_io(&self.connections)?.remove(&connection_id);
            return Ok(None);
        }
        Ok(Some(CapabilityConnectionGuard {
            control: Arc::clone(self),
            connection_id,
        }))
    }

    pub(super) fn record_invalid_request(&self) -> bool {
        let Some(limit) = self.invalid_request_limit else {
            return false;
        };
        let count = self.invalid_requests.fetch_add(1, Ordering::AcqRel) + 1;
        if count >= limit {
            self.revoke(CapabilityRevocationReason::InvalidRequestBudget);
            true
        } else {
            false
        }
    }

    pub(super) fn bind_operation(
        &self,
        operation_id: OperationId,
        binding: AgentCapabilityBinding,
    ) -> Result<(), DaemonError> {
        let mut state = self
            .capability_state
            .lock()
            .map_err(|_| DaemonError::AgentCapabilityStatePoisoned)?;
        if !state
            .reserved_request_ids
            .contains(&binding.connector_request_id)
            || state.bindings.contains_key(&operation_id)
        {
            return Err(DaemonError::AgentCapabilityBindingMismatch);
        }
        state
            .reserved_request_ids
            .remove(&binding.connector_request_id);
        state.bindings.insert(operation_id, binding);
        Ok(())
    }

    pub(super) fn reserve_request(
        &self,
        connector_request_id: &AgentCapabilityRequestId,
    ) -> Result<(), DaemonError> {
        let mut state = self
            .capability_state
            .lock()
            .map_err(|_| DaemonError::AgentCapabilityStatePoisoned)?;
        if state.reserved_request_ids.contains(connector_request_id) {
            return Err(DaemonError::AgentCapabilityBindingMismatch);
        }
        if let Some(operation_id) = state.bindings.iter().find_map(|(operation_id, binding)| {
            (binding.connector_request_id == *connector_request_id).then_some(*operation_id)
        }) {
            let Some(position) = state
                .completed_bindings
                .iter()
                .position(|completed| *completed == operation_id)
            else {
                return Err(DaemonError::AgentCapabilityBindingMismatch);
            };
            state.completed_bindings.remove(position);
            state.bindings.remove(&operation_id);
        }
        while state.bindings.len() + state.reserved_request_ids.len()
            >= MAX_AGENT_PENDING_OPERATIONS
        {
            let Some(completed) = state.completed_bindings.pop_front() else {
                return Err(DaemonError::AgentCapabilityBindingMismatch);
            };
            state.bindings.remove(&completed);
        }
        state
            .reserved_request_ids
            .insert(connector_request_id.clone());
        Ok(())
    }

    pub(super) fn release_request(&self, connector_request_id: &AgentCapabilityRequestId) {
        if let Ok(mut state) = self.capability_state.lock() {
            state.reserved_request_ids.remove(connector_request_id);
        }
    }

    pub(super) fn operation_binding(
        &self,
        operation_id: OperationId,
    ) -> Result<Option<AgentCapabilityBinding>, DaemonError> {
        Ok(self
            .capability_state
            .lock()
            .map_err(|_| DaemonError::AgentCapabilityStatePoisoned)?
            .bindings
            .get(&operation_id)
            .cloned())
    }

    pub(super) fn mark_operation_terminal(
        &self,
        operation_id: OperationId,
    ) -> Result<(), DaemonError> {
        let mut state = self
            .capability_state
            .lock()
            .map_err(|_| DaemonError::AgentCapabilityStatePoisoned)?;
        if state.bindings.contains_key(&operation_id)
            && !state.completed_bindings.contains(&operation_id)
        {
            state.completed_bindings.push_back(operation_id);
        }
        Ok(())
    }

    pub(super) fn revoke(&self, reason: CapabilityRevocationReason) {
        if self.revoked.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(mut connections) = self.connections.lock() {
            for (_, stream) in connections.drain() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        if let Ok(mut state) = self.capability_state.lock() {
            state.bindings.clear();
            state.reserved_request_ids.clear();
            state.completed_bindings.clear();
        }
        let callback = self
            .on_revoke
            .lock()
            .ok()
            .and_then(|mut callback| callback.take());
        if let Some(callback) = callback {
            callback(reason);
        }
    }
}

pub(super) struct CapabilityConnectionGuard {
    control: Arc<CapabilityControl>,
    connection_id: u64,
}

impl Drop for CapabilityConnectionGuard {
    fn drop(&mut self) {
        if let Ok(mut connections) = self.control.connections.lock() {
            connections.remove(&self.connection_id);
        }
    }
}

fn lock_io<T>(mutex: &Mutex<T>) -> io::Result<std::sync::MutexGuard<'_, T>> {
    mutex
        .lock()
        .map_err(|_| io::Error::other("capability connection registry is poisoned"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_bindings_are_evicted_before_capacity_blocks_new_work() {
        let control = CapabilityControl::desktop();
        let mut first_operation = None;
        for value in 0..MAX_AGENT_PENDING_OPERATIONS as u64 {
            let request_id = AgentCapabilityRequestId::Unsigned(value);
            let operation_id = OperationId::new();
            first_operation.get_or_insert(operation_id);
            control.reserve_request(&request_id).unwrap();
            control
                .bind_operation(operation_id, binding(request_id))
                .unwrap();
            control.mark_operation_terminal(operation_id).unwrap();
        }

        let next_request_id = AgentCapabilityRequestId::Unsigned(999);
        let next_operation = OperationId::new();
        control.reserve_request(&next_request_id).unwrap();
        control
            .bind_operation(next_operation, binding(next_request_id))
            .unwrap();

        let state = control.capability_state.lock().unwrap();
        assert_eq!(state.bindings.len(), MAX_AGENT_PENDING_OPERATIONS);
        assert!(!state.bindings.contains_key(&first_operation.unwrap()));
        assert!(state.bindings.contains_key(&next_operation));
    }

    #[test]
    fn a_connector_request_id_can_be_reused_after_its_result_is_terminal() {
        let control = CapabilityControl::desktop();
        let request_id = AgentCapabilityRequestId::Unsigned(19);
        let first_operation = OperationId::new();
        control.reserve_request(&request_id).unwrap();
        control
            .bind_operation(first_operation, binding(request_id.clone()))
            .unwrap();
        control.mark_operation_terminal(first_operation).unwrap();

        control.reserve_request(&request_id).unwrap();
        let second_operation = OperationId::new();
        control
            .bind_operation(second_operation, binding(request_id))
            .unwrap();

        assert!(
            control
                .operation_binding(first_operation)
                .unwrap()
                .is_none()
        );
        assert!(
            control
                .operation_binding(second_operation)
                .unwrap()
                .is_some()
        );
    }

    fn binding(connector_request_id: AgentCapabilityRequestId) -> AgentCapabilityBinding {
        AgentCapabilityBinding {
            connector_request_id,
            tool_name: "hyper_term.diff.review".into(),
            proposal_digest: "a".repeat(64),
            arguments_digest: "b".repeat(64),
        }
    }
}
