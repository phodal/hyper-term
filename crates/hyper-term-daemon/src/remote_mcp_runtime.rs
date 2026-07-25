use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use hyper_term_core::OperationRecord;
use hyper_term_drivers::{
    ManagedRemoteMcpClient, MaterializedHttpAuthorization, PreparedRemoteMcpServer,
    PreparedRemoteMcpToolCall, RemoteMcpClientError, RemoteMcpPlanError, RemoteMcpServerConfig,
    RemoteMcpToolCallError, RemoteMcpToolExecution, authorize_remote_mcp_server,
    authorize_remote_mcp_tool_call, prepare_remote_mcp_server, prepare_remote_mcp_tool_call,
};
use hyper_term_protocol::{
    OperationAction, OperationCompletion, OperationId, OperationKind, OperationOutcome,
    PermissionDecision, RemoteMcpServerRuntimeReceipt, RiskClass, TaskId,
};
use serde::Serialize;
use serde_json::{Map, Value};
use thiserror::Error;
use tokio::sync::Mutex as AsyncMutex;

use crate::{CredentialBroker, CredentialBrokerError, DaemonError, DaemonState};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
const TOOL_CALL_TIMEOUT: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const CREDENTIAL_LEASE_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RegisteredRemoteMcpServer {
    pub server_id: String,
    pub endpoint: String,
    pub endpoint_identity_digest: String,
    pub oauth_resource: Option<String>,
    pub auth_audience: Option<String>,
    pub requested_scopes: Vec<String>,
    pub credential_provider_id: Option<String>,
}

#[derive(Clone)]
pub struct RemoteMcpRuntimeManager {
    daemon: DaemonState,
    state: Arc<Mutex<ManagerState>>,
    credential_broker: CredentialBroker,
}

struct ManagerState {
    registered: BTreeMap<String, PreparedRemoteMcpServer>,
    pending_connects: HashMap<OperationId, PendingConnect>,
    pending_calls: HashMap<OperationId, PendingCall>,
    clients: HashMap<RuntimeKey, Arc<AsyncMutex<ManagedRemoteMcpClient>>>,
    budgets: HashMap<RuntimeKey, hyper_term_protocol::McpInteractionBudget>,
}

#[derive(Clone)]
struct PendingConnect {
    task_id: TaskId,
    server_id: String,
    prepared: PreparedRemoteMcpServer,
}

#[derive(Clone)]
struct PendingCall {
    task_id: TaskId,
    key: RuntimeKey,
    prepared: PreparedRemoteMcpToolCall,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RuntimeKey {
    task_id: TaskId,
    server_id: String,
}

impl RemoteMcpRuntimeManager {
    pub fn new(
        daemon: DaemonState,
        configs: impl IntoIterator<Item = RemoteMcpServerConfig>,
        credential_broker: CredentialBroker,
    ) -> Result<Self, RemoteMcpRuntimeError> {
        let mut registered = BTreeMap::new();
        for config in configs {
            let prepared = prepare_remote_mcp_server(config)?;
            let server_id = prepared.connect.server_id.clone();
            if registered.insert(server_id.clone(), prepared).is_some() {
                return Err(RemoteMcpRuntimeError::DuplicateServer(server_id));
            }
        }
        Ok(Self {
            daemon,
            state: Arc::new(Mutex::new(ManagerState {
                registered,
                pending_connects: HashMap::new(),
                pending_calls: HashMap::new(),
                clients: HashMap::new(),
                budgets: HashMap::new(),
            })),
            credential_broker,
        })
    }

