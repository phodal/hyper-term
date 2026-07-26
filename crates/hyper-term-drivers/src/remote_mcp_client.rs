use std::time::Duration;

use hyper_term_core::OperationRecord;
use hyper_term_protocol::{
    BindingLifetime, BindingScope, CredentialExposure, CredentialLeaseReceipt,
    CredentialRequirement, EXECUTION_CONTEXT_SCHEMA_VERSION, EnforcementBoundary, ExecutionMode,
    LocalMcpToolContractReceipt, McpArgumentsDigest, McpCapabilitiesDigest, McpCatalogDigest,
    McpInteractionBudget, McpRuntimeIdentityDigest, McpToolContractDigest, McpToolResultDigest,
    OperationAction, OperationKind, OperationOutcome, OperationState,
    REMOTE_MCP_CONNECT_SCHEMA_VERSION, REMOTE_MCP_TOOL_CALL_SCHEMA_VERSION, RemoteMcpServerConnect,
    RemoteMcpServerRuntimeReceipt, RemoteMcpToolCall, RemoteMcpToolCallReceipt,
    ResolvedExecutionContext,
};
use reqwest::Url;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{RoleClient, ServiceExt};
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use thiserror::Error;

const MAX_SERVER_ID_BYTES: usize = 64;
const MAX_ENDPOINT_BYTES: usize = 2048;
const MAX_SCOPES: usize = 32;
const MAX_SCOPE_BYTES: usize = 128;
const MAX_TOOLS: usize = 256;
const MAX_SCHEMA_BYTES: usize = 1024 * 1024;
const MAX_ARGUMENT_BYTES: usize = 1024 * 1024;
const MAX_RESULT_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub struct RemoteMcpServerConfig {
    pub server_id: String,
    pub endpoint: String,
    pub oauth_resource: Option<String>,
    pub auth_audience: Option<String>,
    pub requested_scopes: Vec<String>,
    pub interaction_budget: McpInteractionBudget,
    pub execution_context: ResolvedExecutionContext,
}

#[derive(Clone)]
pub struct PreparedRemoteMcpServer {
    pub connect: RemoteMcpServerConnect,
}

#[derive(Clone)]
pub struct PreparedRemoteMcpToolCall {
    pub call: RemoteMcpToolCall,
    arguments: Map<String, Value>,
}

pub struct AuthorizedRemoteMcpServer {
    prepared: PreparedRemoteMcpServer,
}

pub struct AuthorizedRemoteMcpToolCall {
    prepared: PreparedRemoteMcpToolCall,
}

/// Opaque late-bound bearer credential. It intentionally implements neither
/// `Debug` nor `Serialize`, and overwrites the broker-owned buffer on drop.
pub struct MaterializedHttpAuthorization {
    bearer_token: Option<String>,
    receipts: Vec<CredentialLeaseReceipt>,
}

impl MaterializedHttpAuthorization {
    pub fn new(
        bearer_token: String,
        receipt: CredentialLeaseReceipt,
    ) -> Result<Self, RemoteMcpPlanError> {
        if bearer_token.is_empty()
            || bearer_token.len() > 64 * 1024
            || bearer_token.contains(['\r', '\n', '\0'])
            || !matches!(
                &receipt.exposure,
                CredentialExposure::HttpHeader { name }
                    if name.eq_ignore_ascii_case("authorization")
            )
        {
            return Err(RemoteMcpPlanError::InvalidMaterializedCredential);
        }
        Ok(Self {
            bearer_token: Some(bearer_token),
            receipts: vec![receipt],
        })
    }

    pub fn empty() -> Self {
        Self {
            bearer_token: None,
            receipts: Vec::new(),
        }
    }

    pub fn credential_receipts(&self) -> &[CredentialLeaseReceipt] {
        &self.receipts
    }
}

impl Drop for MaterializedHttpAuthorization {
    fn drop(&mut self) {
        if let Some(token) = &mut self.bearer_token {
            unsafe { token.as_bytes_mut().fill(0) };
        }
    }
}

pub struct ManagedRemoteMcpClient {
    service: RunningService<RoleClient, ()>,
    receipt: RemoteMcpServerRuntimeReceipt,
}

pub struct RemoteMcpToolExecution {
    pub result: CallToolResult,
    pub receipt: RemoteMcpToolCallReceipt,
}

