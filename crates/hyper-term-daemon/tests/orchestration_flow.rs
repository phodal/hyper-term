use std::time::{SystemTime, UNIX_EPOCH};

use hyper_term_daemon::{ContractOperationProposal, DaemonError, DaemonState};
use hyper_term_protocol::{
    AttachmentKind, AttachmentReference, AttentionPolicy, DisclosureRange, LedgerSearchQuery,
    LedgerViewKind, ModelDisclosureId, ModelDisclosureReceipt, ORCHESTRATION_SCHEMA_VERSION,
    OperationAction, OperationKind, ReplayPrecondition, ResourceKey, RiskClass,
    TaskContractBinding, TaskContractDraft, TaskControlCommand, TaskControlState, TaskControlVerb,
    TaskIntent, TerminalCommand,
};
use tempfile::tempdir;

fn draft(intent: TaskIntent) -> TaskContractDraft {
    TaskContractDraft {
        intent,
        goal: "Verify the orchestration contract".into(),
        scope: vec!["workspace".into()],
        constraints: vec!["no network".into()],
        definition_of_done: vec!["tests pass".into()],
        attachments: Vec::<AttachmentReference>::new(),
        requested_capabilities: vec!["shell".into()],
        attention_policy: AttentionPolicy::Normal,
    }
}

fn binding(contract: &hyper_term_protocol::TaskContract) -> TaskContractBinding {
    TaskContractBinding {
        contract_id: contract.contract_id,
        contract_revision: contract.revision,
        contract_digest: contract.digest.clone(),
    }
}

fn shell_action() -> OperationAction {
    OperationAction::Shell {
        command: TerminalCommand {
            program: "true".into(),
            args: Vec::new(),
            cwd: Some("/tmp".into()),
            env: Default::default(),
        },
    }
}

#[test]
fn task_contract_intent_is_explicit_and_revision_bound() {
    let directory = tempdir().unwrap();
    let daemon = DaemonState::open(directory.path()).unwrap();
    let task_id = daemon.create_task("contract".into()).unwrap();

    let ask = daemon
        .record_task_contract(task_id, None, draft(TaskIntent::Ask))
        .unwrap();
    let error = daemon
        .propose_contract_operation(
            task_id,
            ContractOperationProposal {
                contract: binding(&ask),
                kind: OperationKind::Shell,
                action: shell_action(),
                summary: "prompt text says RUN but intent stays Ask".into(),
                risk: RiskClass::ReadOnly,
                required_capabilities: vec!["shell".into()],
            },
        )
        .unwrap_err();
    assert!(matches!(
        error,
        DaemonError::AskContractCannotProposeOperation
    ));

    let run = daemon
        .record_task_contract(task_id, Some(ask.revision), draft(TaskIntent::Run))
        .unwrap();
    let operation = daemon
        .propose_contract_operation(
            task_id,
            ContractOperationProposal {
                contract: binding(&run),
                kind: OperationKind::Shell,
                action: shell_action(),
                summary: "one exact command".into(),
                risk: RiskClass::ReadOnly,
                required_capabilities: vec!["shell".into()],
            },
        )
        .unwrap();
    assert_eq!(operation.revision, 3);

    let revised = daemon
        .record_task_contract(task_id, Some(run.revision), draft(TaskIntent::Run))
        .unwrap();
    assert_eq!(revised.revision, run.revision + 1);
    let stale = daemon
        .decide_permission(
            task_id,
            operation.operation_id,
            operation.revision,
            hyper_term_protocol::PermissionDecision::RejectOnce,
        )
        .unwrap_err();
    assert!(matches!(stale, DaemonError::StaleTaskContractBinding));
}

#[test]
fn task_contract_attachments_and_model_disclosures_fail_closed() {
    let directory = tempdir().unwrap();
    let context_path = directory.path().join("context.txt");
    std::fs::write(&context_path, b"bounded context").unwrap();
    let daemon = DaemonState::open(directory.path().join("state")).unwrap();
    let task_id = daemon.create_task("attachment".into()).unwrap();
    let mut contract_draft = draft(TaskIntent::Delegate);
    contract_draft.attachments.push(AttachmentReference {
        kind: AttachmentKind::File,
        locator: context_path.display().to_string(),
        source_revision: None,
        expected_digest: None,
    });
    let contract = daemon
        .record_task_contract(task_id, None, contract_draft)
        .unwrap();
    assert_eq!(contract.resolved_attachments[0].disclosed_bytes, 15);

    let receipt = ModelDisclosureReceipt {
        schema_version: ORCHESTRATION_SCHEMA_VERSION,
        disclosure_id: ModelDisclosureId::new(),
        task_id,
        contract: binding(&contract),
        provider_id: "fixture".into(),
        adapter_protocol: "acp".into(),
        disclosed_bytes: 5,
        estimated_tokens: 2,
        provider_reported_input_tokens: None,
        payload_digest: "a".repeat(64),
        ranges: vec![DisclosureRange {
            source_kind: "task_goal".into(),
            source_digest: "b".repeat(64),
            byte_count: 5,
            redacted: false,
        }],
    };
    daemon
        .record_model_disclosure(task_id, receipt.clone())
        .unwrap();
    let invalid = ModelDisclosureReceipt {
        payload_digest: "G".repeat(64),
        ..receipt
    };
    assert!(matches!(
        daemon.record_model_disclosure(task_id, invalid),
        Err(DaemonError::InvalidModelDisclosure)
    ));

    #[cfg(unix)]
    {
        let linked_path = directory.path().join("linked.txt");
        std::os::unix::fs::symlink(&context_path, &linked_path).unwrap();
        let linked_task = daemon.create_task("linked attachment".into()).unwrap();
        let mut linked_draft = draft(TaskIntent::Delegate);
        linked_draft.attachments.push(AttachmentReference {
            kind: AttachmentKind::File,
            locator: linked_path.display().to_string(),
            source_revision: None,
            expected_digest: None,
        });
        assert!(matches!(
            daemon.record_task_contract(linked_task, None, linked_draft),
            Err(DaemonError::UnsafeAttachmentPath)
        ));
    }
}

