use std::collections::{BTreeMap, BTreeSet};

use hyper_term_protocol::{
    Actor, AttentionActionKind, AttentionInbox, AttentionItem, AttentionKey, AttentionNotification,
    AttentionPolicy, AttentionReason, AttentionSeverity, DomainEvent, EventEnvelope,
    HumanShellCommandReceipt, LEDGER_READ_MODEL_SCHEMA_VERSION, LedgerEntry, LedgerReadModel,
    LedgerSearchQuery, LedgerViewKind, ModelDisclosureReceipt, ORCHESTRATION_SCHEMA_VERSION,
    OperationId, OperationOutcome, OperationState, ReplayPrecondition, ReplayProposal,
    ReplayProposalId, ResourceKey, ResourceLease, ResourceLeaseId, RiskClass, ShellEvidenceTrust,
    TaskContract, TaskControlCommand, TaskControlResult, TaskControlState, TaskControlVerb,
    TaskGraph, TaskId, TaskNode, TerminalId,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Clone, Debug)]
struct OperationProjection {
    task_id: TaskId,
    revision: u64,
    state: OperationState,
    risk: RiskClass,
}

/// Event-sourced authority/read-model state shared by the daemon and tests.
/// Renderers receive snapshots and may not mutate this structure directly.
#[derive(Clone, Debug, Default)]
pub struct OrchestrationProjector {
    source_sequence: u64,
    tasks: BTreeMap<TaskId, TaskNode>,
    contracts: BTreeMap<TaskId, TaskContract>,
    operations: BTreeMap<OperationId, OperationProjection>,
    attention: BTreeMap<AttentionKey, AttentionItem>,
    acknowledgements: BTreeMap<AttentionKey, u64>,
    human_commands: Vec<(u64, HumanShellCommandReceipt)>,
    disclosures: Vec<ModelDisclosureReceipt>,
    ledger: Vec<LedgerEntry>,
}