pub fn prepare_remote_mcp_server(
    mut config: RemoteMcpServerConfig,
) -> Result<PreparedRemoteMcpServer, RemoteMcpPlanError> {
    validate_server_id(&config.server_id)?;
    if config.execution_context.schema_version != EXECUTION_CONTEXT_SCHEMA_VERSION
        || config.execution_context.mode == ExecutionMode::User
        || !config.execution_context.environment.clear_inherited
    {
        return Err(RemoteMcpPlanError::UnsafeExecutionContext);
    }
    let endpoint = canonical_https_endpoint(&config.endpoint)?;
    validate_optional_url(config.oauth_resource.as_deref())?;
    validate_optional_text(config.auth_audience.as_deref(), 512)?;
    config.requested_scopes.sort();
    config.requested_scopes.dedup();
    if config.requested_scopes.len() > MAX_SCOPES
        || config.requested_scopes.iter().any(|scope| {
            scope.is_empty()
                || scope.len() > MAX_SCOPE_BYTES
                || scope.chars().any(char::is_whitespace)
        })
    {
        return Err(RemoteMcpPlanError::InvalidScopes);
    }
    let credential_binding = match config.execution_context.credential_bindings.as_slice() {
        [] => None,
        [binding]
            if binding.target_name.eq_ignore_ascii_case("authorization")
                && config.auth_audience.as_deref() == Some(binding.audience.as_str())
                && binding.scope == BindingScope::Server
                && binding.lifetime == BindingLifetime::Server
                && matches!(
                    &binding.exposure,
                    CredentialExposure::HttpHeader { name }
                        if name.eq_ignore_ascii_case("authorization")
                ) =>
        {
            Some(binding.clone())
        }
        _ => return Err(RemoteMcpPlanError::InvalidCredentialBinding),
    };
    if credential_binding.is_some() != config.auth_audience.is_some() {
        return Err(RemoteMcpPlanError::InvalidCredentialBinding);
    }
    validate_interaction_budget(config.interaction_budget)?;
    let identity = RemoteEndpointIdentityInput {
        schema_version: REMOTE_MCP_CONNECT_SCHEMA_VERSION,
        server_id: &config.server_id,
        endpoint: &endpoint,
        context_digest: config.execution_context.context_digest.as_str(),
        oauth_resource: config.oauth_resource.as_deref(),
        auth_audience: config.auth_audience.as_deref(),
        requested_scopes: &config.requested_scopes,
        credential_binding: credential_binding.as_ref(),
        interaction_budget: config.interaction_budget,
    };
    let endpoint_identity_digest = McpRuntimeIdentityDigest::parse(sha256_json(&identity)?)
        .map_err(|error| RemoteMcpPlanError::Digest(error.to_string()))?;
    Ok(PreparedRemoteMcpServer {
        connect: RemoteMcpServerConnect {
            schema_version: REMOTE_MCP_CONNECT_SCHEMA_VERSION,
            server_id: config.server_id,
            endpoint,
            endpoint_identity_digest,
            context_digest: config.execution_context.context_digest,
            oauth_resource: config.oauth_resource,
            auth_audience: config.auth_audience,
            requested_scopes: config.requested_scopes,
            credential_binding,
            interaction_budget: config.interaction_budget,
        },
    })
}

pub fn authorize_remote_mcp_server(
    prepared: PreparedRemoteMcpServer,
    operation: &OperationRecord,
) -> Result<AuthorizedRemoteMcpServer, RemoteMcpPlanError> {
    if operation.kind != OperationKind::RemoteMcpConnect
        || operation.state != OperationState::Dispatching
        || operation.revision == 0
        || !matches!(
            &operation.action,
            OperationAction::RemoteMcpConnect { connect } if connect.as_ref() == &prepared.connect
        )
    {
        return Err(RemoteMcpPlanError::ConnectNotAuthorized);
    }
    validate_prepared_remote_server(&prepared)?;
    Ok(AuthorizedRemoteMcpServer { prepared })
}

pub fn prepare_remote_mcp_tool_call(
    runtime: &RemoteMcpServerRuntimeReceipt,
    tool_name: String,
    arguments: Map<String, Value>,
    budget_before: McpInteractionBudget,
) -> Result<PreparedRemoteMcpToolCall, RemoteMcpToolCallError> {
    validate_interaction_budget(budget_before)
        .map_err(|_| RemoteMcpToolCallError::BudgetExhausted)?;
    let contract = runtime
        .tools
        .iter()
        .find(|tool| tool.name == tool_name)
        .ok_or(RemoteMcpToolCallError::UnknownTool)?;
    let encoded = serde_json::to_vec(&arguments)?;
    if encoded.len() > MAX_ARGUMENT_BYTES {
        return Err(RemoteMcpToolCallError::ArgumentsTooLarge);
    }
    let arguments_digest = McpArgumentsDigest::parse(hex_sha256(&encoded))
        .map_err(|error| RemoteMcpToolCallError::Digest(error.to_string()))?;
    Ok(PreparedRemoteMcpToolCall {
        call: RemoteMcpToolCall {
            schema_version: REMOTE_MCP_TOOL_CALL_SCHEMA_VERSION,
            server_id: runtime.connect.server_id.clone(),
            endpoint_identity_digest: runtime.connect.endpoint_identity_digest.clone(),
            runtime_identity_digest: runtime.runtime_identity_digest.clone(),
            catalog_digest: runtime.catalog_digest.clone(),
            tool_name,
            tool_contract_digest: contract.contract_digest.clone(),
            arguments_digest,
            budget_before,
        },
        arguments,
    })
}

pub fn authorize_remote_mcp_tool_call(
    prepared: PreparedRemoteMcpToolCall,
    operation: &OperationRecord,
) -> Result<AuthorizedRemoteMcpToolCall, RemoteMcpToolCallError> {
    if operation.kind != OperationKind::RemoteMcpTool
        || operation.state != OperationState::Dispatching
        || operation.revision == 0
        || !matches!(
            &operation.action,
            OperationAction::RemoteMcpToolCall { call } if call == &prepared.call
        )
    {
        return Err(RemoteMcpToolCallError::CallNotAuthorized);
    }
    Ok(AuthorizedRemoteMcpToolCall { prepared })
}

impl ManagedRemoteMcpClient {
    pub async fn connect(
        authorized: AuthorizedRemoteMcpServer,
        authorization: MaterializedHttpAuthorization,
        connect_timeout: Duration,
        discovery_timeout: Duration,
    ) -> Result<Self, RemoteMcpClientError> {
        if connect_timeout.is_zero() || discovery_timeout.is_zero() {
            return Err(RemoteMcpClientError::InvalidBudget);
        }
        let expected_credential = authorized.prepared.connect.credential_binding.is_some();
        if expected_credential != authorization.bearer_token.is_some()
            || expected_credential != (authorization.receipts.len() == 1)
        {
            return Err(RemoteMcpClientError::CredentialMismatch);
        }
        let http = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(RemoteMcpClientError::HttpClient)?;
        Self::connect_with_http_client(
            authorized,
            authorization,
            http,
            connect_timeout,
            discovery_timeout,
        )
        .await
    }