    pub fn registered_servers(
        &self,
    ) -> Result<Vec<RegisteredRemoteMcpServer>, RemoteMcpRuntimeError> {
        Ok(self
            .lock()?
            .registered
            .values()
            .map(|prepared| RegisteredRemoteMcpServer {
                server_id: prepared.connect.server_id.clone(),
                endpoint: prepared.connect.endpoint.clone(),
                endpoint_identity_digest: prepared.connect.endpoint_identity_digest.to_string(),
                oauth_resource: prepared.connect.oauth_resource.clone(),
                auth_audience: prepared.connect.auth_audience.clone(),
                requested_scopes: prepared.connect.requested_scopes.clone(),
                credential_provider_id: prepared
                    .connect
                    .credential_binding
                    .as_ref()
                    .map(|requirement| requirement.reference.provider_id.clone()),
            })
            .collect())
    }

    pub fn has_pending_connect(
        &self,
        operation_id: OperationId,
    ) -> Result<bool, RemoteMcpRuntimeError> {
        Ok(self.lock()?.pending_connects.contains_key(&operation_id))
    }

    pub fn has_pending_call(
        &self,
        operation_id: OperationId,
    ) -> Result<bool, RemoteMcpRuntimeError> {
        Ok(self.lock()?.pending_calls.contains_key(&operation_id))
    }

    pub fn propose_connect(
        &self,
        task_id: TaskId,
        server_id: &str,
    ) -> Result<OperationRecord, RemoteMcpRuntimeError> {
        let mut state = self.lock()?;
        let key = RuntimeKey {
            task_id,
            server_id: server_id.to_owned(),
        };
        if state.clients.contains_key(&key)
            || state.pending_connects.values().any(|pending| {
                pending.task_id == task_id && pending.server_id.as_str() == server_id
            })
        {
            return Err(RemoteMcpRuntimeError::ServerAlreadyActive);
        }
        let prepared = state
            .registered
            .get(server_id)
            .cloned()
            .ok_or(RemoteMcpRuntimeError::UnknownServer)?;
        let operation = self.daemon.propose_operation(
            task_id,
            OperationKind::RemoteMcpConnect,
            OperationAction::RemoteMcpConnect {
                connect: Box::new(prepared.connect.clone()),
            },
            format!("Connect to reviewed remote MCP server {server_id}"),
            RiskClass::ExternalEffect,
            vec!["mcp.remote.connect".into()],
        )?;
        state.pending_connects.insert(
            operation.operation_id,
            PendingConnect {
                task_id,
                server_id: server_id.to_owned(),
                prepared,
            },
        );
        Ok(operation)
    }