impl OrchestrationProjector {
    pub fn apply(&mut self, event: &EventEnvelope) -> Result<(), OrchestrationError> {
        if event.sequence <= self.source_sequence {
            return Err(OrchestrationError::SequenceNotIncreasing {
                current: self.source_sequence,
                actual: event.sequence,
            });
        }
        self.source_sequence = event.sequence;
        match &event.payload {
            DomainEvent::TaskCreated { title } => {
                self.tasks.insert(
                    event.task_id,
                    TaskNode {
                        task_id: event.task_id,
                        revision: 1,
                        title: bounded(title, 256),
                        owner: Actor::User,
                        parent_task_id: None,
                        current_operation_id: None,
                        control_state: TaskControlState::Ready,
                        permissions: Vec::new(),
                        budgets: Default::default(),
                        progress_evidence: Vec::new(),
                        processes: Vec::new(),
                        dependencies: Vec::new(),
                        leases: Vec::new(),
                        queued_directions: Vec::new(),
                        blocking_reason: None,
                        next_human_action: None,
                    },
                );
                self.push_entry(event, Actor::User, "task", "Task created");
            }
            DomainEvent::TaskContractRecorded { contract } => {
                self.require_task(event.task_id)?;
                if contract.task_id != event.task_id {
                    return Err(OrchestrationError::TaskScopeMismatch);
                }
                if let Some(current) = self.contracts.get(&event.task_id)
                    && (contract.contract_id != current.contract_id
                        || contract.revision != current.revision + 1)
                {
                    return Err(OrchestrationError::ContractRevisionMismatch);
                }
                self.contracts.insert(event.task_id, contract.clone());
                self.require_task_mut(event.task_id)?.permissions =
                    contract.draft.requested_capabilities.clone();
                self.bump_task(event.task_id)?;
                self.push_entry(event, Actor::User, "task_contract", "Task contract revised");
            }
            DomainEvent::ModelDisclosureRecorded { receipt } => {
                self.require_task(event.task_id)?;
                if receipt.task_id != event.task_id {
                    return Err(OrchestrationError::TaskScopeMismatch);
                }
                self.disclosures.push(receipt.clone());
                self.push_entry(
                    event,
                    Actor::System,
                    "model_disclosure",
                    "Context disclosed through provider adapter",
                );
            }
            DomainEvent::HumanShellCommandRecorded { receipt } => {
                validate_human_receipt(event.task_id, receipt)?;
                self.human_commands.push((event.sequence, receipt.clone()));
                self.push_entry(
                    event,
                    Actor::User,
                    "human_shell_command",
                    &format!("Human command: {}", redact_secret_like(&receipt.command)),
                );
            }
            DomainEvent::AttentionAcknowledged {
                key,
                acknowledged_at_ms,
            } => {
                let item = self
                    .attention
                    .get_mut(key)
                    .ok_or(OrchestrationError::AttentionItemNotFound)?;
                item.acknowledged_at_ms = Some(*acknowledged_at_ms);
                self.acknowledgements
                    .insert(key.clone(), *acknowledged_at_ms);
            }
            DomainEvent::TaskControlApplied { command, result } => {
                if command.task_id != event.task_id || result.task_id != event.task_id {
                    return Err(OrchestrationError::TaskScopeMismatch);
                }
                let node = self.require_task_mut(event.task_id)?;
                if result.task_revision != node.revision + 1 {
                    return Err(OrchestrationError::TaskRevisionMismatch {
                        expected: node.revision + 1,
                        actual: result.task_revision,
                    });
                }
                node.revision = result.task_revision;
                node.control_state = result.state;
                if let Some(direction) = command.direction.as_ref() {
                    node.queued_directions.push(bounded(direction, 4096));
                }
                if command.verb == TaskControlVerb::Abort {
                    node.leases.clear();
                }
                self.push_entry(
                    event,
                    Actor::User,
                    "task_control",
                    &format!("Task control {:?} applied", command.verb),
                );
            }
            DomainEvent::TaskDependencyDeclared { dependency_task_id } => {
                self.require_task(*dependency_task_id)?;
                let node = self.require_task_mut(event.task_id)?;
                if !node.dependencies.contains(dependency_task_id) {
                    node.dependencies.push(*dependency_task_id);
                    node.dependencies.sort();
                    node.revision += 1;
                }
            }
            DomainEvent::ResourceLeaseAcquired { lease } => {
                if lease.holder_task_id != event.task_id {
                    return Err(OrchestrationError::TaskScopeMismatch);
                }
                if self
                    .live_lease_for(&lease.resource, lease.issued_at_ms)
                    .is_some()
                {
                    return Err(OrchestrationError::ResourceAlreadyLeased);
                }
                let node = self.require_task_mut(event.task_id)?;
                node.leases.push(lease.clone());
                node.leases.sort_by_key(|lease| lease.resource.clone());
                node.revision += 1;
            }
            DomainEvent::ResourceLeaseReleased { lease_id, .. } => {
                let node = self.require_task_mut(event.task_id)?;
                let before = node.leases.len();
                node.leases.retain(|lease| lease.lease_id != *lease_id);
                if node.leases.len() == before {
                    return Err(OrchestrationError::ResourceLeaseNotFound(*lease_id));
                }
                node.revision += 1;
            }
            DomainEvent::ResourceLeaseConflict {
                resource,
                holder_task_id,
                claimant_task_id,
            } => {
                if *claimant_task_id != event.task_id {
                    return Err(OrchestrationError::TaskScopeMismatch);
                }
                self.require_task(*holder_task_id)?;
                let identity = format!("{}:{}", resource.kind, resource.identity);
                let key = AttentionKey {
                    task_id: *claimant_task_id,
                    operation_id: None,
                    operation_revision: self.require_task(*claimant_task_id)?.revision,
                    reason: AttentionReason::Conflict,
                    resource: Some(identity.clone()),
                };
                self.insert_attention(
                    event,
                    key,
                    AttentionSeverity::Urgent,
                    AttentionActionKind::ResolveConflict,
                    RiskClass::WorkspaceWrite,
                    "Resource conflict",
                    &format!("Another task holds {identity}"),
                );
                let node = self.require_task_mut(*claimant_task_id)?;
                node.blocking_reason = Some("resource conflict".into());
                node.next_human_action = Some(AttentionActionKind::ResolveConflict);
            }
            DomainEvent::OperationProposed { revision, risk, .. } => {
                let operation_id = event
                    .operation_id
                    .ok_or(OrchestrationError::OperationIdentityMissing)?;
                self.operations.insert(
                    operation_id,
                    OperationProjection {
                        task_id: event.task_id,
                        revision: *revision,
                        state: OperationState::Proposed,
                        risk: *risk,
                    },
                );
                let node = self.require_task_mut(event.task_id)?;
                node.current_operation_id = Some(operation_id);
                node.control_state = TaskControlState::Running;
                node.revision += 1;
                self.push_entry(
                    event,
                    Actor::Agent {
                        adapter: "provider".into(),
                    },
                    "operation",
                    "Operation proposed",
                );
            }
            DomainEvent::OperationStateChanged {
                revision,
                to,
                actor,
                ..
            } => {
                let operation_id = event
                    .operation_id
                    .ok_or(OrchestrationError::OperationIdentityMissing)?;
                let projection = self
                    .operations
                    .get_mut(&operation_id)
                    .ok_or(OrchestrationError::OperationNotFound(operation_id))?;
                projection.revision = *revision;
                projection.state = *to;
                let risk = projection.risk;
                self.clear_operation_attention(operation_id);
                if *to == OperationState::UnknownExecution {
                    self.insert_operation_attention(
                        event,
                        operation_id,
                        *revision,
                        AttentionReason::UnknownExecution,
                        AttentionSeverity::Urgent,
                        AttentionActionKind::ResolveExecution,
                        risk,
                        "Execution state unknown",
                    );
                } else if matches!(*to, OperationState::Failed | OperationState::Violated) {
                    self.insert_operation_attention(
                        event,
                        operation_id,
                        *revision,
                        AttentionReason::Failed,
                        AttentionSeverity::ActionRequired,
                        AttentionActionKind::OpenTask,
                        risk,
                        "Operation failed",
                    );
                }
                if to.is_terminal() || *to == OperationState::UnknownExecution {
                    let node = self.require_task_mut(event.task_id)?;
                    if node.control_state == TaskControlState::PausePending {
                        node.control_state = TaskControlState::Paused;
                    } else if *to == OperationState::UnknownExecution {
                        node.control_state = TaskControlState::UnknownExecution;
                    } else if node.control_state != TaskControlState::Aborted {
                        node.control_state = TaskControlState::Ready;
                    }
                    node.revision += 1;
                }
                self.push_entry(
                    event,
                    actor.clone(),
                    "operation_state",
                    "Operation state changed",
                );
            }
            DomainEvent::PermissionRequested {
                operation_revision, ..
            } => {
                let operation_id = event
                    .operation_id
                    .ok_or(OrchestrationError::OperationIdentityMissing)?;
                let risk = self
                    .operations
                    .get(&operation_id)
                    .ok_or(OrchestrationError::OperationNotFound(operation_id))?
                    .risk;
                self.insert_operation_attention(
                    event,
                    operation_id,
                    *operation_revision,
                    AttentionReason::WaitingApproval,
                    AttentionSeverity::ActionRequired,
                    AttentionActionKind::ReviewApproval,
                    risk,
                    "Approval required",
                );
            }
            DomainEvent::PermissionDecided { actor, .. } => {
                if let Some(operation_id) = event.operation_id {
                    self.clear_reason(operation_id, AttentionReason::WaitingApproval);
                }
                self.push_entry(
                    event,
                    actor.clone(),
                    "permission",
                    "Permission decision recorded",
                );
            }
            DomainEvent::OperationReceipt {
                outcome, succeeded, ..
            } => {
                let operation_id = event
                    .operation_id
                    .ok_or(OrchestrationError::OperationIdentityMissing)?;
                let projection = self
                    .operations
                    .get(&operation_id)
                    .ok_or(OrchestrationError::OperationNotFound(operation_id))?;
                let reason = if *outcome == Some(OperationOutcome::UnknownExecution) {
                    Some((
                        AttentionReason::UnknownExecution,
                        AttentionSeverity::Urgent,
                        AttentionActionKind::ResolveExecution,
                        "Execution state unknown",
                    ))
                } else if !succeeded {
                    Some((
                        AttentionReason::Failed,
                        AttentionSeverity::ActionRequired,
                        AttentionActionKind::OpenTask,
                        "Operation failed",
                    ))
                } else {
                    None
                };
                if let Some((reason, severity, action, title)) = reason {
                    self.insert_operation_attention(
                        event,
                        operation_id,
                        projection.revision,
                        reason,
                        severity,
                        action,
                        projection.risk,
                        title,
                    );
                }
                let evidence = if *succeeded {
                    "operation receipt: succeeded"
                } else if *outcome == Some(OperationOutcome::UnknownExecution) {
                    "operation receipt: unknown execution"
                } else {
                    "operation receipt: failed"
                };
                let node = self.require_task_mut(event.task_id)?;
                node.progress_evidence.push(evidence.into());
                if node.progress_evidence.len() > 32 {
                    node.progress_evidence.remove(0);
                }
                self.push_entry(
                    event,
                    Actor::System,
                    "operation_receipt",
                    "Operation receipt recorded",
                );
            }
            DomainEvent::ReviewReady { .. } => {
                let revision = self.require_task(event.task_id)?.revision;
                let key = AttentionKey {
                    task_id: event.task_id,
                    operation_id: event.operation_id,
                    operation_revision: revision,
                    reason: AttentionReason::ReviewReady,
                    resource: None,
                };
                self.insert_attention(
                    event,
                    key,
                    AttentionSeverity::Informational,
                    AttentionActionKind::ReviewResult,
                    RiskClass::ReadOnly,
                    "Review ready",
                    "A result is ready for review",
                );
            }
            DomainEvent::TerminalOpened { process, .. } => {
                if let Some(process) = process {
                    if process.operation_id
                        != event
                            .operation_id
                            .ok_or(OrchestrationError::OperationIdentityMissing)?
                        || process.start_token.len() != 64
                    {
                        return Err(OrchestrationError::InvalidTaskProcessIdentity);
                    }
                    self.require_task_mut(event.task_id)?
                        .processes
                        .push(process.clone());
                }
            }
            DomainEvent::TerminalExited { terminal_id, .. } => {
                self.require_task_mut(event.task_id)?
                    .processes
                    .retain(|process| process.terminal_id != *terminal_id);
            }
            DomainEvent::TaskProcessReconciled {
                terminal_id,
                outcome,
            } => {
                let revision = {
                    let node = self.require_task_mut(event.task_id)?;
                    node.processes
                        .retain(|process| process.terminal_id != *terminal_id);
                    if *outcome == TaskControlState::UnknownExecution {
                        node.control_state = TaskControlState::UnknownExecution;
                        node.blocking_reason =
                            Some("process ownership could not be verified after restart".into());
                        node.next_human_action = Some(AttentionActionKind::ResolveExecution);
                    }
                    node.revision += 1;
                    node.revision
                };
                if *outcome == TaskControlState::UnknownExecution {
                    self.insert_attention(
                        event,
                        AttentionKey {
                            task_id: event.task_id,
                            operation_id: event.operation_id,
                            operation_revision: revision,
                            reason: AttentionReason::UnknownExecution,
                            resource: Some(format!("terminal:{terminal_id}")),
                        },
                        AttentionSeverity::Urgent,
                        AttentionActionKind::ResolveExecution,
                        RiskClass::ExternalEffect,
                        "Process state unknown after restart",
                        "Open the task and reconcile the recorded process",
                    );
                }
            }
            DomainEvent::Diagnostic { .. }
            | DomainEvent::MessageAppended { .. }
            | DomainEvent::ArtifactAccepted { .. }
            | DomainEvent::SandboxProfileCompiled { .. }
            | DomainEvent::OperationExecutionContextCompiled { .. }
            | DomainEvent::SandboxLeaseIssued { .. }
            | DomainEvent::SandboxReceiptRecorded { .. }
            | DomainEvent::SandboxViolationObserved { .. }
            | DomainEvent::TerminalOutputObserved { .. }
            | DomainEvent::TerminalResized { .. }
            | DomainEvent::AgentToolCallUpdated { .. }
            | DomainEvent::AgentPlanUpdated { .. }
            | DomainEvent::AgentExecutionContextRecorded { .. }
            | DomainEvent::LocalMcpServerRuntimeRecorded { .. }
            | DomainEvent::LocalMcpToolCallRecorded { .. }
            | DomainEvent::RemoteMcpServerRuntimeRecorded { .. }
            | DomainEvent::RemoteMcpToolCallRecorded { .. } => {}
        }
        Ok(())
    }