    async fn connect_with_http_client(
        authorized: AuthorizedRemoteMcpServer,
        mut authorization: MaterializedHttpAuthorization,
        http: reqwest::Client,
        connect_timeout: Duration,
        discovery_timeout: Duration,
    ) -> Result<Self, RemoteMcpClientError> {
        if connect_timeout.is_zero() || discovery_timeout.is_zero() {
            return Err(RemoteMcpClientError::InvalidBudget);
        }
        let expected_credential = authorized.prepared.connect.credential_binding.is_some();
        if expected_credential != authorization.bearer_token.is_some()
            || expected_credential != (authorization.receipts.len() == 1)
        {
            return Err(RemoteMcpClientError::CredentialMismatch);
        }
        let mut transport_config = StreamableHttpClientTransportConfig::with_uri(
            authorized.prepared.connect.endpoint.clone(),
        )
        .reinit_on_expired_session(false);
        transport_config.allow_stateless = false;
        transport_config.auth_header = authorization.bearer_token.take();
        let transport = StreamableHttpClientTransport::with_client(http, transport_config);
        let service = match tokio::time::timeout(connect_timeout, ().serve(transport)).await {
            Ok(Ok(service)) => service,
            Ok(Err(error)) => return Err(RemoteMcpClientError::Initialize(error.to_string())),
            Err(_) => return Err(RemoteMcpClientError::ConnectTimeout),
        };
        let tools = match tokio::time::timeout(discovery_timeout, service.list_all_tools()).await {
            Ok(Ok(tools)) => tools,
            Ok(Err(error)) => return Err(RemoteMcpClientError::Discovery(error.to_string())),
            Err(_) => return Err(RemoteMcpClientError::DiscoveryTimeout),
        };
        let server = service
            .peer_info()
            .ok_or(RemoteMcpClientError::MissingServerInfo)?;
        let receipt = build_runtime_receipt(
            authorized.prepared.connect,
            server.as_ref(),
            tools,
            std::mem::take(&mut authorization.receipts),
        )?;
        Ok(Self { service, receipt })
    }

    pub fn receipt(&self) -> &RemoteMcpServerRuntimeReceipt {
        &self.receipt
    }

    pub async fn call_tool(
        &self,
        authorized: AuthorizedRemoteMcpToolCall,
        timeout: Duration,
    ) -> Result<RemoteMcpToolExecution, RemoteMcpToolCallError> {
        let call = &authorized.prepared.call;
        if timeout.is_zero()
            || call.server_id != self.receipt.connect.server_id
            || call.endpoint_identity_digest != self.receipt.connect.endpoint_identity_digest
            || call.runtime_identity_digest != self.receipt.runtime_identity_digest
            || call.catalog_digest != self.receipt.catalog_digest
            || !self.receipt.tools.iter().any(|tool| {
                tool.name == call.tool_name && tool.contract_digest == call.tool_contract_digest
            })
        {
            return Err(RemoteMcpToolCallError::RuntimeIdentityMismatch);
        }
        let request = CallToolRequestParams::new(call.tool_name.clone())
            .with_arguments(authorized.prepared.arguments);
        let started = std::time::Instant::now();
        let call_timeout = timeout.min(Duration::from_millis(
            call.budget_before.wall_time_ms_remaining,
        ));
        let result = match tokio::time::timeout(call_timeout, self.service.call_tool(request)).await
        {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                return Err(RemoteMcpToolCallError::UnknownExecution(error.to_string()));
            }
            Err(_) => {
                return Err(RemoteMcpToolCallError::UnknownExecution(
                    "remote MCP call timed out".into(),
                ));
            }
        };
        let encoded = serde_json::to_vec(&result)?;
        let result_bytes = u64::try_from(encoded.len()).unwrap_or(u64::MAX);
        if encoded.len() > MAX_RESULT_BYTES
            || result_bytes > call.budget_before.output_bytes_remaining
        {
            return Err(RemoteMcpToolCallError::ResultTooLarge);
        }
        let content_count = u16::try_from(result.content.len())
            .map_err(|_| RemoteMcpToolCallError::ResultTooLarge)?;
        let result_digest = McpToolResultDigest::parse(hex_sha256(&encoded))
            .map_err(|error| RemoteMcpToolCallError::Digest(error.to_string()))?;
        let outcome = if result.is_error == Some(true) {
            OperationOutcome::Failed
        } else {
            OperationOutcome::Succeeded
        };
        let receipt = RemoteMcpToolCallReceipt {
            schema_version: REMOTE_MCP_TOOL_CALL_SCHEMA_VERSION,
            call: call.clone(),
            outcome,
            result_digest: Some(result_digest),
            content_count,
            has_structured_content: result.structured_content.is_some(),
            retries: 0,
            result_bytes,
            budget_after: McpInteractionBudget {
                recursion_depth_remaining: call.budget_before.recursion_depth_remaining,
                tool_calls_remaining: call.budget_before.tool_calls_remaining.saturating_sub(1),
                model_calls_remaining: call.budget_before.model_calls_remaining,
                process_count_remaining: call.budget_before.process_count_remaining,
                output_bytes_remaining: call
                    .budget_before
                    .output_bytes_remaining
                    .saturating_sub(result_bytes),
                wall_time_ms_remaining: call.budget_before.wall_time_ms_remaining.saturating_sub(
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                ),
            },
        };
        Ok(RemoteMcpToolExecution { result, receipt })
    }

    pub async fn close(&mut self, timeout: Duration) -> Result<(), RemoteMcpClientError> {
        let closed = self
            .service
            .close_with_timeout(timeout)
            .await
            .map_err(|error| RemoteMcpClientError::Close(error.to_string()))?;
        if closed.is_none() {
            return Err(RemoteMcpClientError::CloseTimeout);
        }
        Ok(())
    }
}