    pub async fn resolve_connect(
        &self,
        task_id: TaskId,
        operation_id: OperationId,
        expected_revision: u64,
        decision: PermissionDecision,
    ) -> Result<Option<RemoteMcpServerRuntimeReceipt>, RemoteMcpRuntimeError> {
        validate_decision(decision)?;
        let pending = self
            .lock()?
            .pending_connects
            .get(&operation_id)
            .filter(|pending| pending.task_id == task_id)
            .cloned()
            .ok_or(RemoteMcpRuntimeError::PendingConnectMissing)?;
        let decided =
            self.daemon
                .decide_permission(task_id, operation_id, expected_revision, decision)?;
        if decision != PermissionDecision::AllowOnce {
            self.lock()?.pending_connects.remove(&operation_id);
            return Ok(None);
        }
        let dispatching = match self
            .daemon
            .begin_operation(task_id, operation_id, decided.revision)
        {
            Ok(dispatching) => dispatching,
            Err(error) => {
                self.lock()?.pending_connects.remove(&operation_id);
                return Err(error.into());
            }
        };
        let result: Result<RemoteMcpServerRuntimeReceipt, RemoteMcpRuntimeError> = async {
            let authorized = authorize_remote_mcp_server(pending.prepared.clone(), &dispatching)?;
            let authorization = if let Some(requirement) = &pending.prepared.connect.credential_binding
            {
                let issued_at_ms = crate::now_ms()?;
                let expires_at_ms = issued_at_ms.saturating_add(
                    u64::try_from(CREDENTIAL_LEASE_TTL.as_millis()).unwrap_or(u64::MAX),
                );
                let credential_broker = self.credential_broker.clone();
                let requirement = requirement.clone();
                tokio::task::spawn_blocking(move || {
                    credential_broker.materialize_http_authorization(
                        operation_id,
                        dispatching.revision,
                        issued_at_ms,
                        expires_at_ms,
                        &requirement,
                    )
                })
                .await
                .map_err(|_| RemoteMcpRuntimeError::CredentialTask)??
            } else {
                MaterializedHttpAuthorization::empty()
            };
            let client = ManagedRemoteMcpClient::connect(
                authorized,
                authorization,
                CONNECT_TIMEOUT,
                DISCOVERY_TIMEOUT,
            )
            .await?;
            let receipt = client.receipt().clone();
            self.daemon.record_remote_mcp_server_runtime(
                task_id,
                operation_id,
                dispatching.revision,
                receipt.clone(),
            )?;
            let key = RuntimeKey {
                task_id,
                server_id: pending.server_id,
            };
            let client = Arc::new(AsyncMutex::new(client));
            match self.lock()?.clients.entry(key.clone()) {
                Entry::Vacant(entry) => {
                    entry.insert(client);
                }
                Entry::Occupied(_) => return Err(RemoteMcpRuntimeError::ServerAlreadyActive),
            }
            self.lock()?
                .budgets
                .insert(key.clone(), receipt.connect.interaction_budget);
            self.daemon.complete_operation(
                task_id,
                operation_id,
                dispatching.revision,
                OperationCompletion {
                    executor: "hyper-term-remote-mcp".into(),
                    succeeded: true,
                    outcome: Some(OperationOutcome::Succeeded),
                    summary: format!(
                        "remote MCP server {} negotiated {} tool(s); remote service remains an opaque trust boundary",
                        receipt.connect.server_id,
                        receipt.tools.len()
                    ),
                    result_digest: Some(receipt.runtime_identity_digest.to_string()),
                },
            )?;
            if !receipt.credential_leases.is_empty() {
                let state = Arc::clone(&self.state);
                tokio::spawn(async move {
                    tokio::time::sleep(CREDENTIAL_LEASE_TTL).await;
                    let client = state
                        .lock()
                        .ok()
                        .and_then(|mut state| {
                            state.budgets.remove(&key);
                            state.clients.remove(&key)
                        });
                    if let Some(client) = client {
                        let _ = client.lock().await.close(CLOSE_TIMEOUT).await;
                    }
                });
            }
            Ok(receipt)
        }
        .await;
        self.lock()?.pending_connects.remove(&operation_id);
        if let Err(error) = &result {
            let _ = self.daemon.complete_operation(
                task_id,
                operation_id,
                dispatching.revision,
                OperationCompletion {
                    executor: "hyper-term-remote-mcp".into(),
                    succeeded: false,
                    outcome: Some(OperationOutcome::UnknownExecution),
                    summary: bounded_summary(&error.to_string()),
                    result_digest: None,
                },
            );
        }
        result.map(Some)
    }

    pub fn propose_tool_call(
        &self,
        task_id: TaskId,
        server_id: &str,
        tool_name: String,
        arguments: Map<String, Value>,
    ) -> Result<OperationRecord, RemoteMcpRuntimeError> {
        let mut state = self.lock()?;
        let key = RuntimeKey {
            task_id,
            server_id: server_id.to_owned(),
        };
        let client = state
            .clients
            .get(&key)
            .cloned()
            .ok_or(RemoteMcpRuntimeError::ServerNotActive)?;
        if state
            .pending_calls
            .values()
            .any(|pending| pending.key == key)
        {
            return Err(RemoteMcpRuntimeError::ServerBusy);
        }
        let runtime = client
            .try_lock()
            .map_err(|_| RemoteMcpRuntimeError::ServerBusy)?;
        let budget = *state
            .budgets
            .get(&key)
            .ok_or(RemoteMcpRuntimeError::BudgetExhausted)?;
        let prepared =
            prepare_remote_mcp_tool_call(runtime.receipt(), tool_name, arguments, budget)?;
        drop(runtime);
        let operation = self.daemon.propose_operation(
            task_id,
            OperationKind::RemoteMcpTool,
            OperationAction::RemoteMcpToolCall {
                call: prepared.call.clone(),
            },
            format!(
                "Invoke reviewed remote MCP tool {} on {server_id}",
                prepared.call.tool_name
            ),
            RiskClass::ExternalEffect,
            vec!["mcp.remote.tool.call".into()],
        )?;
        state.pending_calls.insert(
            operation.operation_id,
            PendingCall {
                task_id,
                key,
                prepared,
            },
        );
        Ok(operation)
    }

