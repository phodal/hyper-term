use std::path::{Component, Path};

use hyper_term_protocol::{
    AttachmentKind, AttentionInbox, AttentionKey, DomainEvent, EvidenceBundle, EvidenceBundleId,
    EvidenceBundleManifest, LedgerEntry, LedgerReadModel, LedgerSearchQuery, LedgerViewKind,
    MAX_ATTACHMENT_BYTES, MAX_TASK_ATTACHMENTS, MAX_TASK_CONTRACT_TEXT_BYTES,
    ModelDisclosureReceipt, NewEvent, ORCHESTRATION_SCHEMA_VERSION, ReplayPrecondition,
    ReplayProposal, ResolvedAttachmentReceipt, ResourceKey, ResourceLease, ResourceLeaseId,
    TaskContract, TaskContractBinding, TaskContractDraft, TaskContractId, TaskControlCommand,
    TaskControlResult, TaskControlVerb, TaskGraph, TaskId,
};
use sha2::{Digest, Sha256};

use super::*;

const MAX_RESOURCE_LEASE_MS: u64 = 60 * 60 * 1_000;

impl DaemonState {
    pub fn record_task_contract(
        &self,
        task_id: TaskId,
        expected_revision: Option<u64>,
        draft: TaskContractDraft,
    ) -> Result<TaskContract, DaemonError> {
        self.require_task(task_id)?;
        validate_contract_draft(&draft)?;
        let resolved_attachments = draft
            .attachments
            .iter()
            .map(|reference| self.resolve_attachment(reference))
            .collect::<Result<Vec<_>, _>>()?;
        let (contract_id, revision) = {
            let authority = lock(&self.inner.authority)?;
            match authority.orchestration.contract(task_id) {
                Some(current) => {
                    if expected_revision != Some(current.revision) {
                        return Err(DaemonError::StaleTaskContractRevision {
                            expected: current.revision,
                            actual: expected_revision,
                        });
                    }
                    (current.contract_id, current.revision + 1)
                }
                None => {
                    if expected_revision.is_some() {
                        return Err(DaemonError::StaleTaskContractRevision {
                            expected: 0,
                            actual: expected_revision,
                        });
                    }
                    (TaskContractId::new(), 1)
                }
            }
        };
        let mut contract = TaskContract {
            schema_version: ORCHESTRATION_SCHEMA_VERSION,
            contract_id,
            task_id,
            revision,
            digest: String::new(),
            draft,
            resolved_attachments,
        };
        contract.digest = digest_json(&contract)?;
        self.record(NewEvent {
            task_id,
            run_id: None,
            operation_id: None,
            causation_id: None,
            correlation_id: None,
            payload: DomainEvent::TaskContractRecorded {
                contract: contract.clone(),
            },
        })?;
        Ok(contract)
    }

    pub fn task_contract(&self, task_id: TaskId) -> Result<Option<TaskContract>, DaemonError> {
        self.require_task(task_id)?;
        Ok(lock(&self.inner.authority)?
            .orchestration
            .contract(task_id)
            .cloned())
    }

    pub fn record_model_disclosure(
        &self,
        task_id: TaskId,
        receipt: ModelDisclosureReceipt,
    ) -> Result<(), DaemonError> {
        self.require_current_contract_binding(task_id, &receipt.contract)?;
        let disclosed_range_bytes = receipt
            .ranges
            .iter()
            .try_fold(0_u64, |total, range| total.checked_add(range.byte_count));
        if receipt.task_id != task_id
            || receipt.schema_version != ORCHESTRATION_SCHEMA_VERSION
            || receipt.provider_id.trim().is_empty()
            || receipt.adapter_protocol.trim().is_empty()
            || !is_sha256_hex(&receipt.payload_digest)
            || receipt.ranges.len() > MAX_TASK_ATTACHMENTS
            || disclosed_range_bytes != Some(receipt.disclosed_bytes)
            || receipt.ranges.iter().any(|range| {
                range.source_kind.trim().is_empty() || !is_sha256_hex(&range.source_digest)
            })
        {
            return Err(DaemonError::InvalidModelDisclosure);
        }
        self.record(NewEvent {
            task_id,
            run_id: None,
            operation_id: None,
            causation_id: None,
            correlation_id: None,
            payload: DomainEvent::ModelDisclosureRecorded { receipt },
        })
    }

