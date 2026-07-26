use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    Actor, EvidenceBundleId, HumanShellCommandId, ModelDisclosureId, OperationId, ReplayProposalId,
    ResourceLeaseId, RiskClass, TaskContractId, TaskId, TerminalId,
};

pub const ORCHESTRATION_SCHEMA_VERSION: u16 = 1;
pub const LEDGER_READ_MODEL_SCHEMA_VERSION: u16 = 1;
pub const MAX_TASK_CONTRACT_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_TASK_ATTACHMENTS: usize = 64;
pub const MAX_ATTACHMENT_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskIntent {
    Ask,
    Run,
    Delegate,
    Drive,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionPolicy {
    Quiet,
    Normal,
    Urgent,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    File,
    Symbol,
    Diff,
    ArtifactRevision,
    HumanShellCommand,
}

/// A renderer-safe reference. Resolving the locator and reading bytes is an
/// authority-side operation; clients may never turn this value into file IO.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AttachmentReference {
    pub kind: AttachmentKind,
    pub locator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_digest: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ResolvedAttachmentReceipt {
    pub reference: AttachmentReference,
    pub content_digest: String,
    pub disclosed_bytes: u64,
    /// Estimated with the adapter's declared tokenizer when available, or a
    /// conservative byte-derived estimate. It is never labelled exact.
    pub estimated_tokens: u64,
    pub redacted_ranges: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskContractDraft {
    pub intent: TaskIntent,
    pub goal: String,
    #[serde(default)]
    pub scope: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub definition_of_done: Vec<String>,
    #[serde(default)]
    pub attachments: Vec<AttachmentReference>,
    #[serde(default)]
    pub requested_capabilities: Vec<String>,
    pub attention_policy: AttentionPolicy,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskContract {
    pub schema_version: u16,
    pub contract_id: TaskContractId,
    pub task_id: TaskId,
    pub revision: u64,
    pub digest: String,
    pub draft: TaskContractDraft,
    #[serde(default)]
    pub resolved_attachments: Vec<ResolvedAttachmentReceipt>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskContractBinding {
    pub contract_id: TaskContractId,
    pub contract_revision: u64,
    pub contract_digest: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionReason {
    WaitingInput,
    WaitingApproval,
    Failed,
    UnknownExecution,
    ReviewReady,
    Conflict,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionSeverity {
    Informational,
    ActionRequired,
    Urgent,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionActionKind {
    OpenTask,
    ReviewApproval,
    ProvideInput,
    ResolveExecution,
    ReviewResult,
    ResolveConflict,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct AttentionKey {
    pub task_id: TaskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
    pub operation_revision: u64,
    pub reason: AttentionReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AttentionItem {
    pub key: AttentionKey,
    pub severity: AttentionSeverity,
    pub action: AttentionActionKind,
    pub risk: RiskClass,
    pub created_sequence: u64,
    pub redacted_title: String,
    pub redacted_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AttentionInbox {
    pub schema_version: u16,
    pub source_sequence: u64,
    pub digest: String,
    pub items: Vec<AttentionItem>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AttentionNotification {
    pub category: AttentionReason,
    pub item_count: u32,
    pub redacted_title: String,
    pub deep_link: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellEvidenceTrust {
    AuthenticatedIntegration,
    UntrustedEscapeSequence,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TranscriptRange {
    pub terminal_id: TerminalId,
    pub start_byte: u64,
    pub end_byte: u64,
    pub content_digest: String,
    pub retained: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HumanShellCommandReceipt {
    pub schema_version: u16,
    pub command_id: HumanShellCommandId,
    pub task_id: TaskId,
    pub actor: Actor,
    pub terminal_id: TerminalId,
    /// Digest of the exact command bytes emitted by the authenticated shell
    /// integration. The journal stores only the redacted presentation text.
    pub command_digest: String,
    pub command: String,
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
    pub transcript: TranscriptRange,
    pub evidence_trust: ShellEvidenceTrust,
    /// Human terminals are observed, not sandboxed. This must remain false.
    pub sandbox_enforced: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskControlVerb {
    Steer,
    Pause,
    Interrupt,
    TakeOver,
    Abort,
    Resume,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskControlState {
    Ready,
    Running,
    PausePending,
    Paused,
    HumanControlled,
    Aborted,
    UnknownExecution,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskControlCommand {
    pub task_id: TaskId,
    pub expected_task_revision: u64,
    pub verb: TaskControlVerb,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    pub requested_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskControlResult {
    pub task_id: TaskId,
    pub task_revision: u64,
    pub state: TaskControlState,
    pub effect_was_opaque: bool,
    pub released_leases: Vec<ResourceLeaseId>,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ResourceKey {
    pub kind: String,
    pub identity: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ResourceLease {
    pub lease_id: ResourceLeaseId,
    pub resource: ResourceKey,
    pub holder_task_id: TaskId,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskBudgets {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_tokens_remaining: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls_remaining: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_slots_remaining: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_time_ms_remaining: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskProcessIdentity {
    pub terminal_id: TerminalId,
    pub operation_id: OperationId,
    pub process_id: u32,
    pub start_token: String,
    pub registered_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskNode {
    pub task_id: TaskId,
    pub revision: u64,
    pub title: String,
    pub owner: Actor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<TaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_operation_id: Option<OperationId>,
    pub control_state: TaskControlState,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub budgets: TaskBudgets,
    #[serde(default)]
    pub progress_evidence: Vec<String>,
    #[serde(default)]
    pub processes: Vec<TaskProcessIdentity>,
    #[serde(default)]
    pub dependencies: Vec<TaskId>,
    #[serde(default)]
    pub leases: Vec<ResourceLease>,
    #[serde(default)]
    pub queued_directions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_human_action: Option<AttentionActionKind>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskGraph {
    pub schema_version: u16,
    pub source_sequence: u64,
    pub digest: String,
    pub tasks: Vec<TaskNode>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ModelDisclosureReceipt {
    pub schema_version: u16,
    pub disclosure_id: ModelDisclosureId,
    pub task_id: TaskId,
    pub contract: TaskContractBinding,
    pub provider_id: String,
    pub adapter_protocol: String,
    pub disclosed_bytes: u64,
    pub estimated_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_reported_input_tokens: Option<u64>,
    pub payload_digest: String,
    #[serde(default)]
    pub ranges: Vec<DisclosureRange>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DisclosureRange {
    pub source_kind: String,
    pub source_digest: String,
    pub byte_count: u64,
    pub redacted: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerViewKind {
    TaskStory,
    OperationDetail,
    ModelView,
    BranchView,
    MultiAgentLanes,
    EvidenceBundle,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LedgerEntry {
    pub sequence: u64,
    pub task_id: TaskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
    pub actor: Actor,
    pub category: String,
    pub summary: String,
    pub evidence_digest: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LedgerReadModel {
    pub schema_version: u16,
    pub source_sequence: u64,
    pub digest: String,
    pub view: LedgerViewKind,
    pub entries: Vec<LedgerEntry>,
    pub disclosures: Vec<ModelDisclosureReceipt>,
    pub tasks: TaskGraph,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LedgerSearchQuery {
    pub caller_visible_tasks: Vec<TaskId>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Actor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    pub limit: u16,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReplayPrecondition {
    pub name: String,
    pub expected_digest: String,
    pub actual_digest: String,
    pub matches: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReplayProposal {
    pub schema_version: u16,
    pub proposal_id: ReplayProposalId,
    pub task_id: TaskId,
    pub operation_id: OperationId,
    pub review_only: bool,
    pub runnable: bool,
    pub preconditions: Vec<ReplayPrecondition>,
    pub required_risk: RiskClass,
    /// Always true: execution must be submitted as a fresh broker proposal.
    pub requires_permission_broker: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvidenceBundleManifest {
    pub schema_version: u16,
    pub bundle_id: EvidenceBundleId,
    pub task_id: TaskId,
    pub digest: String,
    pub included_categories: Vec<String>,
    pub excluded_categories: Vec<String>,
    pub redacted: bool,
}

/// Portable, inert evidence. Consumers may inspect and verify it offline, but
/// it intentionally contains no executable replay request or broker token.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvidenceBundle {
    pub manifest: EvidenceBundleManifest,
    pub read_model: LedgerReadModel,
}