    pub async fn resolve_tool_call(
        &self,
        task_id: TaskId,
        operation_id: OperationId,
        expected_revision: u64,
        decision: PermissionDecision,
    ) -> Result<Option<RemoteMcpToolExecution>, RemoteMcpRuntimeError> {
        validate_decision(decision)?;
        let pending = self
            .lock()?
            .pending_calls
            .get(&operation_id)
            .filter(|pending| pending.task_id == task_id)
            .cloned()
            .ok_or(RemoteMcpRuntimeError::PendingCallMissing)?;
        let decided =
            self.daemon
                .decide_permission(task_id, operation_id, expected_revision, decision)?;
        if decision != PermissionDecision::AllowOnce {
            self.lock()?.pending_calls.remove(&operation_id);
            return Ok(None);
        }
        let dispatching = match self
            .daemon
            .begin_operation(task_id, operation_id, decided.revision)
        {
            Ok(dispatching) => dispatching,
            Err(error) => {
                self.lock()?.pending_calls.remove(&operation_id);
                return Err(error.into());
            }
        };
        let result: Result<RemoteMcpToolExecution, RemoteMcpRuntimeError> = async {
            {
                let mut state = self.lock()?;
                let budget = state
                    .budgets
                    .get_mut(&pending.key)
                    .ok_or(RemoteMcpRuntimeError::BudgetExhausted)?;
                if *budget != pending.prepared.call.budget_before
                    || budget.tool_calls_remaining == 0
                    || budget.output_bytes_remaining == 0
                    || budget.wall_time_ms_remaining == 0
                {
                    return Err(RemoteMcpRuntimeError::BudgetExhausted);
                }
                budget.tool_calls_remaining = budget.tool_calls_remaining.saturating_sub(1);
            }
            let client = self
                .lock()?
                .clients
                .get(&pending.key)
                .cloned()
                .ok_or(RemoteMcpRuntimeError::ServerNotActive)?;
            let authorized = authorize_remote_mcp_tool_call(pending.prepared, &dispatching)?;
            let execution = client
                .lock()
                .await
                .call_tool(authorized, TOOL_CALL_TIMEOUT)
                .await?;
            self.daemon.record_remote_mcp_tool_call(
                task_id,
                operation_id,
                dispatching.revision,
                execution.receipt.clone(),
            )?;
            self.lock()?
                .budgets
                .insert(pending.key.clone(), execution.receipt.budget_after);
            let outcome = execution.receipt.outcome;
            self.daemon.complete_operation(
                task_id,
                operation_id,
                dispatching.revision,
                OperationCompletion {
                    executor: "hyper-term-remote-mcp".into(),
                    succeeded: outcome == OperationOutcome::Succeeded,
                    outcome: Some(outcome),
                    summary: format!(
                        "remote MCP tool {} {} without automatic retry",
                        execution.receipt.call.tool_name,
                        if outcome == OperationOutcome::Succeeded {
                            "completed"
                        } else {
                            "returned an error"
                        }
                    ),
                    result_digest: execution
                        .receipt
                        .result_digest
                        .as_ref()
                        .map(ToString::to_string),
                },
            )?;
            Ok(execution)
        }
        .await;
        self.lock()?.pending_calls.remove(&operation_id);
        if let Err(error) = &result {
            let receipt = hyper_term_protocol::RemoteMcpToolCallReceipt {
                schema_version: hyper_term_protocol::REMOTE_MCP_TOOL_CALL_SCHEMA_VERSION,
                call: match &dispatching.action {
                    OperationAction::RemoteMcpToolCall { call } => call.clone(),
                    _ => unreachable!("remote MCP dispatch preserves its action"),
                },
                outcome: OperationOutcome::UnknownExecution,
                result_digest: None,
                content_count: 0,
                has_structured_content: false,
                retries: 0,
                result_bytes: 0,
                budget_after: match &dispatching.action {
                    OperationAction::RemoteMcpToolCall { call } => {
                        let mut budget = call.budget_before;
                        budget.tool_calls_remaining = budget.tool_calls_remaining.saturating_sub(1);
                        budget
                    }
                    _ => unreachable!("remote MCP dispatch preserves its action"),
                },
            };
            let _ = self.daemon.record_remote_mcp_tool_call(
                task_id,
                operation_id,
                dispatching.revision,
                receipt,
            );
            let _ = self.daemon.complete_operation(
                task_id,
                operation_id,
                dispatching.revision,
                OperationCompletion {
                    executor: "hyper-term-remote-mcp".into(),
                    succeeded: false,
                    outcome: Some(OperationOutcome::UnknownExecution),
                    summary: bounded_summary(&error.to_string()),
                    result_digest: None,
                },
            );
        }
        result.map(Some)
    }