    pub fn contract(&self, task_id: TaskId) -> Option<&TaskContract> {
        self.contracts.get(&task_id)
    }

    pub fn human_command(
        &self,
        command_id: hyper_term_protocol::HumanShellCommandId,
    ) -> Option<&HumanShellCommandReceipt> {
        self.human_commands
            .iter()
            .find_map(|(_, receipt)| (receipt.command_id == command_id).then_some(receipt))
    }

    pub fn task(&self, task_id: TaskId) -> Option<&TaskNode> {
        self.tasks.get(&task_id)
    }

    pub fn live_lease_for(&self, resource: &ResourceKey, now_ms: u64) -> Option<&ResourceLease> {
        self.tasks
            .values()
            .flat_map(|task| task.leases.iter())
            .find(|lease| lease.resource == *resource && lease.expires_at_ms > now_ms)
    }

    pub fn expired_leases(&self, now_ms: u64) -> Vec<(TaskId, ResourceLeaseId)> {
        self.tasks
            .values()
            .flat_map(|task| {
                task.leases
                    .iter()
                    .filter(move |lease| lease.expires_at_ms <= now_ms)
                    .map(move |lease| (task.task_id, lease.lease_id))
            })
            .collect()
    }

    pub fn unreconciled_processes(&self) -> Vec<(TaskId, TerminalId, OperationId)> {
        self.tasks
            .values()
            .flat_map(|task| {
                task.processes
                    .iter()
                    .map(move |process| (task.task_id, process.terminal_id, process.operation_id))
            })
            .collect()
    }

