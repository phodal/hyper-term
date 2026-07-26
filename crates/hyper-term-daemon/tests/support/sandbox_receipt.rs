use hyper_term_protocol::{
    DomainEvent, EventEnvelope, OperationId, SandboxExecutionClass, SandboxProfileId,
};

pub(super) fn assert_terminal_receipt(
    events: &str,
    operation_id: OperationId,
    operation_revision: u64,
) {
    let receipt = events
        .lines()
        .filter_map(|line| serde_json::from_str::<EventEnvelope>(line).ok())
        .find_map(|event| match event.payload {
            DomainEvent::SandboxReceiptRecorded { receipt, .. } => Some(receipt),
            _ => None,
        })
        .expect("sandbox receipt evidence");
    assert_eq!(receipt.operation_id, Some(operation_id));
    assert_eq!(receipt.operation_revision, Some(operation_revision));
    assert_eq!(receipt.driver.as_deref(), Some("terminal"));
    assert_eq!(receipt.backend_version.as_deref(), Some("seatbelt-v1"));
    assert_eq!(
        receipt.approval_correlation.as_deref().map(str::len),
        Some(64)
    );
    assert_eq!(
        receipt.execution_class,
        Some(SandboxExecutionClass::Transparent)
    );
    assert_eq!(
        receipt
            .resource_summary
            .as_ref()
            .map(|summary| &summary.limits),
        Some(&hyper_term_protocol::SandboxResourceLimits::default())
    );
    assert_eq!(
        receipt
            .network_summary
            .as_ref()
            .map(|summary| &summary.policy),
        Some(&hyper_term_protocol::SandboxNetworkPolicy::Offline)
    );

    let profile = events
        .lines()
        .filter_map(|line| serde_json::from_str::<EventEnvelope>(line).ok())
        .find_map(|event| match event.payload {
            DomainEvent::SandboxProfileCompiled { compiled, .. } => Some(compiled.profile),
            _ => None,
        })
        .expect("compiled sandbox profile evidence");
    assert_eq!(profile.profile_id, SandboxProfileId::AgentReadOnly);
    assert_eq!(profile.profile_revision, 1);
}