    pub async fn active_server_receipts(
        &self,
        task_id: TaskId,
    ) -> Result<Vec<RemoteMcpServerRuntimeReceipt>, RemoteMcpRuntimeError> {
        let clients = self
            .lock()?
            .clients
            .iter()
            .filter(|(key, _)| key.task_id == task_id)
            .map(|(_, client)| Arc::clone(client))
            .collect::<Vec<_>>();
        let mut receipts = Vec::with_capacity(clients.len());
        for client in clients {
            receipts.push(client.lock().await.receipt().clone());
        }
        receipts.sort_by(|left, right| left.connect.server_id.cmp(&right.connect.server_id));
        Ok(receipts)
    }

    pub async fn close_task(&self, task_id: TaskId) {
        let (pending, clients) = if let Ok(mut state) = self.state.lock() {
            let pending = state
                .pending_connects
                .iter()
                .filter(|(_, pending)| pending.task_id == task_id)
                .map(|(operation_id, _)| *operation_id)
                .chain(
                    state
                        .pending_calls
                        .iter()
                        .filter(|(_, pending)| pending.task_id == task_id)
                        .map(|(operation_id, _)| *operation_id),
                )
                .collect::<Vec<_>>();
            state
                .pending_connects
                .retain(|_, pending| pending.task_id != task_id);
            state
                .pending_calls
                .retain(|_, pending| pending.task_id != task_id);
            let keys = state
                .clients
                .keys()
                .filter(|key| key.task_id == task_id)
                .cloned()
                .collect::<Vec<_>>();
            let clients = keys
                .into_iter()
                .filter_map(|key| {
                    state.budgets.remove(&key);
                    state.clients.remove(&key)
                })
                .collect::<Vec<_>>();
            (pending, clients)
        } else {
            (Vec::new(), Vec::new())
        };
        self.cancel_pending(pending);
        close_clients(clients).await;
    }

    pub async fn close_all(&self) {
        let (pending, clients) = if let Ok(mut state) = self.state.lock() {
            let pending = state
                .pending_connects
                .keys()
                .chain(state.pending_calls.keys())
                .copied()
                .collect::<Vec<_>>();
            state.pending_connects.clear();
            state.pending_calls.clear();
            state.budgets.clear();
            let clients = state.clients.drain().map(|(_, client)| client).collect();
            (pending, clients)
        } else {
            (Vec::new(), Vec::new())
        };
        self.cancel_pending(pending);
        close_clients(clients).await;
    }