pub fn validate_remote_mcp_runtime_receipt(
    receipt: &RemoteMcpServerRuntimeReceipt,
) -> Result<(), RemoteMcpPlanError> {
    validate_prepared_remote_server(&PreparedRemoteMcpServer {
        connect: receipt.connect.clone(),
    })?;
    if receipt.schema_version != REMOTE_MCP_CONNECT_SCHEMA_VERSION
        || receipt.server_name.is_empty()
        || receipt.server_name.len() > 256
        || receipt.server_version.is_empty()
        || receipt.server_version.len() > 128
        || receipt.negotiated_protocol_version.is_empty()
        || receipt.negotiated_protocol_version.len() > 128
        || receipt.tools.len() > MAX_TOOLS
        || receipt.redirects_followed != 0
        || receipt.transparent_retries != 0
        || validate_interaction_budget(receipt.connect.interaction_budget).is_err()
        || receipt.credential_leases.len()
            != usize::from(receipt.connect.credential_binding.is_some())
        || receipt.enforcement_boundary
            != (EnforcementBoundary::RemoteService {
                endpoint_identity: receipt.connect.endpoint_identity_digest.to_string(),
                oauth_resource: receipt.connect.oauth_resource.clone(),
                auth_audience: receipt.connect.auth_audience.clone(),
            })
    {
        return Err(RemoteMcpPlanError::InvalidRuntimeReceipt);
    }
    let mut previous_name = None;
    for tool in &receipt.tools {
        if tool.name.is_empty()
            || tool.name.len() > 256
            || previous_name.is_some_and(|name: &str| name >= tool.name.as_str())
        {
            return Err(RemoteMcpPlanError::InvalidRuntimeReceipt);
        }
        let expected = McpToolContractDigest::parse(sha256_json(&ToolIdentityInput {
            endpoint_identity: receipt.connect.endpoint_identity_digest.as_str(),
            name: &tool.name,
            input_schema_sha256: &tool.input_schema_sha256,
            output_schema_sha256: tool.output_schema_sha256.as_deref(),
        })?)
        .map_err(|error| RemoteMcpPlanError::Digest(error.to_string()))?;
        if expected != tool.contract_digest {
            return Err(RemoteMcpPlanError::InvalidRuntimeReceipt);
        }
        previous_name = Some(tool.name.as_str());
    }
    let catalog = McpCatalogDigest::parse(bounded_plan_sha256(&receipt.tools, MAX_SCHEMA_BYTES)?)
        .map_err(|error| RemoteMcpPlanError::Digest(error.to_string()))?;
    let runtime = McpRuntimeIdentityDigest::parse(sha256_json(&NegotiatedRemoteRuntimeInput {
        endpoint_identity: receipt.connect.endpoint_identity_digest.as_str(),
        negotiated_protocol_version: &receipt.negotiated_protocol_version,
        server_name: &receipt.server_name,
        server_version: &receipt.server_version,
        capabilities_digest: receipt.capabilities_digest.as_str(),
        catalog_digest: receipt.catalog_digest.as_str(),
        credential_leases: &receipt.credential_leases,
    })?)
    .map_err(|error| RemoteMcpPlanError::Digest(error.to_string()))?;
    if catalog != receipt.catalog_digest || runtime != receipt.runtime_identity_digest {
        return Err(RemoteMcpPlanError::InvalidRuntimeReceipt);
    }
    Ok(())
}

pub fn validate_remote_mcp_tool_call_receipt(
    receipt: &RemoteMcpToolCallReceipt,
) -> Result<(), RemoteMcpPlanError> {
    if receipt.schema_version != REMOTE_MCP_TOOL_CALL_SCHEMA_VERSION
        || receipt.call.schema_version != REMOTE_MCP_TOOL_CALL_SCHEMA_VERSION
        || receipt.call.server_id.is_empty()
        || receipt.call.server_id.len() > 64
        || receipt.call.tool_name.is_empty()
        || receipt.call.tool_name.len() > 256
        || receipt.retries != 0
        || receipt.result_bytes > receipt.call.budget_before.output_bytes_remaining
        || receipt.budget_after.tool_calls_remaining
            != receipt
                .call
                .budget_before
                .tool_calls_remaining
                .saturating_sub(1)
        || receipt.budget_after.output_bytes_remaining
            != receipt
                .call
                .budget_before
                .output_bytes_remaining
                .saturating_sub(receipt.result_bytes)
        || (receipt.outcome == OperationOutcome::UnknownExecution
            && (receipt.result_digest.is_some()
                || receipt.content_count != 0
                || receipt.has_structured_content))
        || (receipt.outcome != OperationOutcome::UnknownExecution
            && receipt.result_digest.is_none())
    {
        return Err(RemoteMcpPlanError::InvalidToolReceipt);
    }
    Ok(())
}

fn validate_prepared_remote_server(
    prepared: &PreparedRemoteMcpServer,
) -> Result<(), RemoteMcpPlanError> {
    let connect = &prepared.connect;
    let endpoint = canonical_https_endpoint(&connect.endpoint)?;
    let identity = RemoteEndpointIdentityInput {
        schema_version: connect.schema_version,
        server_id: &connect.server_id,
        endpoint: &endpoint,
        context_digest: connect.context_digest.as_str(),
        oauth_resource: connect.oauth_resource.as_deref(),
        auth_audience: connect.auth_audience.as_deref(),
        requested_scopes: &connect.requested_scopes,
        credential_binding: connect.credential_binding.as_ref(),
        interaction_budget: connect.interaction_budget,
    };
    if connect.schema_version != REMOTE_MCP_CONNECT_SCHEMA_VERSION
        || McpRuntimeIdentityDigest::parse(sha256_json(&identity)?)
            .map_err(|error| RemoteMcpPlanError::Digest(error.to_string()))?
            != connect.endpoint_identity_digest
    {
        return Err(RemoteMcpPlanError::PreparedIdentityChanged);
    }
    Ok(())
}

