//! Bounded JSON contracts projected by the Rust Agent gateway.
//!
//! These types describe untrusted wire data only. They never execute commands,
//! read files, or own UI state; `main.zig` validates and projects them into the
//! Native SDK model.

const std = @import("std");

pub const AttentionSession = struct {
    session_id: u16,
    provider: []const u8,
    status: []const u8,
    document_revision: u64,
};

pub const AttentionResponse = struct {
    sessions: []const AttentionSession,
    inbox: AttentionInbox,
};

pub const AttentionKey = struct {
    task_id: []const u8,
    operation_id: ?[]const u8 = null,
    operation_revision: u64,
    reason: []const u8,
    resource: ?[]const u8 = null,
};

pub const AttentionItem = struct {
    key: AttentionKey,
    severity: []const u8,
    action: []const u8,
    risk: []const u8,
    created_sequence: u64,
    redacted_title: []const u8,
    redacted_summary: []const u8,
    acknowledged_at_ms: ?u64 = null,
};

pub const AttentionInbox = struct {
    schema_version: u16,
    source_sequence: u64,
    digest: []const u8,
    items: []const AttentionItem,
};

pub const ExecutionContextReceipt = struct {
    schema_version: u16,
    context_id: []const u8,
    context_revision: u64,
    mode: []const u8,
    context_digest: []const u8,
    environment_digest: []const u8,
    clear_inherited: bool,
    bindings: []const std.json.Value = &.{},
    credential_bindings: []const std.json.Value = &.{},
};

pub const ExecutionContextEvent = struct {
    event_id: []const u8,
    task_id: ?[]const u8 = null,
    operation_id: ?[]const u8 = null,
    causation_id: ?[]const u8 = null,
    correlation_id: ?[]const u8 = null,
    payload: struct {
        type: []const u8,
        context: struct {
            provider_id: []const u8,
            protocol: []const u8,
            thread_id: []const u8,
            receipts: []const ExecutionContextReceipt,
        },
    },
};

pub const Failure = struct {
    stage: []const u8,
    kind: []const u8,
    recovery: []const u8,
    authority: []const u8,
    retryable: bool,
    operation_id: ?[]const u8 = null,
    message: []const u8,
};

pub const BuildIdentity = struct {
    version: []const u8,
    source_commit: []const u8,
};

pub const ConfigChoice = struct {
    value: []const u8,
    name: []const u8,
};

pub const ConfigOption = struct {
    id: []const u8,
    name: []const u8,
    kind: std.json.Value,
    choices: []const ConfigChoice = &.{},
};

pub const Command = struct {
    name: []const u8,
    description: ?[]const u8 = null,
};

pub const SessionInfo = struct {
    title: ?[]const u8 = null,
};

pub const Usage = struct {
    used: u64,
    size: u64,
};

pub const Capabilities = struct {
    session_info: SessionInfo = .{},
    usage: ?Usage = null,
    config_options: []const ConfigOption = &.{},
    available_commands: []const Command = &.{},
};

pub const PatchOperation = struct {
    type: []const u8,
    block_id: ?[]const u8 = null,
    text: ?[]const u8 = null,
};

pub const Patch = struct {
    stream_sequence: u64,
    base_revision: u64,
    target_revision: u64,
    operations: []const PatchOperation,
};

pub const Goal = struct {
    objective: []const u8,
    status: []const u8,
    token_budget: ?i64 = null,
    tokens_used: i64 = 0,
    time_used_seconds: i64 = 0,
};

pub const StreamFrame = struct {
    type: []const u8,
    task_id: ?[]const u8 = null,
    build: ?BuildIdentity = null,
    status: ?[]const u8 = null,
    @"error": ?[]const u8 = null,
    failure: ?Failure = null,
    history_restored: ?bool = null,
    pending_operation_id: ?[]const u8 = null,
    document_revision: ?u64 = null,
    capabilities: Capabilities = .{},
    goal: ?Goal = null,
    patch: ?Patch = null,
    target_revision: ?u64 = null,
    reason: ?[]const u8 = null,
};

pub const ToolContent = struct {
    type: []const u8,
    text: ?[]const u8 = null,
    path: ?[]const u8 = null,
    patch: ?[]const u8 = null,
    added_lines: ?u32 = null,
    removed_lines: ?u32 = null,
    terminal_id: ?[]const u8 = null,
    kind: ?[]const u8 = null,
    mime_type: ?[]const u8 = null,
    uri: ?[]const u8 = null,
    name: ?[]const u8 = null,
    byte_count: ?u64 = null,
    encoded_bytes: ?u64 = null,
};

pub const ToolLocation = struct {
    path: []const u8,
    line: ?u32 = null,
};

pub const ToolCall = struct {
    tool_call_id: []const u8,
    title: []const u8,
    kind: []const u8,
    status: []const u8,
    content: []const ToolContent,
    locations: []const ToolLocation,
    raw_input: ?[]const u8 = null,
    raw_output: ?[]const u8 = null,
};