    pub fn attention_inbox(&self) -> Result<AttentionInbox, DaemonError> {
        Ok(lock(&self.inner.authority)?.orchestration.attention_inbox())
    }

    pub fn acknowledge_attention(
        &self,
        key: AttentionKey,
        acknowledged_at_ms: u64,
    ) -> Result<(), DaemonError> {
        let authority = lock(&self.inner.authority)?;
        let current = authority.orchestration.attention_inbox();
        if !current.items.iter().any(|item| item.key == key) {
            return Err(DaemonError::StaleAttentionItem);
        }
        drop(authority);
        self.record(NewEvent {
            task_id: key.task_id,
            run_id: None,
            operation_id: key.operation_id,
            causation_id: None,
            correlation_id: None,
            payload: DomainEvent::AttentionAcknowledged {
                key,
                acknowledged_at_ms,
            },
        })
    }

    pub fn control_task(
        &self,
        command: TaskControlCommand,
    ) -> Result<TaskControlResult, DaemonError> {
        let (result, current_operation_id) = {
            let authority = lock(&self.inner.authority)?;
            let task = authority
                .orchestration
                .task(command.task_id)
                .ok_or(DaemonError::TaskNotFound(command.task_id))?;
            let opaque = task
                .current_operation_id
                .and_then(|operation_id| authority.operations.get(operation_id))
                .is_some_and(|operation| {
                    operation.state == OperationState::Dispatching
                        && matches!(operation.action, OperationAction::Opaque { .. })
                });
            (
                authority.orchestration.plan_control(&command, opaque)?,
                task.current_operation_id,
            )
        };

        match command.verb {
            TaskControlVerb::Interrupt => {
                self.interrupt_task_terminals(command.task_id)?;
            }
            TaskControlVerb::TakeOver => {
                self.revoke_task_input_leases(command.task_id)?;
            }
            TaskControlVerb::Abort => {
                self.abort_task_terminals(command.task_id)?;
            }
            TaskControlVerb::Steer | TaskControlVerb::Pause | TaskControlVerb::Resume => {}
        }

        self.record(NewEvent {
            task_id: command.task_id,
            run_id: None,
            operation_id: current_operation_id,
            causation_id: None,
            correlation_id: None,
            payload: DomainEvent::TaskControlApplied {
                command,
                result: result.clone(),
            },
        })?;
        Ok(result)
    }

    pub fn acquire_resource_lease(
        &self,
        task_id: TaskId,
        expected_task_revision: u64,
        resource: ResourceKey,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<ResourceLease, DaemonError> {
        validate_resource(&resource)?;
        if ttl_ms == 0 || ttl_ms > MAX_RESOURCE_LEASE_MS {
            return Err(DaemonError::InvalidResourceLease);
        }
        let holder = {
            let authority = lock(&self.inner.authority)?;
            let task = authority
                .orchestration
                .task(task_id)
                .ok_or(DaemonError::TaskNotFound(task_id))?;
            if task.revision != expected_task_revision {
                return Err(DaemonError::StaleTaskRevision {
                    expected: task.revision,
                    actual: expected_task_revision,
                });
            }
            authority
                .orchestration
                .live_lease_for(&resource, now_ms)
                .map(|lease| lease.holder_task_id)
        };
        if let Some(holder_task_id) = holder {
            self.record(NewEvent {
                task_id,
                run_id: None,
                operation_id: None,
                causation_id: None,
                correlation_id: None,
                payload: DomainEvent::ResourceLeaseConflict {
                    resource,
                    holder_task_id,
                    claimant_task_id: task_id,
                },
            })?;
            return Err(DaemonError::ResourceConflict { holder_task_id });
        }
        let lease = ResourceLease {
            lease_id: ResourceLeaseId::new(),
            resource,
            holder_task_id: task_id,
            issued_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl_ms),
        };
        self.record(NewEvent {
            task_id,
            run_id: None,
            operation_id: None,
            causation_id: None,
            correlation_id: None,
            payload: DomainEvent::ResourceLeaseAcquired {
                lease: lease.clone(),
            },
        })?;
        Ok(lease)
    }