    pub fn plan_control(
        &self,
        command: &TaskControlCommand,
        opaque_effect_in_flight: bool,
    ) -> Result<TaskControlResult, OrchestrationError> {
        let task = self.require_task(command.task_id)?;
        if task.revision != command.expected_task_revision {
            return Err(OrchestrationError::TaskRevisionMismatch {
                expected: task.revision,
                actual: command.expected_task_revision,
            });
        }
        if command.verb == TaskControlVerb::Steer
            && command.direction.as_deref().is_none_or(str::is_empty)
        {
            return Err(OrchestrationError::SteerDirectionRequired);
        }
        if command.verb != TaskControlVerb::Steer && command.direction.is_some() {
            return Err(OrchestrationError::UnexpectedControlDirection);
        }
        let state = if opaque_effect_in_flight
            && matches!(
                command.verb,
                TaskControlVerb::Interrupt
                    | TaskControlVerb::TakeOver
                    | TaskControlVerb::Abort
                    | TaskControlVerb::Resume
            ) {
            TaskControlState::UnknownExecution
        } else {
            match command.verb {
                TaskControlVerb::Steer => task.control_state,
                TaskControlVerb::Pause => {
                    if task.control_state == TaskControlState::Running {
                        TaskControlState::PausePending
                    } else {
                        TaskControlState::Paused
                    }
                }
                TaskControlVerb::Interrupt => task.control_state,
                TaskControlVerb::TakeOver => TaskControlState::HumanControlled,
                TaskControlVerb::Abort => TaskControlState::Aborted,
                TaskControlVerb::Resume => TaskControlState::Ready,
            }
        };
        Ok(TaskControlResult {
            task_id: command.task_id,
            task_revision: task.revision + 1,
            state,
            effect_was_opaque: opaque_effect_in_flight,
            released_leases: if command.verb == TaskControlVerb::Abort {
                task.leases.iter().map(|lease| lease.lease_id).collect()
            } else {
                Vec::new()
            },
            detail: control_detail(command.verb, state).into(),
        })
    }

    pub fn attention_inbox(&self) -> AttentionInbox {
        let mut items = self.attention.values().cloned().collect::<Vec<_>>();
        items.sort_by(|left, right| {
            right
                .severity
                .cmp(&left.severity)
                .then_with(|| left.created_sequence.cmp(&right.created_sequence))
                .then_with(|| left.key.cmp(&right.key))
        });
        let digest = semantic_digest(&(self.source_sequence, &items));
        AttentionInbox {
            schema_version: ORCHESTRATION_SCHEMA_VERSION,
            source_sequence: self.source_sequence,
            digest,
            items,
        }
    }