fn build_runtime_receipt(
    connect: RemoteMcpServerConnect,
    server: &rmcp::model::ServerInfo,
    mut tools: Vec<rmcp::model::Tool>,
    credential_leases: Vec<CredentialLeaseReceipt>,
) -> Result<RemoteMcpServerRuntimeReceipt, RemoteMcpClientError> {
    if server.server_info.name.is_empty()
        || server.server_info.name.len() > 256
        || server.server_info.version.is_empty()
        || server.server_info.version.len() > 128
        || tools.len() > MAX_TOOLS
    {
        return Err(RemoteMcpClientError::InvalidServerIdentity);
    }
    tools.sort_by(|left, right| left.name.cmp(&right.name));
    let capabilities_digest =
        McpCapabilitiesDigest::parse(bounded_sha256(&server.capabilities, MAX_SCHEMA_BYTES)?)
            .map_err(|error| RemoteMcpClientError::Digest(error.to_string()))?;
    let mut tool_receipts = Vec::with_capacity(tools.len());
    for tool in tools {
        let input_schema_sha256 = bounded_sha256(&tool.input_schema, MAX_SCHEMA_BYTES)?;
        let output_schema_sha256 = tool
            .output_schema
            .as_ref()
            .map(|schema| bounded_sha256(schema, MAX_SCHEMA_BYTES))
            .transpose()?;
        let contract_digest = McpToolContractDigest::parse(sha256_json(&ToolIdentityInput {
            endpoint_identity: connect.endpoint_identity_digest.as_str(),
            name: tool.name.as_ref(),
            input_schema_sha256: &input_schema_sha256,
            output_schema_sha256: output_schema_sha256.as_deref(),
        })?)
        .map_err(|error| RemoteMcpClientError::Digest(error.to_string()))?;
        tool_receipts.push(LocalMcpToolContractReceipt {
            name: tool.name.into_owned(),
            input_schema_sha256,
            output_schema_sha256,
            contract_digest,
        });
    }
    let catalog_digest = McpCatalogDigest::parse(bounded_sha256(&tool_receipts, MAX_SCHEMA_BYTES)?)
        .map_err(|error| RemoteMcpClientError::Digest(error.to_string()))?;
    let negotiated_protocol_version = server.protocol_version.to_string();
    let runtime_identity_digest =
        McpRuntimeIdentityDigest::parse(sha256_json(&NegotiatedRemoteRuntimeInput {
            endpoint_identity: connect.endpoint_identity_digest.as_str(),
            negotiated_protocol_version: &negotiated_protocol_version,
            server_name: &server.server_info.name,
            server_version: &server.server_info.version,
            capabilities_digest: capabilities_digest.as_str(),
            catalog_digest: catalog_digest.as_str(),
            credential_leases: &credential_leases,
        })?)
        .map_err(|error| RemoteMcpClientError::Digest(error.to_string()))?;
    let enforcement_boundary = EnforcementBoundary::RemoteService {
        endpoint_identity: connect.endpoint_identity_digest.to_string(),
        oauth_resource: connect.oauth_resource.clone(),
        auth_audience: connect.auth_audience.clone(),
    };
    Ok(RemoteMcpServerRuntimeReceipt {
        schema_version: REMOTE_MCP_CONNECT_SCHEMA_VERSION,
        connect,
        negotiated_protocol_version,
        server_name: server.server_info.name.clone(),
        server_version: server.server_info.version.clone(),
        capabilities_digest,
        catalog_digest,
        runtime_identity_digest,
        tools: tool_receipts,
        enforcement_boundary,
        credential_leases,
        redirects_followed: 0,
        transparent_retries: 0,
    })
}

#[derive(Serialize)]
struct RemoteEndpointIdentityInput<'a> {
    schema_version: u16,
    server_id: &'a str,
    endpoint: &'a str,
    context_digest: &'a str,
    oauth_resource: Option<&'a str>,
    auth_audience: Option<&'a str>,
    requested_scopes: &'a [String],
    credential_binding: Option<&'a CredentialRequirement>,
    interaction_budget: McpInteractionBudget,
}

fn validate_interaction_budget(budget: McpInteractionBudget) -> Result<(), RemoteMcpPlanError> {
    if budget.recursion_depth_remaining != 0
        || budget.model_calls_remaining != 0
        || budget.process_count_remaining != 0
        || budget.tool_calls_remaining == 0
        || budget.tool_calls_remaining > 256
        || budget.output_bytes_remaining == 0
        || budget.output_bytes_remaining > MAX_RESULT_BYTES as u64
        || budget.wall_time_ms_remaining == 0
        || budget.wall_time_ms_remaining > 60 * 60 * 1_000
    {
        return Err(RemoteMcpPlanError::InvalidInteractionBudget);
    }
    Ok(())
}

#[derive(Serialize)]
struct ToolIdentityInput<'a> {
    endpoint_identity: &'a str,
    name: &'a str,
    input_schema_sha256: &'a str,
    output_schema_sha256: Option<&'a str>,
}

#[derive(Serialize)]
struct NegotiatedRemoteRuntimeInput<'a> {
    endpoint_identity: &'a str,
    negotiated_protocol_version: &'a str,
    server_name: &'a str,
    server_version: &'a str,
    capabilities_digest: &'a str,
    catalog_digest: &'a str,
    credential_leases: &'a [CredentialLeaseReceipt],
}

fn canonical_https_endpoint(raw: &str) -> Result<String, RemoteMcpPlanError> {
    if raw.is_empty() || raw.len() > MAX_ENDPOINT_BYTES {
        return Err(RemoteMcpPlanError::InvalidEndpoint);
    }
    let mut url = Url::parse(raw).map_err(|_| RemoteMcpPlanError::InvalidEndpoint)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(RemoteMcpPlanError::InvalidEndpoint);
    }
    if url.port() == Some(443) {
        url.set_port(None)
            .map_err(|_| RemoteMcpPlanError::InvalidEndpoint)?;
    }
    Ok(url.to_string())
}