    pub fn release_resource_lease(
        &self,
        task_id: TaskId,
        lease_id: ResourceLeaseId,
        reason: String,
    ) -> Result<(), DaemonError> {
        self.record(NewEvent {
            task_id,
            run_id: None,
            operation_id: None,
            causation_id: None,
            correlation_id: None,
            payload: DomainEvent::ResourceLeaseReleased { lease_id, reason },
        })
    }

    pub fn declare_task_dependency(
        &self,
        task_id: TaskId,
        dependency_task_id: TaskId,
    ) -> Result<(), DaemonError> {
        if task_id == dependency_task_id {
            return Err(DaemonError::InvalidTaskDependency);
        }
        self.record(NewEvent {
            task_id,
            run_id: None,
            operation_id: None,
            causation_id: None,
            correlation_id: None,
            payload: DomainEvent::TaskDependencyDeclared { dependency_task_id },
        })
    }

    pub fn task_graph(&self) -> Result<TaskGraph, DaemonError> {
        Ok(lock(&self.inner.authority)?.orchestration.task_graph())
    }

    pub fn ledger_read_model(&self, view: LedgerViewKind) -> Result<LedgerReadModel, DaemonError> {
        Ok(lock(&self.inner.authority)?
            .orchestration
            .ledger_read_model(view))
    }

    pub fn search_ledger(
        &self,
        query: &LedgerSearchQuery,
    ) -> Result<Vec<LedgerEntry>, DaemonError> {
        if query.limit == 0 || query.text.len() > 4096 || query.caller_visible_tasks.len() > 256 {
            return Err(DaemonError::InvalidLedgerQuery);
        }
        Ok(lock(&self.inner.authority)?.orchestration.search(query))
    }

    pub fn export_evidence_bundle(&self, task_id: TaskId) -> Result<EvidenceBundle, DaemonError> {
        self.require_task(task_id)?;
        let authority = lock(&self.inner.authority)?;
        let mut read_model = authority
            .orchestration
            .ledger_read_model(LedgerViewKind::EvidenceBundle);
        read_model.entries.retain(|entry| entry.task_id == task_id);
        read_model
            .disclosures
            .retain(|receipt| receipt.task_id == task_id);
        read_model
            .tasks
            .tasks
            .retain(|task| task.task_id == task_id);
        read_model.tasks.digest = digest_json(&(
            read_model.tasks.schema_version,
            read_model.tasks.source_sequence,
            &read_model.tasks.tasks,
        ))?;
        read_model.digest = digest_json(&(
            read_model.schema_version,
            read_model.source_sequence,
            read_model.view,
            &read_model.entries,
            &read_model.disclosures,
            &read_model.tasks,
        ))?;
        drop(authority);

        let mut bundle = EvidenceBundle {
            manifest: EvidenceBundleManifest {
                schema_version: ORCHESTRATION_SCHEMA_VERSION,
                bundle_id: EvidenceBundleId::new(),
                task_id,
                digest: String::new(),
                included_categories: vec![
                    "ledger_entries".into(),
                    "model_disclosures".into(),
                    "task_graph".into(),
                ],
                excluded_categories: vec![
                    "shell_tokens".into(),
                    "credentials".into(),
                    "executable_replay".into(),
                ],
                redacted: true,
            },
            read_model,
        };
        bundle.manifest.digest = evidence_bundle_digest(&bundle)?;
        Ok(bundle)
    }

    pub fn verify_evidence_bundle(bundle: &EvidenceBundle) -> Result<bool, DaemonError> {
        if bundle.manifest.schema_version != ORCHESTRATION_SCHEMA_VERSION
            || !bundle.manifest.redacted
            || bundle.read_model.tasks.tasks.len() != 1
            || bundle.manifest.task_id != bundle.read_model.tasks.tasks[0].task_id
            || bundle
                .read_model
                .entries
                .iter()
                .any(|entry| entry.task_id != bundle.manifest.task_id)
            || bundle
                .read_model
                .disclosures
                .iter()
                .any(|receipt| receipt.task_id != bundle.manifest.task_id)
        {
            return Ok(false);
        }
        Ok(bundle.manifest.digest == evidence_bundle_digest(bundle)?)
    }