pub const PlanEntry = struct {
    content: []const u8,
    priority: []const u8,
    status: []const u8,
};

pub const ApprovalActionDetail = struct {
    type: []const u8,
    program: ?[]const u8 = null,
    argv: []const []const u8 = &.{},
    cwd: ?[]const u8 = null,
    environment_keys: []const []const u8 = &.{},
    server_id: ?[]const u8 = null,
    executable: ?[]const u8 = null,
    executable_sha256: ?[]const u8 = null,
    argument_count: ?u16 = null,
    arguments_digest: ?[]const u8 = null,
    working_directory: ?[]const u8 = null,
    sandbox_profile_digest: ?[]const u8 = null,
    tool_name: ?[]const u8 = null,
    runtime_identity_digest: ?[]const u8 = null,
    catalog_digest: ?[]const u8 = null,
    tool_contract_digest: ?[]const u8 = null,
    canonical_arguments_preview: ?[]const u8 = null,
    arguments_bytes: ?u32 = null,
    arguments_truncated: ?bool = null,
    proposal_digest: ?[]const u8 = null,
    method: ?[]const u8 = null,
    allow_once_available: ?bool = null,
    endpoint: ?[]const u8 = null,
    endpoint_identity_digest: ?[]const u8 = null,
    oauth_resource: ?[]const u8 = null,
    auth_audience: ?[]const u8 = null,
    requested_scopes: []const []const u8 = &.{},
    credential_binding_id: ?[]const u8 = null,
    tool_call_budget: ?u16 = null,
    output_budget_bytes: ?u64 = null,
    wall_time_budget_ms: ?u64 = null,
    kind: ?[]const u8 = null,
    payload_digest: ?[]const u8 = null,
};

pub const BoundApprovalDetail = struct {
    detail: struct {
        schema_version: u16,
        operation_id: []const u8,
        operation_revision: u64,
        action_digest: []const u8,
        action: ApprovalActionDetail,
        risk: []const u8,
        effective_capabilities: []const []const u8 = &.{},
        opaque_effect: bool,
    },
    detail_digest: []const u8,
};

pub const Block = struct {
    schema_version: u16 = 0,
    block_id: ?[]const u8 = null,
    block_revision: u64 = 0,
    kind: []const u8,
    render_slot: ?[]const u8 = null,
    trust_class: ?[]const u8 = null,
    lifecycle: ?[]const u8 = null,
    attention: ?[]const u8 = null,
    payload: struct {
        type: []const u8,
        title: ?[]const u8 = null,
        role: ?[]const u8 = null,
        text: ?[]const u8 = null,
        operation_id: ?[]const u8 = null,
        operation_revision: ?u64 = null,
        approval: ?BoundApprovalDetail = null,
        kind: ?std.json.Value = null,
        summary: ?[]const u8 = null,
        executor: ?[]const u8 = null,
        succeeded: ?bool = null,
        outcome: ?[]const u8 = null,
        result_digest: ?[]const u8 = null,
        risk: ?[]const u8 = null,
        state: ?[]const u8 = null,
        required_capabilities: ?[]const []const u8 = null,
        prompt: ?[]const u8 = null,
        options: ?[]const []const u8 = null,
        decision: ?[]const u8 = null,
        terminal_id: ?[]const u8 = null,
        command: ?[]const u8 = null,
        byte_count: ?u64 = null,
        exit_code: ?u32 = null,
        code: ?[]const u8 = null,
        message: ?[]const u8 = null,
        contract: ?struct {
            schema_version: u16,
            contract_id: []const u8,
            task_id: []const u8,
            revision: u64,
            digest: []const u8,
            draft: struct {
                intent: []const u8,
                goal: []const u8,
            },
        } = null,
        receipt: ?struct {
            command_id: []const u8,
            task_id: []const u8,
            command_digest: []const u8,
            command: []const u8,
            cwd: []const u8,
            exit_code: ?i32 = null,
            started_at_ms: u64,
            finished_at_ms: u64,
        } = null,
        artifact: ?struct {
            artifact_id: []const u8,
            source_revision: u64,
            entrypoint: []const u8,
            content_digest: []const u8,
            compiler: struct {
                name: []const u8,
                version: []const u8,
            },
        } = null,
        call: ?ToolCall = null,
        entries: ?[]const PlanEntry = null,
    },
};

pub const Snapshot = struct {
    session_id: ?u8 = null,
    task_id: ?[]const u8 = null,
    build: ?BuildIdentity = null,
    status: []const u8,
    @"error": ?[]const u8 = null,
    failure: ?Failure = null,
    history_restored: bool = false,
    pending_operation_id: ?[]const u8 = null,
    capabilities: Capabilities = .{},
    goal: ?Goal = null,
    context: ?ExecutionContextEvent = null,
    document: struct {
        revision: u64 = 0,
        blocks: []const Block,
    },
};