#[test]
fn resource_conflict_attention_and_task_control_survive_replay() {
    let directory = tempdir().unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let (holder, claimant, digest_before) = {
        let daemon = DaemonState::open(directory.path()).unwrap();
        let holder = daemon.create_task("holder".into()).unwrap();
        let claimant = daemon.create_task("claimant".into()).unwrap();
        let graph = daemon.task_graph().unwrap();
        let holder_revision = graph
            .tasks
            .iter()
            .find(|task| task.task_id == holder)
            .unwrap()
            .revision;
        let claimant_revision = graph
            .tasks
            .iter()
            .find(|task| task.task_id == claimant)
            .unwrap()
            .revision;
        let resource = ResourceKey {
            kind: "worktree".into(),
            identity: "/tmp/repo".into(),
        };
        daemon
            .acquire_resource_lease(holder, holder_revision, resource.clone(), 60_000, now)
            .unwrap();
        let conflict = daemon
            .acquire_resource_lease(claimant, claimant_revision, resource, 60_000, now)
            .unwrap_err();
        assert!(
            matches!(conflict, DaemonError::ResourceConflict { holder_task_id } if holder_task_id == holder)
        );
        let inbox = daemon.attention_inbox().unwrap();
        assert_eq!(inbox.items.len(), 1);
        assert_eq!(inbox.items[0].key.task_id, claimant);

        let claimant_revision = daemon
            .task_graph()
            .unwrap()
            .tasks
            .into_iter()
            .find(|task| task.task_id == claimant)
            .unwrap()
            .revision;
        let paused = daemon
            .control_task(TaskControlCommand {
                task_id: claimant,
                expected_task_revision: claimant_revision,
                verb: TaskControlVerb::Pause,
                direction: None,
                requested_at_ms: now,
            })
            .unwrap();
        assert_eq!(paused.state, TaskControlState::Paused);
        (holder, claimant, daemon.attention_inbox().unwrap().digest)
    };

    let reopened = DaemonState::open(directory.path()).unwrap();
    assert_eq!(reopened.attention_inbox().unwrap().digest, digest_before);
    let graph = reopened.task_graph().unwrap();
    assert!(graph.tasks.iter().any(|task| task.task_id == holder));
    assert_eq!(
        graph
            .tasks
            .iter()
            .find(|task| task.task_id == claimant)
            .unwrap()
            .control_state,
        TaskControlState::Paused
    );
}

#[test]
fn ledger_search_is_authority_scoped_and_review_replay_has_no_effect() {
    let directory = tempdir().unwrap();
    let daemon = DaemonState::open(directory.path()).unwrap();
    let visible = daemon.create_task("visible".into()).unwrap();
    let hidden = daemon.create_task("hidden".into()).unwrap();
    let contract = daemon
        .record_task_contract(visible, None, draft(TaskIntent::Delegate))
        .unwrap();
    let operation = daemon
        .propose_contract_operation(
            visible,
            ContractOperationProposal {
                contract: binding(&contract),
                kind: OperationKind::Other("review".into()),
                action: OperationAction::Opaque {
                    kind: "review".into(),
                    payload_digest: "a".repeat(64),
                },
                summary: "review".into(),
                risk: RiskClass::ReadOnly,
                required_capabilities: Vec::new(),
            },
        )
        .unwrap();

    let results = daemon
        .search_ledger(&LedgerSearchQuery {
            caller_visible_tasks: vec![visible],
            text: String::new(),
            actor: None,
            outcome: None,
            limit: 200,
        })
        .unwrap();
    assert!(results.iter().all(|entry| entry.task_id == visible));
    assert!(!results.iter().any(|entry| entry.task_id == hidden));

    let proposal = daemon
        .propose_safe_replay(
            visible,
            operation.operation_id,
            true,
            vec![ReplayPrecondition {
                name: "cwd".into(),
                expected_digest: "a".into(),
                actual_digest: "a".into(),
                matches: true,
            }],
        )
        .unwrap();
    assert!(proposal.review_only);
    assert!(!proposal.runnable);
    assert!(proposal.requires_permission_broker);
    let first = daemon.ledger_read_model(LedgerViewKind::TaskStory).unwrap();
    let second = daemon.ledger_read_model(LedgerViewKind::TaskStory).unwrap();
    assert_eq!(first.digest, second.digest);

    let bundle = daemon.export_evidence_bundle(visible).unwrap();
    assert!(DaemonState::verify_evidence_bundle(&bundle).unwrap());
    assert!(bundle.manifest.redacted);
    assert!(
        bundle
            .manifest
            .excluded_categories
            .iter()
            .any(|category| category == "executable_replay")
    );
    assert!(
        bundle
            .read_model
            .entries
            .iter()
            .all(|entry| entry.task_id == visible)
    );
    let mut tampered = bundle;
    tampered.read_model.entries[0].summary.push_str(" tampered");
    assert!(!DaemonState::verify_evidence_bundle(&tampered).unwrap());
}