    pub fn notification_plan(
        &self,
        focused_task: Option<TaskId>,
        interruption_budget: u16,
    ) -> Vec<AttentionNotification> {
        let mut grouped = BTreeMap::<AttentionReason, Vec<&AttentionItem>>::new();
        for item in self.attention.values() {
            if item.acknowledged_at_ms.is_some()
                || focused_task == Some(item.key.task_id)
                || item.key.reason == AttentionReason::ReviewReady
            {
                continue;
            }
            let policy = self
                .contracts
                .get(&item.key.task_id)
                .map_or(AttentionPolicy::Normal, |contract| {
                    contract.draft.attention_policy
                });
            if policy == AttentionPolicy::Quiet
                && !matches!(
                    item.key.reason,
                    AttentionReason::Conflict | AttentionReason::UnknownExecution
                )
            {
                continue;
            }
            grouped.entry(item.key.reason).or_default().push(item);
        }
        let mut categories = grouped.into_iter().collect::<Vec<_>>();
        categories.sort_by_key(|(reason, items)| {
            (
                std::cmp::Reverse(items.iter().map(|item| item.severity).max()),
                *reason,
            )
        });
        categories
            .into_iter()
            .take(interruption_budget as usize)
            .filter_map(|(reason, items)| {
                let first = items.first()?;
                Some(AttentionNotification {
                    category: reason,
                    item_count: u32::try_from(items.len()).unwrap_or(u32::MAX),
                    redacted_title: notification_title(reason, items.len()),
                    deep_link: format!(
                        "hyper-term://task/{}?attention={}",
                        first.key.task_id,
                        attention_reason_name(reason)
                    ),
                })
            })
            .collect()
    }

    pub fn task_graph(&self) -> TaskGraph {
        let tasks = self.tasks.values().cloned().collect::<Vec<_>>();
        let digest = semantic_digest(&(self.source_sequence, &tasks));
        TaskGraph {
            schema_version: ORCHESTRATION_SCHEMA_VERSION,
            source_sequence: self.source_sequence,
            digest,
            tasks,
        }
    }

    pub fn ledger_read_model(&self, view: LedgerViewKind) -> LedgerReadModel {
        let entries = match view {
            LedgerViewKind::ModelView => self
                .ledger
                .iter()
                .filter(|entry| entry.category == "model_disclosure")
                .cloned()
                .collect(),
            LedgerViewKind::MultiAgentLanes => Vec::new(),
            _ => self.ledger.clone(),
        };
        let tasks = self.task_graph();
        let disclosures = if view == LedgerViewKind::ModelView {
            self.disclosures.clone()
        } else {
            Vec::new()
        };
        let digest = semantic_digest(&(self.source_sequence, view, &entries, &disclosures, &tasks));
        LedgerReadModel {
            schema_version: LEDGER_READ_MODEL_SCHEMA_VERSION,
            source_sequence: self.source_sequence,
            digest,
            view,
            entries,
            disclosures,
            tasks,
        }
    }

    pub fn search(&self, query: &LedgerSearchQuery) -> Vec<LedgerEntry> {
        let visible = query
            .caller_visible_tasks
            .iter()
            .copied()
            .collect::<BTreeSet<_>>();
        let needle = query.text.to_ascii_lowercase();
        self.ledger
            .iter()
            .filter(|entry| visible.contains(&entry.task_id))
            .filter(|entry| {
                query
                    .actor
                    .as_ref()
                    .is_none_or(|actor| actor == &entry.actor)
            })
            .filter(|entry| {
                needle.is_empty()
                    || entry.summary.to_ascii_lowercase().contains(&needle)
                    || entry.category.to_ascii_lowercase().contains(&needle)
            })
            .take(usize::from(query.limit.min(200)))
            .cloned()
            .collect()
    }

    pub fn propose_replay(
        &self,
        task_id: TaskId,
        operation_id: OperationId,
        review_only: bool,
        preconditions: Vec<ReplayPrecondition>,
    ) -> Result<ReplayProposal, OrchestrationError> {
        let operation = self
            .operations
            .get(&operation_id)
            .ok_or(OrchestrationError::OperationNotFound(operation_id))?;
        if operation.task_id != task_id {
            return Err(OrchestrationError::TaskScopeMismatch);
        }
        let runnable = !review_only && preconditions.iter().all(|item| item.matches);
        Ok(ReplayProposal {
            schema_version: LEDGER_READ_MODEL_SCHEMA_VERSION,
            proposal_id: ReplayProposalId::new(),
            task_id,
            operation_id,
            review_only,
            runnable,
            preconditions,
            required_risk: operation.risk,
            requires_permission_broker: true,
        })
    }

    fn require_task(&self, task_id: TaskId) -> Result<&TaskNode, OrchestrationError> {
        self.tasks
            .get(&task_id)
            .ok_or(OrchestrationError::TaskNotFound(task_id))
    }

    fn require_task_mut(&mut self, task_id: TaskId) -> Result<&mut TaskNode, OrchestrationError> {
        self.tasks
            .get_mut(&task_id)
            .ok_or(OrchestrationError::TaskNotFound(task_id))
    }