pub const CapabilitiesResponse = struct {
    session_id: u8,
    capabilities: Capabilities,
};

pub const Tier2File = struct {
    kind: []const u8,
    path: []const u8,
    bytes: u64,
};

pub const Tier2Acceptance = struct {
    operation_id: []const u8,
    operation_revision: u64,
    state: []const u8,
};

pub const Tier2Result = struct {
    source_operation_id: []const u8,
    changed_bytes: u64,
    changed_files: []const Tier2File,
    acceptance: ?Tier2Acceptance = null,
};

pub const Tier2Results = struct {
    results: []const Tier2Result,
};

pub const Tier2PreviewHunk = struct {
    patch: []const u8,
    truncated: bool = false,
};

pub const Tier2PreviewChange = struct {
    target_path: []const u8,
    deleted: bool = false,
    binary: bool = false,
    base_bytes: u64 = 0,
    proposed_bytes: u64 = 0,
    proposed_digest: []const u8 = "",
    hunks: []const Tier2PreviewHunk,
    truncated: bool = false,
};

pub const Tier2Preview = struct {
    source_operation_id: []const u8,
    changes: []const Tier2PreviewChange,
    truncated: bool = false,
};

pub const ProviderStatus = struct {
    id: []const u8,
    protocol: []const u8,
    readiness: []const u8,
    containment: []const u8,
    containment_status: []const u8,
};

pub const RemoteMcpRegisteredServer = struct {
    server_id: []const u8,
    endpoint: []const u8,
    endpoint_identity_digest: []const u8,
    requested_scopes: []const []const u8 = &.{},
    credential_provider_id: ?[]const u8 = null,
};

pub const RemoteMcpRuntime = struct {
    connect: struct {
        server_id: []const u8,
    },
    server_name: []const u8,
    server_version: []const u8,
    tools: []const struct {
        name: []const u8,
    } = &.{},
};

pub const RemoteMcpStatus = struct {
    registered: []const RemoteMcpRegisteredServer,
    active: []const RemoteMcpRuntime,
};

pub const RemoteMcpOperationResponse = struct {
    state: []const u8,
    operation_id: []const u8,
    operation_revision: u64,
};

pub const LocalMcpRegisteredServer = struct {
    server_id: []const u8,
    runtime_identity_digest: []const u8,
    lifecycle: []const u8,
    credential_scope: []const u8,
};

pub const LocalMcpRuntime = struct {
    schema_version: u16,
    launch: struct {
        schema_version: u16,
        server_id: []const u8,
        lifecycle: []const u8,
        credential_scope: []const u8,
        runtime_identity_digest: []const u8,
    },
    server_name: []const u8,
    server_version: []const u8,
    runtime_identity_digest: []const u8,
    tools: []const struct {
        name: []const u8,
    } = &.{},
};

pub const LocalMcpStatus = struct {
    registered: []const LocalMcpRegisteredServer,
    active: []const LocalMcpRuntime,
};

pub const LocalMcpOperationResponse = struct {
    state: []const u8,
    operation_id: []const u8,
    operation_revision: u64,
};

test "snapshot and streaming patch contracts parse the Rust projection" {
    const snapshot_source =
        \\{
        \\  "session_id": 2,
        \\  "status": "ready",
        \\  "document": {
        \\    "revision": 4,
        \\    "blocks": [{
        \\      "block_id": "message-1",
        \\      "block_revision": 1,
        \\      "kind": "message",
        \\      "payload": {"type": "message", "role": "agent", "text": "hello"}
        \\    }]
        \\  }
        \\}
    ;
    const snapshot = try std.json.parseFromSlice(
        Snapshot,
        std.testing.allocator,
        snapshot_source,
        .{ .ignore_unknown_fields = true },
    );
    defer snapshot.deinit();
    try std.testing.expectEqual(@as(u64, 4), snapshot.value.document.revision);
    try std.testing.expectEqualStrings("hello", snapshot.value.document.blocks[0].payload.text.?);

    const frame_source =
        \\{
        \\  "type": "patch",
        \\  "document_revision": 5,
        \\  "patch": {
        \\    "stream_sequence": 9,
        \\    "base_revision": 4,
        \\    "target_revision": 5,
        \\    "operations": [{"type": "append", "block_id": "message-1", "text": " world"}]
        \\  }
        \\}
    ;
    const frame = try std.json.parseFromSlice(
        StreamFrame,
        std.testing.allocator,
        frame_source,
        .{ .ignore_unknown_fields = true },
    );
    defer frame.deinit();
    try std.testing.expectEqual(@as(u64, 9), frame.value.patch.?.stream_sequence);
    try std.testing.expectEqualStrings(" world", frame.value.patch.?.operations[0].text.?);
}