fn validate_optional_url(value: Option<&str>) -> Result<(), RemoteMcpPlanError> {
    if let Some(value) = value {
        let url = Url::parse(value).map_err(|_| RemoteMcpPlanError::InvalidOauthResource)?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(RemoteMcpPlanError::InvalidOauthResource);
        }
    }
    Ok(())
}

fn validate_optional_text(value: Option<&str>, maximum: usize) -> Result<(), RemoteMcpPlanError> {
    if value.is_some_and(|value| {
        value.is_empty() || value.len() > maximum || value.chars().any(char::is_control)
    }) {
        return Err(RemoteMcpPlanError::InvalidAudience);
    }
    Ok(())
}

fn validate_server_id(server_id: &str) -> Result<(), RemoteMcpPlanError> {
    if server_id.is_empty()
        || server_id.len() > MAX_SERVER_ID_BYTES
        || !server_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(RemoteMcpPlanError::InvalidServerId);
    }
    Ok(())
}

fn bounded_sha256(value: &impl Serialize, maximum: usize) -> Result<String, RemoteMcpClientError> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > maximum {
        return Err(RemoteMcpClientError::CatalogTooLarge);
    }
    Ok(hex_sha256(&bytes))
}

fn bounded_plan_sha256(
    value: &impl Serialize,
    maximum: usize,
) -> Result<String, RemoteMcpPlanError> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > maximum {
        return Err(RemoteMcpPlanError::InvalidRuntimeReceipt);
    }
    Ok(hex_sha256(&bytes))
}

fn sha256_json(value: &impl Serialize) -> Result<String, RemoteMcpPlanError> {
    Ok(hex_sha256(&serde_json::to_vec(value)?))
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Debug, Error)]
pub enum RemoteMcpPlanError {
    #[error("remote MCP server id is invalid")]
    InvalidServerId,
    #[error(
        "remote MCP endpoint must be a canonical HTTPS URL without credentials, query, or fragment"
    )]
    InvalidEndpoint,
    #[error("remote MCP OAuth resource is invalid")]
    InvalidOauthResource,
    #[error("remote MCP authorization audience is invalid")]
    InvalidAudience,
    #[error("remote MCP requested scopes are invalid or unbounded")]
    InvalidScopes,
    #[error(
        "remote MCP requires at most one server-lifetime Authorization header binding to the reviewed audience"
    )]
    InvalidCredentialBinding,
    #[error("remote MCP execution context is unsafe")]
    UnsafeExecutionContext,
    #[error("remote MCP prepared endpoint identity changed")]
    PreparedIdentityChanged,
    #[error("remote MCP connection was not authorized for the dispatching operation")]
    ConnectNotAuthorized,
    #[error("materialized HTTP credential is invalid")]
    InvalidMaterializedCredential,
    #[error("remote MCP runtime receipt is invalid")]
    InvalidRuntimeReceipt,
    #[error("remote MCP tool receipt is invalid")]
    InvalidToolReceipt,
    #[error("remote MCP interaction budget is invalid or exhausted")]
    InvalidInteractionBudget,
    #[error("remote MCP digest is invalid: {0}")]
    Digest(String),
    #[error("remote MCP JSON encoding failed: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Error)]