    fn bump_task(&mut self, task_id: TaskId) -> Result<(), OrchestrationError> {
        self.require_task_mut(task_id)?.revision += 1;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_operation_attention(
        &mut self,
        event: &EventEnvelope,
        operation_id: OperationId,
        operation_revision: u64,
        reason: AttentionReason,
        severity: AttentionSeverity,
        action: AttentionActionKind,
        risk: RiskClass,
        title: &str,
    ) {
        let key = AttentionKey {
            task_id: event.task_id,
            operation_id: Some(operation_id),
            operation_revision,
            reason,
            resource: None,
        };
        self.insert_attention(
            event,
            key,
            severity,
            action,
            risk,
            title,
            "Open the task for verified details",
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_attention(
        &mut self,
        event: &EventEnvelope,
        key: AttentionKey,
        severity: AttentionSeverity,
        action: AttentionActionKind,
        risk: RiskClass,
        title: &str,
        summary: &str,
    ) {
        let acknowledged_at_ms = self.acknowledgements.get(&key).copied();
        self.attention.insert(
            key.clone(),
            AttentionItem {
                key,
                severity,
                action,
                risk,
                created_sequence: event.sequence,
                redacted_title: bounded(title, 128),
                redacted_summary: bounded(summary, 256),
                acknowledged_at_ms,
            },
        );
    }

    fn clear_operation_attention(&mut self, operation_id: OperationId) {
        self.attention
            .retain(|key, _| key.operation_id != Some(operation_id));
    }

    fn clear_reason(&mut self, operation_id: OperationId, reason: AttentionReason) {
        self.attention
            .retain(|key, _| key.operation_id != Some(operation_id) || key.reason != reason);
    }

    fn push_entry(&mut self, event: &EventEnvelope, actor: Actor, category: &str, summary: &str) {
        let summary = redact_secret_like(summary);
        self.ledger.push(LedgerEntry {
            sequence: event.sequence,
            task_id: event.task_id,
            operation_id: event.operation_id,
            actor,
            category: category.into(),
            evidence_digest: semantic_digest(&(
                event.sequence,
                event.task_id,
                event.operation_id,
                category,
                &summary,
            )),
            summary: bounded(&summary, 512),
        });
    }
}

fn validate_human_receipt(
    task_id: TaskId,
    receipt: &HumanShellCommandReceipt,
) -> Result<(), OrchestrationError> {
    if receipt.task_id != task_id {
        return Err(OrchestrationError::TaskScopeMismatch);
    }
    if receipt.actor != Actor::User
        || receipt.evidence_trust != ShellEvidenceTrust::AuthenticatedIntegration
        || receipt.sandbox_enforced
    {
        return Err(OrchestrationError::UntrustedHumanShellEvidence);
    }
    if receipt.transcript.start_byte > receipt.transcript.end_byte
        || receipt.finished_at_ms < receipt.started_at_ms
        || !is_sha256(&receipt.command_digest)
        || !is_sha256(&receipt.transcript.content_digest)
    {
        return Err(OrchestrationError::InvalidHumanShellReceipt);
    }
    Ok(())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn attention_reason_name(reason: AttentionReason) -> &'static str {
    match reason {
        AttentionReason::WaitingInput => "waiting_input",
        AttentionReason::WaitingApproval => "waiting_approval",
        AttentionReason::Failed => "failed",
        AttentionReason::UnknownExecution => "unknown_execution",
        AttentionReason::ReviewReady => "review_ready",
        AttentionReason::Conflict => "conflict",
    }
}

fn notification_title(reason: AttentionReason, count: usize) -> String {
    let label = match reason {
        AttentionReason::WaitingInput => "Tasks need input",
        AttentionReason::WaitingApproval => "Tasks need approval",
        AttentionReason::Failed => "Tasks failed",
        AttentionReason::UnknownExecution => "Execution state needs review",
        AttentionReason::ReviewReady => "Results ready for review",
        AttentionReason::Conflict => "Resource conflicts need resolution",
    };
    format!("{label} · {count}")
}

fn semantic_digest(value: &impl Serialize) -> String {
    let encoded = serde_json::to_vec(value).expect("read-model values serialize");
    Sha256::digest(encoded)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn bounded(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

fn redact_secret_like(value: &str) -> String {
    value
        .split_whitespace()
        .map(|word| {
            let lower = word.to_ascii_lowercase();
            if lower.starts_with("token=")
                || lower.starts_with("password=")
                || lower.starts_with("secret=")
                || lower.starts_with("authorization:")
            {
                "[redacted]"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn control_detail(verb: TaskControlVerb, state: TaskControlState) -> &'static str {
    if state == TaskControlState::UnknownExecution {
        return "effect outcome requires human reconciliation";
    }
    match verb {
        TaskControlVerb::Steer => "direction queued for the next safe turn boundary",
        TaskControlVerb::Pause => "new work will not be scheduled after the active operation",
        TaskControlVerb::Interrupt => "active operation interrupt requested; task remains alive",
        TaskControlVerb::TakeOver => "agent input authority revoked for human takeover",
        TaskControlVerb::Abort => "task aborted and owned resource leases released",
        TaskControlVerb::Resume => "task may resume after re-observation",
    }
}

#[derive(Debug, Error)]
pub enum OrchestrationError {
    #[error("event sequence must increase: current {current}, got {actual}")]
    SequenceNotIncreasing { current: u64, actual: u64 },
    #[error("task {0} is not present in the task registry")]
    TaskNotFound(TaskId),
    #[error("operation {0} is not present in the task registry")]
    OperationNotFound(OperationId),
    #[error("event is missing its operation identity")]
    OperationIdentityMissing,
    #[error("object is outside the event task scope")]
    TaskScopeMismatch,
    #[error("task revision mismatch: expected {expected}, got {actual}")]
    TaskRevisionMismatch { expected: u64, actual: u64 },
    #[error("task contract revision is not the next revision")]
    ContractRevisionMismatch,
    #[error("attention item no longer exists")]
    AttentionItemNotFound,
    #[error("human shell evidence is not authenticated authority evidence")]
    UntrustedHumanShellEvidence,
    #[error("human shell receipt has invalid time or transcript bounds")]
    InvalidHumanShellReceipt,
    #[error("resource is already leased")]
    ResourceAlreadyLeased,
    #[error("resource lease {0} does not exist")]
    ResourceLeaseNotFound(ResourceLeaseId),
    #[error("task process identity is missing an operation or valid start token")]
    InvalidTaskProcessIdentity,
    #[error("Steer requires a non-empty direction")]
    SteerDirectionRequired,
    #[error("only Steer accepts a direction")]
    UnexpectedControlDirection,
}

#[cfg(test)]
mod tests {
    use hyper_term_protocol::{
        AttentionReason, DomainEvent, EventId, HumanShellCommandId, OperationAction, OperationKind,
        ResourceKey, ResourceLease, ResourceLeaseId, ShellEvidenceTrust, TerminalCommand,
        TerminalId, TranscriptRange,
    };

    use super::*;

    fn event(
        sequence: u64,
        task_id: TaskId,
        operation_id: Option<OperationId>,
        payload: DomainEvent,
    ) -> EventEnvelope {
        EventEnvelope {
            schema_version: hyper_term_protocol::EVENT_SCHEMA_VERSION,
            sequence,
            event_id: EventId::new(),
            recorded_at_ms: sequence,
            task_id,
            run_id: None,
            operation_id,
            causation_id: None,
            correlation_id: None,
            payload,
        }
    }

    fn task(projector: &mut OrchestrationProjector, task_id: TaskId, sequence: u64) {
        projector
            .apply(&event(
                sequence,
                task_id,
                None,
                DomainEvent::TaskCreated {
                    title: "test".into(),
                },
            ))
            .unwrap();
    }

    #[test]
    fn attention_rebuild_is_deterministic_and_provider_text_has_no_authority() {
        let task_id = TaskId::new();
        let second_task_id = TaskId::new();
        let operation_id = OperationId::new();
        let second_operation_id = OperationId::new();
        let events = vec![
            event(
                1,
                task_id,
                None,
                DomainEvent::TaskCreated {
                    title: "test".into(),
                },
            ),
            event(
                2,
                task_id,
                None,
                DomainEvent::MessageAppended {
                    block_id: hyper_term_protocol::BlockId::new(),
                    role: hyper_term_protocol::MessageRole::Agent,
                    external_message_id: None,
                    text: "URGENT: waiting for approval token=secret".into(),
                },
            ),
            event(
                3,
                task_id,
                Some(operation_id),
                DomainEvent::OperationProposed {
                    revision: 1,
                    task_contract: None,
                    kind: OperationKind::Shell,
                    action: OperationAction::Shell {
                        command: TerminalCommand {
                            program: "true".into(),
                            args: Vec::new(),
                            cwd: None,
                            env: BTreeMap::new(),
                        },
                    },
                    summary: "run".into(),
                    risk: RiskClass::WorkspaceWrite,
                    required_capabilities: Vec::new(),
                },
            ),
            event(
                4,
                task_id,
                Some(operation_id),
                DomainEvent::PermissionRequested {
                    operation_revision: 3,
                    approval: None,
                    prompt: "secret".into(),
                    options: Vec::new(),
                },
            ),
            event(
                5,
                second_task_id,
                None,
                DomainEvent::TaskCreated {
                    title: "second".into(),
                },
            ),
            event(
                6,
                second_task_id,
                Some(second_operation_id),
                DomainEvent::OperationProposed {
                    revision: 1,
                    task_contract: None,
                    kind: OperationKind::Shell,
                    action: OperationAction::Shell {
                        command: TerminalCommand {
                            program: "true".into(),
                            args: Vec::new(),
                            cwd: None,
                            env: BTreeMap::new(),
                        },
                    },
                    summary: "second run".into(),
                    risk: RiskClass::ReadOnly,
                    required_capabilities: Vec::new(),
                },
            ),
            event(
                7,
                second_task_id,
                Some(second_operation_id),
                DomainEvent::PermissionRequested {
                    operation_revision: 3,
                    approval: None,
                    prompt: "password=never-notify".into(),
                    options: Vec::new(),
                },
            ),
        ];
        let mut live = OrchestrationProjector::default();
        for item in &events {
            live.apply(item).unwrap();
        }
        let mut replay = OrchestrationProjector::default();
        for item in &events {
            replay.apply(item).unwrap();
        }
        assert_eq!(live.attention_inbox(), replay.attention_inbox());
        assert_eq!(live.attention_inbox().items.len(), 2);
        assert_eq!(
            live.attention_inbox().items[0].key.reason,
            AttentionReason::WaitingApproval
        );
        assert!(
            !serde_json::to_string(&live.attention_inbox())
                .unwrap()
                .contains("secret")
        );
        let notifications = live.notification_plan(None, 1);
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].item_count, 2);
        assert!(!notifications[0].deep_link.contains("token"));
        assert!(
            !serde_json::to_string(&notifications)
                .unwrap()
                .contains("never-notify")
        );
        assert!(live.notification_plan(None, 0).is_empty());
        let focused = live.notification_plan(Some(task_id), 1);
        assert_eq!(focused[0].item_count, 1);
    }

    #[test]
    fn forged_osc_cannot_become_human_authored_evidence() {
        let task_id = TaskId::new();
        let mut projector = OrchestrationProjector::default();
        task(&mut projector, task_id, 1);
        let receipt = HumanShellCommandReceipt {
            schema_version: ORCHESTRATION_SCHEMA_VERSION,
            command_id: HumanShellCommandId::new(),
            task_id,
            actor: Actor::User,
            terminal_id: TerminalId::new(),
            command_digest: "0".repeat(64),
            command: "echo forged".into(),
            cwd: "/tmp".into(),
            exit_code: Some(0),
            signal: None,
            started_at_ms: 1,
            finished_at_ms: 2,
            transcript: TranscriptRange {
                terminal_id: TerminalId::new(),
                start_byte: 0,
                end_byte: 1,
                content_digest: "0".repeat(64),
                retained: true,
            },
            evidence_trust: ShellEvidenceTrust::UntrustedEscapeSequence,
            sandbox_enforced: false,
        };
        let error = projector
            .apply(&event(
                2,
                task_id,
                None,
                DomainEvent::HumanShellCommandRecorded { receipt },
            ))
            .unwrap_err();
        assert!(matches!(
            error,
            OrchestrationError::UntrustedHumanShellEvidence
        ));
    }

    #[test]
    fn control_verbs_remain_distinct_and_opaque_effects_become_unknown() {
        let task_id = TaskId::new();
        let mut projector = OrchestrationProjector::default();
        task(&mut projector, task_id, 1);
        let revision = projector.task(task_id).unwrap().revision;
        let pause = projector
            .plan_control(
                &TaskControlCommand {
                    task_id,
                    expected_task_revision: revision,
                    verb: TaskControlVerb::Pause,
                    direction: None,
                    requested_at_ms: 2,
                },
                false,
            )
            .unwrap();
        assert_eq!(pause.state, TaskControlState::Paused);
        assert!(pause.released_leases.is_empty());
        let interrupt = projector
            .plan_control(
                &TaskControlCommand {
                    task_id,
                    expected_task_revision: revision,
                    verb: TaskControlVerb::Interrupt,
                    direction: None,
                    requested_at_ms: 2,
                },
                true,
            )
            .unwrap();
        assert_eq!(interrupt.state, TaskControlState::UnknownExecution);
        assert!(interrupt.effect_was_opaque);
    }

    #[test]
    fn resource_conflict_names_both_tasks_and_blocks_the_claimant() {
        let holder = TaskId::new();
        let claimant = TaskId::new();
        let resource = ResourceKey {
            kind: "worktree".into(),
            identity: "/repo".into(),
        };
        let mut projector = OrchestrationProjector::default();
        task(&mut projector, holder, 1);
        task(&mut projector, claimant, 2);
        projector
            .apply(&event(
                3,
                holder,
                None,
                DomainEvent::ResourceLeaseAcquired {
                    lease: ResourceLease {
                        lease_id: ResourceLeaseId::new(),
                        resource: resource.clone(),
                        holder_task_id: holder,
                        issued_at_ms: 3,
                        expires_at_ms: 100,
                    },
                },
            ))
            .unwrap();
        projector
            .apply(&event(
                4,
                claimant,
                None,
                DomainEvent::ResourceLeaseConflict {
                    resource,
                    holder_task_id: holder,
                    claimant_task_id: claimant,
                },
            ))
            .unwrap();
        let item = &projector.attention_inbox().items[0];
        assert_eq!(item.key.task_id, claimant);
        assert_eq!(item.key.reason, AttentionReason::Conflict);
        assert!(projector.task(claimant).unwrap().blocking_reason.is_some());
    }

    #[test]
    fn review_only_replay_never_becomes_runnable() {
        let task_id = TaskId::new();
        let operation_id = OperationId::new();
        let mut projector = OrchestrationProjector::default();
        task(&mut projector, task_id, 1);
        projector
            .apply(&event(
                2,
                task_id,
                Some(operation_id),
                DomainEvent::OperationProposed {
                    revision: 1,
                    task_contract: None,
                    kind: OperationKind::Other("opaque".into()),
                    action: OperationAction::Opaque {
                        kind: "test".into(),
                        payload_digest: "0".repeat(64),
                    },
                    summary: "test".into(),
                    risk: RiskClass::ReadOnly,
                    required_capabilities: Vec::new(),
                },
            ))
            .unwrap();
        let proposal = projector
            .propose_replay(
                task_id,
                operation_id,
                true,
                vec![ReplayPrecondition {
                    name: "cwd".into(),
                    expected_digest: "a".into(),
                    actual_digest: "a".into(),
                    matches: true,
                }],
            )
            .unwrap();
        assert!(!proposal.runnable);
        assert!(proposal.requires_permission_broker);
    }

    #[test]
    fn unreconciled_process_identity_becomes_unknown_execution() {
        let task_id = TaskId::new();
        let operation_id = OperationId::new();
        let terminal_id = TerminalId::new();
        let mut projector = OrchestrationProjector::default();
        task(&mut projector, task_id, 1);
        projector
            .apply(&event(
                2,
                task_id,
                Some(operation_id),
                DomainEvent::TerminalOpened {
                    terminal_id,
                    command: TerminalCommand {
                        program: "sleep".into(),
                        args: vec!["60".into()],
                        cwd: None,
                        env: BTreeMap::new(),
                    },
                    size: hyper_term_protocol::TerminalSize::default(),
                    process: Some(hyper_term_protocol::TaskProcessIdentity {
                        terminal_id,
                        operation_id,
                        process_id: 42,
                        start_token: "a".repeat(64),
                        registered_at_ms: 2,
                    }),
                },
            ))
            .unwrap();
        assert_eq!(projector.unreconciled_processes().len(), 1);
        projector
            .apply(&event(
                3,
                task_id,
                Some(operation_id),
                DomainEvent::TaskProcessReconciled {
                    terminal_id,
                    outcome: TaskControlState::UnknownExecution,
                },
            ))
            .unwrap();
        assert!(projector.unreconciled_processes().is_empty());
        assert_eq!(
            projector.task(task_id).unwrap().control_state,
            TaskControlState::UnknownExecution
        );
        assert_eq!(
            projector.attention_inbox().items[0].key.reason,
            AttentionReason::UnknownExecution
        );
    }
}