    fn cancel_pending(&self, operation_ids: Vec<OperationId>) {
        for operation_id in operation_ids {
            let Ok(operation) = self.daemon.operation(operation_id) else {
                continue;
            };
            if operation.state == hyper_term_protocol::OperationState::WaitingHuman {
                let _ = self.daemon.decide_permission(
                    operation.task_id,
                    operation_id,
                    operation.revision,
                    PermissionDecision::Cancelled,
                );
            }
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, ManagerState>, RemoteMcpRuntimeError> {
        self.state.lock().map_err(|_| RemoteMcpRuntimeError::Lock)
    }
}

async fn close_clients(clients: Vec<Arc<AsyncMutex<ManagedRemoteMcpClient>>>) {
    for client in clients {
        let _ = client.lock().await.close(CLOSE_TIMEOUT).await;
    }
}

fn validate_decision(decision: PermissionDecision) -> Result<(), RemoteMcpRuntimeError> {
    if matches!(
        decision,
        PermissionDecision::AllowOnce
            | PermissionDecision::RejectOnce
            | PermissionDecision::Cancelled
    ) {
        Ok(())
    } else {
        Err(RemoteMcpRuntimeError::UnsupportedDecision)
    }
}

fn bounded_summary(message: &str) -> String {
    message.chars().take(512).collect()
}

#[derive(Debug, Error)]
pub enum RemoteMcpRuntimeError {
    #[error("remote MCP server id is not registered")]
    UnknownServer,
    #[error("remote MCP server id is registered more than once: {0}")]
    DuplicateServer(String),
    #[error("remote MCP server is already active or waiting for approval")]
    ServerAlreadyActive,
    #[error("remote MCP server is not active for this task")]
    ServerNotActive,
    #[error("remote MCP server is busy")]
    ServerBusy,
    #[error("remote MCP connection proposal is no longer pending")]
    PendingConnectMissing,
    #[error("remote MCP tool proposal is no longer pending")]
    PendingCallMissing,
    #[error("remote MCP supports only allow-once, reject-once, or cancel decisions")]
    UnsupportedDecision,
    #[error("remote MCP runtime manager lock is poisoned")]
    Lock,
    #[error("remote MCP interaction budget is exhausted")]
    BudgetExhausted,
    #[error("remote MCP plan is invalid: {0}")]
    Plan(#[from] RemoteMcpPlanError),
    #[error("remote MCP client failed: {0}")]
    Client(#[from] RemoteMcpClientError),
    #[error("remote MCP tool call failed: {0}")]
    Tool(#[from] RemoteMcpToolCallError),
    #[error("remote MCP authority update failed: {0}")]
    Daemon(#[from] DaemonError),
    #[error("remote MCP credential materialization failed: {0}")]
    Credential(#[from] CredentialBrokerError),
    #[error("remote MCP credential materialization task failed")]
    CredentialTask,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hyper_term_protocol::{
        BindingLifetime, BindingScope, ContextDigest, CredentialExposure, CredentialRequirement,
        EnvironmentPlanDigest, ExecutionMode, OperationState, ResolvedEnvironmentPlan,
        ResolvedExecutionContext, RuntimeEnvironmentSpec, SecretReference, WorkspaceContextSpec,
    };
    use tempfile::tempdir;

    use crate::{ResolvedSecret, SecretProvider};

    use super::*;

    struct CountingProvider(Arc<AtomicUsize>);

    impl SecretProvider for CountingProvider {
        fn provider_id(&self) -> &str {
            "oauth-fixture"
        }

        fn resolve(
            &self,
            _reference: &SecretReference,
            audience: &str,
        ) -> Result<ResolvedSecret, CredentialBrokerError> {
            if audience != "reviewed-api" {
                return Err(CredentialBrokerError::SecretNotAllowed);
            }
            self.0.fetch_add(1, Ordering::SeqCst);
            ResolvedSecret::new("never-serialized-token".into(), Some("v1".into()))
        }
    }

    fn config() -> RemoteMcpServerConfig {
        let endpoint = "https://example.com/mcp";
        RemoteMcpServerConfig {
            server_id: "reviewed_remote".into(),
            endpoint: endpoint.into(),
            oauth_resource: Some("https://example.com/".into()),
            auth_audience: Some("reviewed-api".into()),
            requested_scopes: vec!["tools.call".into()],
            interaction_budget: hyper_term_protocol::McpInteractionBudget {
                recursion_depth_remaining: 0,
                tool_calls_remaining: 8,
                model_calls_remaining: 0,
                process_count_remaining: 0,
                output_bytes_remaining: 1024 * 1024,
                wall_time_ms_remaining: 60_000,
            },
            execution_context: ResolvedExecutionContext {
                schema_version: hyper_term_protocol::EXECUTION_CONTEXT_SCHEMA_VERSION,
                context_id: "remote:mcp:fixture".into(),
                context_revision: 1,
                mode: ExecutionMode::Hermetic,
                context_digest: ContextDigest::parse("1".repeat(64)).unwrap(),
                workspace: WorkspaceContextSpec {
                    root: PathBuf::from("/tmp"),
                    working_directory: PathBuf::from("/tmp"),
                    runtime_home: PathBuf::from("/tmp"),
                    runtime_temp: PathBuf::from("/tmp"),
                },
                runtime: RuntimeEnvironmentSpec {
                    path: Vec::new(),
                    locale: "C.UTF-8".into(),
                    timezone: "UTC".into(),
                    terminal: "dumb".into(),
                },
                shell: None,
                environment: ResolvedEnvironmentPlan {
                    clear_inherited: true,
                    variables: Default::default(),
                    bindings: Vec::new(),
                    digest: EnvironmentPlanDigest::parse("2".repeat(64)).unwrap(),
                },
                credential_bindings: vec![CredentialRequirement {
                    binding_id: "oauth-token".into(),
                    reference: SecretReference {
                        provider_id: "oauth-fixture".into(),
                        secret_id: "reviewed-server".into(),
                        version: Some("v1".into()),
                    },
                    target_name: "Authorization".into(),
                    audience: "reviewed-api".into(),
                    scope: BindingScope::Server,
                    lifetime: BindingLifetime::Server,
                    exposure: CredentialExposure::HttpHeader {
                        name: "Authorization".into(),
                    },
                }],
                requested_sandbox: None,
            },
        }
    }

    #[tokio::test]
    async fn reviewed_connection_is_separate_and_rejection_never_resolves_oauth() {
        let temp = tempdir().unwrap();
        let daemon = DaemonState::open(temp.path().join("state")).unwrap();
        let task_id = daemon.create_task("remote MCP review".into()).unwrap();
        let resolutions = Arc::new(AtomicUsize::new(0));
        let broker = CredentialBroker::default();
        broker
            .register(Arc::new(CountingProvider(Arc::clone(&resolutions))))
            .unwrap();
        let manager = RemoteMcpRuntimeManager::new(daemon.clone(), [config()], broker).unwrap();
        let registered = manager.registered_servers().unwrap();
        assert_eq!(registered[0].endpoint, "https://example.com/mcp");
        assert_eq!(registered[0].requested_scopes, vec!["tools.call"]);
        assert_eq!(
            registered[0].credential_provider_id.as_deref(),
            Some("oauth-fixture")
        );

        let operation = manager.propose_connect(task_id, "reviewed_remote").unwrap();
        assert_eq!(operation.state, OperationState::WaitingHuman);
        assert_eq!(resolutions.load(Ordering::SeqCst), 0);
        assert!(
            manager
                .resolve_connect(
                    task_id,
                    operation.operation_id,
                    operation.revision,
                    PermissionDecision::RejectOnce,
                )
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(resolutions.load(Ordering::SeqCst), 0);
        assert_eq!(
            daemon.operation(operation.operation_id).unwrap().state,
            OperationState::Cancelled
        );
    }
}