pub enum RemoteMcpClientError {
    #[error("remote MCP request budget is invalid")]
    InvalidBudget,
    #[error("remote MCP credential does not match the reviewed endpoint")]
    CredentialMismatch,
    #[error("remote MCP HTTP client construction failed: {0}")]
    HttpClient(#[source] reqwest::Error),
    #[error("remote MCP initialize failed: {0}")]
    Initialize(String),
    #[error("remote MCP connection timed out")]
    ConnectTimeout,
    #[error("remote MCP discovery failed: {0}")]
    Discovery(String),
    #[error("remote MCP discovery timed out")]
    DiscoveryTimeout,
    #[error("remote MCP server info is missing")]
    MissingServerInfo,
    #[error("remote MCP server identity is invalid")]
    InvalidServerIdentity,
    #[error("remote MCP catalog exceeds its byte bound")]
    CatalogTooLarge,
    #[error("remote MCP close failed: {0}")]
    Close(String),
    #[error("remote MCP close timed out")]
    CloseTimeout,
    #[error("remote MCP digest is invalid: {0}")]
    Digest(String),
    #[error("remote MCP JSON encoding failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("remote MCP plan is invalid: {0}")]
    Plan(#[from] RemoteMcpPlanError),
}

#[derive(Debug, Error)]
pub enum RemoteMcpToolCallError {
    #[error("remote MCP tool is not in the reviewed catalog")]
    UnknownTool,
    #[error("remote MCP tool arguments exceed the byte bound")]
    ArgumentsTooLarge,
    #[error("remote MCP tool call was not authorized")]
    CallNotAuthorized,
    #[error("remote MCP runtime identity no longer matches")]
    RuntimeIdentityMismatch,
    #[error("remote MCP interaction budget is exhausted")]
    BudgetExhausted,
    #[error("remote MCP result exceeds the byte bound")]
    ResultTooLarge,
    #[error("remote MCP effect may have executed: {0}")]
    UnknownExecution(String),
    #[error("remote MCP digest is invalid: {0}")]
    Digest(String),
    #[error("remote MCP JSON encoding failed: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
    use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
    use axum::response::Response;
    use axum::routing::post;
    use hyper_term_protocol::{
        BindingLifetime, BindingScope, ContextDigest, CredentialExposure, CredentialLeaseReceipt,
        CredentialRequirement, EnvironmentPlanDigest, ExecutionMode, OperationAction, OperationId,
        OperationKind, OperationState, PermissionDecision, ResolvedEnvironmentPlan, RiskClass,
        RuntimeEnvironmentSpec, SecretReference, TaskId, WorkspaceContextSpec,
    };
    use rcgen::{CertifiedKey, generate_simple_self_signed};

    use super::*;

    fn budget() -> McpInteractionBudget {
        McpInteractionBudget {
            recursion_depth_remaining: 0,
            tool_calls_remaining: 8,
            model_calls_remaining: 0,
            process_count_remaining: 0,
            output_bytes_remaining: 1024 * 1024,
            wall_time_ms_remaining: 60_000,
        }
    }

    fn context(endpoint: &str) -> ResolvedExecutionContext {
        let credential = CredentialRequirement {
            binding_id: "oauth-token".into(),
            reference: SecretReference {
                provider_id: "oauth".into(),
                secret_id: "reviewed-server".into(),
                version: Some("v1".into()),
            },
            target_name: "Authorization".into(),
            audience: endpoint.into(),
            scope: BindingScope::Server,
            lifetime: BindingLifetime::Server,
            exposure: CredentialExposure::HttpHeader {
                name: "Authorization".into(),
            },
        };
        ResolvedExecutionContext {
            schema_version: EXECUTION_CONTEXT_SCHEMA_VERSION,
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
            credential_bindings: vec![credential],
            requested_sandbox: None,
        }
    }

    #[derive(Clone)]
    struct HttpsMcpFixtureState {
        authorized_requests: Arc<AtomicUsize>,
        rejected_requests: Arc<AtomicUsize>,
    }

    async fn https_mcp_fixture(
        State(state): State<HttpsMcpFixtureState>,
        headers: HeaderMap,
        request: Request<Body>,
    ) -> Response {
        if headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            != Some("Bearer reviewed-fixture-token")
        {
            state.rejected_requests.fetch_add(1, Ordering::SeqCst);
            return Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .body(Body::empty())
                .unwrap();
        }
        state.authorized_requests.fetch_add(1, Ordering::SeqCst);
        let bytes = match axum::body::to_bytes(request.into_body(), 1024 * 1024).await {
            Ok(bytes) => bytes,
            Err(_) => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(Body::empty())
                    .unwrap();
            }
        };
        if bytes.is_empty() {
            return Response::builder()
                .status(StatusCode::OK)
                .body(Body::empty())
                .unwrap();
        }
        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(Body::empty())
                    .unwrap();
            }
        };
        let Some(method) = value.get("method").and_then(Value::as_str) else {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body(Body::empty())
                .unwrap();
        };
        if method == "notifications/initialized" {
            return Response::builder()
                .status(StatusCode::ACCEPTED)
                .body(Body::empty())
                .unwrap();
        }
        let id = value.get("id").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => serde_json::json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "https-oauth-fixture", "version": "1.0.0"}
            }),
            "tools/list" => serde_json::json!({
                "tools": [{
                    "name": "fixture.echo",
                    "description": "Echo one reviewed value",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"value": {"type": "string"}},
                        "required": ["value"]
                    }
                }]
            }),
            "tools/call" => serde_json::json!({
                "content": [{"type": "text", "text": "remote gateway result"}],
                "structuredContent": {"text": "remote gateway result"},
                "isError": false
            }),
            _ => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(Body::empty())
                    .unwrap();
            }
        };
        let mut response = Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(&serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result
                }))
                .unwrap(),
            ))
            .unwrap();
        if method == "initialize" {
            response.headers_mut().insert(
                "mcp-session-id",
                HeaderValue::from_static("https-oauth-fixture-session"),
            );
        }
        response
    }

    fn dispatching_connect_operation(connect: RemoteMcpServerConnect) -> OperationRecord {
        OperationRecord {
            task_id: TaskId::new(),
            operation_id: OperationId::new(),
            revision: 4,
            task_contract: None,
            kind: OperationKind::RemoteMcpConnect,
            action: OperationAction::RemoteMcpConnect {
                connect: Box::new(connect),
            },
            summary: "Connect reviewed HTTPS fixture".into(),
            risk: RiskClass::ExternalEffect,
            required_capabilities: vec!["mcp.remote.connect".into()],
            state: OperationState::Dispatching,
            permission_decision: Some(PermissionDecision::AllowOnce),
        }
    }

    fn dispatching_tool_operation(call: RemoteMcpToolCall) -> OperationRecord {
        OperationRecord {
            task_id: TaskId::new(),
            operation_id: OperationId::new(),
            revision: 7,
            task_contract: None,
            kind: OperationKind::RemoteMcpTool,
            action: OperationAction::RemoteMcpToolCall { call },
            summary: "Call reviewed HTTPS fixture".into(),
            risk: RiskClass::ExternalEffect,
            required_capabilities: vec!["mcp.remote.tool.call".into()],
            state: OperationState::Dispatching,
            permission_decision: Some(PermissionDecision::AllowOnce),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reviewed_https_oauth_server_negotiates_and_calls_without_redirects_or_retries() {
        let CertifiedKey { cert, key_pair } =
            generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_pem = cert.pem();
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
            cert_pem.clone().into_bytes(),
            key_pair.serialize_pem().into_bytes(),
        )
        .await
        .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let state = HttpsMcpFixtureState {
            authorized_requests: Arc::new(AtomicUsize::new(0)),
            rejected_requests: Arc::new(AtomicUsize::new(0)),
        };
        let app = Router::new()
            .route("/mcp", post(https_mcp_fixture).delete(https_mcp_fixture))
            .with_state(state.clone());
        let server = tokio::spawn(
            axum_server::from_tcp_rustls(listener, tls)
                .unwrap()
                .serve(app.into_make_service()),
        );
        let endpoint = format!("https://localhost:{}/mcp", address.port());
        let prepared = prepare_remote_mcp_server(RemoteMcpServerConfig {
            server_id: "https_fixture".into(),
            endpoint: endpoint.clone(),
            oauth_resource: Some(format!("https://localhost:{}/", address.port())),
            auth_audience: Some(endpoint.clone()),
            requested_scopes: vec!["tools.call".into()],
            interaction_budget: budget(),
            execution_context: context(&endpoint),
        })
        .unwrap();
        let connect_operation = dispatching_connect_operation(prepared.connect.clone());
        let authorized = authorize_remote_mcp_server(prepared, &connect_operation).unwrap();
        let binding = authorized
            .prepared
            .connect
            .credential_binding
            .clone()
            .unwrap();
        let authorization = MaterializedHttpAuthorization::new(
            "reviewed-fixture-token".into(),
            CredentialLeaseReceipt {
                lease_id: "fixture-lease".into(),
                operation_id: connect_operation.operation_id,
                operation_revision: connect_operation.revision,
                binding_id: binding.binding_id,
                target_name: binding.target_name,
                provider_id: binding.reference.provider_id,
                secret_id: binding.reference.secret_id,
                provider_version: binding.reference.version,
                audience: binding.audience,
                scope: binding.scope,
                lifetime: binding.lifetime,
                exposure: binding.exposure,
                issued_at_ms: 1,
                expires_at_ms: 60_001,
            },
        )
        .unwrap();
        let certificate = reqwest::Certificate::from_pem(cert_pem.as_bytes()).unwrap();
        let http = reqwest::Client::builder()
            .add_root_certificate(certificate)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let mut client = ManagedRemoteMcpClient::connect_with_http_client(
            authorized,
            authorization,
            http,
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(client.receipt().server_name, "https-oauth-fixture");
        assert_eq!(client.receipt().redirects_followed, 0);
        assert_eq!(client.receipt().transparent_retries, 0);
        let prepared_call = prepare_remote_mcp_tool_call(
            client.receipt(),
            "fixture.echo".into(),
            serde_json::Map::from_iter([("value".into(), Value::String("hello".into()))]),
            budget(),
        )
        .unwrap();
        let tool_operation = dispatching_tool_operation(prepared_call.call.clone());
        let authorized_call =
            authorize_remote_mcp_tool_call(prepared_call, &tool_operation).unwrap();
        let execution = client
            .call_tool(authorized_call, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(execution.receipt.outcome, OperationOutcome::Succeeded);
        assert_eq!(
            execution.result.structured_content,
            Some(serde_json::json!({"text": "remote gateway result"}))
        );
        client.close(Duration::from_secs(2)).await.unwrap();
        assert!(state.authorized_requests.load(Ordering::SeqCst) >= 4);
        assert_eq!(state.rejected_requests.load(Ordering::SeqCst), 0);
        server.abort();
    }

    #[test]
    fn endpoint_identity_is_canonical_bounded_and_credential_bound() {
        let endpoint = "https://EXAMPLE.com:443/mcp";
        let mut prepared = prepare_remote_mcp_server(RemoteMcpServerConfig {
            server_id: "reviewed_remote".into(),
            endpoint: endpoint.into(),
            oauth_resource: Some("https://example.com/".into()),
            auth_audience: Some("https://example.com/mcp".into()),
            requested_scopes: vec!["tools.call".into(), "tools.call".into()],
            interaction_budget: budget(),
            execution_context: context("https://example.com/mcp"),
        })
        .unwrap();
        assert_eq!(prepared.connect.endpoint, "https://example.com/mcp");
        assert_eq!(prepared.connect.requested_scopes, vec!["tools.call"]);
        prepared.connect.requested_scopes.push("admin".into());
        assert!(matches!(
            validate_prepared_remote_server(&prepared),
            Err(RemoteMcpPlanError::PreparedIdentityChanged)
        ));
    }

    #[test]
    fn endpoints_fail_closed_on_non_tls_embedded_authority_and_redirect_identity() {
        for endpoint in [
            "http://example.com/mcp",
            "https://token@example.com/mcp",
            "https://example.com/mcp?next=https://evil.test",
            "https://example.com/mcp#fragment",
        ] {
            assert!(matches!(
                prepare_remote_mcp_server(RemoteMcpServerConfig {
                    server_id: "reviewed_remote".into(),
                    endpoint: endpoint.into(),
                    oauth_resource: None,
                    auth_audience: None,
                    requested_scopes: Vec::new(),
                    interaction_budget: budget(),
                    execution_context: ResolvedExecutionContext {
                        credential_bindings: Vec::new(),
                        ..context("https://example.com/mcp")
                    },
                }),
                Err(RemoteMcpPlanError::InvalidEndpoint)
            ));
        }
    }

    #[test]
    fn unsupported_nested_callbacks_and_unbounded_runtime_fail_closed() {
        let mut nested = budget();
        nested.recursion_depth_remaining = 1;
        assert!(matches!(
            prepare_remote_mcp_server(RemoteMcpServerConfig {
                server_id: "reviewed_remote".into(),
                endpoint: "https://example.com/mcp".into(),
                oauth_resource: Some("https://example.com/".into()),
                auth_audience: Some("https://example.com/mcp".into()),
                requested_scopes: vec!["tools.call".into()],
                interaction_budget: nested,
                execution_context: context("https://example.com/mcp"),
            }),
            Err(RemoteMcpPlanError::InvalidInteractionBudget)
        ));

        let mut unbounded = budget();
        unbounded.wall_time_ms_remaining = u64::MAX;
        assert!(matches!(
            prepare_remote_mcp_server(RemoteMcpServerConfig {
                server_id: "reviewed_remote".into(),
                endpoint: "https://example.com/mcp".into(),
                oauth_resource: Some("https://example.com/".into()),
                auth_audience: Some("https://example.com/mcp".into()),
                requested_scopes: vec!["tools.call".into()],
                interaction_budget: unbounded,
                execution_context: context("https://example.com/mcp"),
            }),
            Err(RemoteMcpPlanError::InvalidInteractionBudget)
        ));
    }
}