    pub fn propose_safe_replay(
        &self,
        task_id: TaskId,
        operation_id: OperationId,
        review_only: bool,
        preconditions: Vec<ReplayPrecondition>,
    ) -> Result<ReplayProposal, DaemonError> {
        if preconditions.len() > 64 {
            return Err(DaemonError::InvalidReplayProposal);
        }
        Ok(lock(&self.inner.authority)?.orchestration.propose_replay(
            task_id,
            operation_id,
            review_only,
            preconditions,
        )?)
    }

    pub(super) fn reconcile_orchestration_leases(&self) -> Result<(), DaemonError> {
        let processes = lock(&self.inner.authority)?
            .orchestration
            .unreconciled_processes();
        for (task_id, terminal_id, operation_id) in processes {
            self.record(NewEvent {
                task_id,
                run_id: None,
                operation_id: Some(operation_id),
                causation_id: None,
                correlation_id: None,
                payload: DomainEvent::TaskProcessReconciled {
                    terminal_id,
                    outcome: hyper_term_protocol::TaskControlState::UnknownExecution,
                },
            })?;
        }
        let expired = lock(&self.inner.authority)?
            .orchestration
            .expired_leases(now_ms()?);
        for (task_id, lease_id) in expired {
            self.release_resource_lease(
                task_id,
                lease_id,
                "expired during daemon recovery".into(),
            )?;
        }
        Ok(())
    }

    fn resolve_attachment(
        &self,
        reference: &hyper_term_protocol::AttachmentReference,
    ) -> Result<ResolvedAttachmentReceipt, DaemonError> {
        match reference.kind {
            AttachmentKind::File | AttachmentKind::Symbol | AttachmentKind::Diff => {
                let path = Path::new(&reference.locator);
                if !path.is_absolute()
                    || path.components().any(|component| {
                        matches!(component, Component::ParentDir | Component::CurDir)
                    })
                {
                    return Err(DaemonError::UnsafeAttachmentPath);
                }
                let metadata = fs::symlink_metadata(path)?;
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    return Err(DaemonError::UnsafeAttachmentPath);
                }
                if metadata.len() > MAX_ATTACHMENT_BYTES {
                    return Err(DaemonError::AttachmentTooLarge(metadata.len()));
                }
                let bytes = fs::read(path)?;
                let digest = sha256_hex(&bytes);
                if reference
                    .expected_digest
                    .as_ref()
                    .is_some_and(|expected| expected != &digest)
                {
                    return Err(DaemonError::AttachmentDigestMismatch);
                }
                Ok(ResolvedAttachmentReceipt {
                    reference: reference.clone(),
                    content_digest: digest,
                    disclosed_bytes: bytes.len() as u64,
                    estimated_tokens: (bytes.len() as u64).div_ceil(4),
                    redacted_ranges: 0,
                })
            }
            AttachmentKind::HumanShellCommand => {
                let command_id = uuid::Uuid::parse_str(&reference.locator)
                    .map(hyper_term_protocol::HumanShellCommandId::from_uuid)
                    .map_err(|_| DaemonError::InvalidAttachmentReference)?;
                let authority = lock(&self.inner.authority)?;
                let receipt = authority
                    .orchestration
                    .human_command(command_id)
                    .ok_or(DaemonError::InvalidAttachmentReference)?;
                Ok(ResolvedAttachmentReceipt {
                    reference: reference.clone(),
                    content_digest: receipt.transcript.content_digest.clone(),
                    disclosed_bytes: receipt
                        .transcript
                        .end_byte
                        .saturating_sub(receipt.transcript.start_byte),
                    estimated_tokens: receipt
                        .transcript
                        .end_byte
                        .saturating_sub(receipt.transcript.start_byte)
                        .div_ceil(4),
                    redacted_ranges: 0,
                })
            }
            AttachmentKind::ArtifactRevision => {
                let digest = reference
                    .expected_digest
                    .clone()
                    .filter(|value| value.len() == 64)
                    .ok_or(DaemonError::InvalidAttachmentReference)?;
                Ok(ResolvedAttachmentReceipt {
                    reference: reference.clone(),
                    content_digest: digest,
                    disclosed_bytes: 0,
                    estimated_tokens: 0,
                    redacted_ranges: 0,
                })
            }
        }
    }

    pub(super) fn require_current_contract_binding(
        &self,
        task_id: TaskId,
        binding: &TaskContractBinding,
    ) -> Result<TaskContract, DaemonError> {
        let authority = lock(&self.inner.authority)?;
        let current = authority
            .orchestration
            .contract(task_id)
            .ok_or(DaemonError::TaskContractMissing(task_id))?;
        if current.contract_id != binding.contract_id
            || current.revision != binding.contract_revision
            || current.digest != binding.contract_digest
        {
            return Err(DaemonError::StaleTaskContractBinding);
        }
        Ok(current.clone())
    }

    pub(super) fn require_operation_contract(
        &self,
        operation: &hyper_term_core::OperationRecord,
    ) -> Result<(), DaemonError> {
        if let Some(binding) = &operation.task_contract {
            self.require_current_contract_binding(operation.task_id, binding)?;
        }
        Ok(())
    }

    fn task_terminal_ids(&self, task_id: TaskId) -> Result<Vec<TerminalId>, DaemonError> {
        Ok(lock(&self.inner.terminal_contexts)?
            .iter()
            .filter_map(|(terminal_id, context)| match context {
                TerminalContext::Operation(operation) if operation.task_id == task_id => {
                    Some(*terminal_id)
                }
                TerminalContext::Operation(_) | TerminalContext::UserShell => None,
            })
            .collect())
    }

    fn interrupt_task_terminals(&self, task_id: TaskId) -> Result<(), DaemonError> {
        for terminal_id in self.task_terminal_ids(task_id)? {
            self.inner.terminals.get(terminal_id)?.interrupt()?;
        }
        Ok(())
    }

    fn revoke_task_input_leases(&self, task_id: TaskId) -> Result<(), DaemonError> {
        let terminal_ids = self.task_terminal_ids(task_id)?;
        lock(&self.inner.input_leases)?
            .retain(|terminal_id, _| !terminal_ids.contains(terminal_id));
        Ok(())
    }

    fn abort_task_terminals(&self, task_id: TaskId) -> Result<(), DaemonError> {
        for terminal_id in self.task_terminal_ids(task_id)? {
            self.inner.terminals.close(terminal_id)?;
        }
        self.revoke_task_input_leases(task_id)
    }
}

