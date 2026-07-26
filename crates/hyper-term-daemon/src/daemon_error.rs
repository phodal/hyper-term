use super::*;

impl DaemonError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::TaskNotFound(_) => "task_not_found",
            Self::OperationNotFound(_) => "operation_not_found",
            Self::OperationTaskMismatch { .. } => "operation_task_mismatch",
            Self::StaleOperationRevision { .. } => "stale_operation_revision",
            Self::OperationNotWaiting(_) => "operation_not_waiting",
            Self::OperationNotAuthorized(_) => "operation_not_authorized",
            Self::OperationNotDispatching(_) => "operation_not_dispatching",
            Self::ActionKindMismatch
            | Self::InvalidMcpServerLaunch
            | Self::InvalidLocalMcpToolCall
            | Self::InvalidRemoteMcpConnect
            | Self::InvalidRemoteMcpToolCall
            | Self::UnsupportedTerminalAction
            | Self::GenericDispatchRequiresOpaqueAction
            | Self::ArtifactAcceptanceRequiresGenUiCompile => "unsupported_action",
            Self::ArtifactNotActive(_) => "artifact_not_active",
            Self::ArtifactNotInHistory(_) => "artifact_not_in_history",
            Self::ArtifactBaseNotCurrent { .. } => "artifact_base_not_current",
            Self::ArtifactStore(_) => "artifact_error",
            Self::SandboxWorkingDirectoryRequired
            | Self::InvalidSandboxWorkingDirectory { .. }
            | Self::WorkspaceInsideDaemonState => "invalid_sandbox_workspace",
            Self::SandboxAuthorizationMissing(_)
            | Self::SandboxAuthorizationAlreadyExists(_)
            | Self::UnenforcedSandboxBackend
            | Self::IsolatedTaskCapabilityRequired
            | Self::IsolatedRunnerPolicyMismatch
            | Self::IsolatedTaskRequiresVmDispatch
            | Self::IsolatedResultAlreadyExists(_)
            | Self::IsolatedResultMissing(_)
            | Self::IsolatedResultHasPendingAcceptance(_)
            | Self::InvalidIsolatedResultStore
            | Self::InvalidIsolatedResultPath
            | Self::IsolatedResultDigestMismatch
            | Self::UnsupportedIsolatedAcceptance
            | Self::IsolatedAcceptanceMissing(_)
            | Self::IsolatedAcceptanceAlreadyExists(_)
            | Self::InvalidIsolatedAcceptanceStore
            | Self::IsolatedAcceptanceMismatch
            | Self::IsolatedWorktree(_)
            | Self::LimaRunner(_)
            | Self::WorkspaceApply(_)
            | Self::Sandbox(_)
            | Self::SandboxLease(_) => "sandbox_error",
            Self::InvalidBoundedText { .. }
            | Self::InvalidResultDigest
            | Self::InconsistentOperationOutcome
            | Self::InvalidBrokeredMcpDigest
            | Self::BrokeredMcpArgumentsTooLarge(_)
            | Self::BrokeredMcpBindingMismatch
            | Self::BrokeredMcpReplayMismatch
            | Self::InvalidAgentCapabilityPolicy
            | Self::AgentCapabilityBindingMismatch
            | Self::AgentCapabilityStatePoisoned
            | Self::InvalidLocalMcpRuntimeReceipt
            | Self::InvalidLocalMcpToolCallReceipt
            | Self::LocalMcpRuntimeNotRecorded
            | Self::InvalidRemoteMcpRuntimeReceipt
            | Self::InvalidRemoteMcpToolCallReceipt
            | Self::RemoteMcpRuntimeNotRecorded
            | Self::UnsafeOperationEnvironment(_)
            | Self::EmptyMessage
            | Self::MessageTooLarge(_)
            | Self::ExternalMessageIdTooLarge
            | Self::InvalidAgentProjection(_)
            | Self::InvalidTaskContract
            | Self::TaskContractMissing(_)
            | Self::StaleTaskContractRevision { .. }
            | Self::StaleTaskContractBinding
            | Self::AskContractCannotProposeOperation
            | Self::DriveIntentUnavailable
            | Self::RunContractRequiresExactShellOperation
            | Self::RunContractAlreadyDispatched
            | Self::TaskContractCapabilityWidening
            | Self::UnsafeAttachmentPath
            | Self::AttachmentTooLarge(_)
            | Self::AttachmentDigestMismatch
            | Self::InvalidAttachmentReference
            | Self::InvalidModelDisclosure
            | Self::StaleAttentionItem
            | Self::StaleTaskRevision { .. }
            | Self::InvalidResourceLease
            | Self::ResourceConflict { .. }
            | Self::InvalidTaskDependency
            | Self::InvalidLedgerQuery
            | Self::InvalidReplayProposal => "invalid_request",
            Self::InputLeaseHeld(_) => "input_lease_held",
            Self::InputLeaseMissing(_) | Self::InputLeaseMismatch(_) => "input_lease_mismatch",
            Self::ClientIdentityMismatch => "client_identity_mismatch",
            Self::HelloRequired | Self::DuplicateHello => "protocol_error",
            Self::UnsafeSocketPath(_) | Self::SocketInUse(_) => "socket_error",
            _ => "daemon_error",
        }
    }
}

impl From<ArtifactStoreError> for DaemonError {
    fn from(error: ArtifactStoreError) -> Self {
        Self::ArtifactStore(error.to_string())
    }
}