fn validate_contract_draft(draft: &TaskContractDraft) -> Result<(), DaemonError> {
    let total_text = draft.goal.len()
        + draft.scope.iter().map(String::len).sum::<usize>()
        + draft.constraints.iter().map(String::len).sum::<usize>()
        + draft
            .definition_of_done
            .iter()
            .map(String::len)
            .sum::<usize>();
    if draft.goal.trim().is_empty()
        || total_text > MAX_TASK_CONTRACT_TEXT_BYTES
        || draft.attachments.len() > MAX_TASK_ATTACHMENTS
        || draft.requested_capabilities.len() > 128
    {
        return Err(DaemonError::InvalidTaskContract);
    }
    Ok(())
}

fn validate_resource(resource: &ResourceKey) -> Result<(), DaemonError> {
    if resource.kind.is_empty()
        || resource.kind.len() > 64
        || resource.identity.is_empty()
        || resource.identity.len() > 4096
    {
        return Err(DaemonError::InvalidResourceLease);
    }
    Ok(())
}

fn digest_json(value: &impl serde::Serialize) -> Result<String, DaemonError> {
    Ok(sha256_hex(
        &serde_json::to_vec(value).map_err(|_| DaemonError::InvalidTaskContract)?,
    ))
}

fn evidence_bundle_digest(bundle: &EvidenceBundle) -> Result<String, DaemonError> {
    digest_json(&(
        bundle.manifest.schema_version,
        bundle.manifest.bundle_id,
        bundle.manifest.task_id,
        &bundle.manifest.included_categories,
        &bundle.manifest.excluded_categories,
        bundle.manifest.redacted,
        &bundle.read_model,
    ))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .as_bytes()
            .iter()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}
