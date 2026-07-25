//! Bounded Native projection for host-configured Remote MCP servers.
//!
//! Rust remains the authority for configuration, credentials, connection
//! lifecycle, catalog discovery, budgets, and permission resolution. This
//! module retains only redacted inventory and runtime status for presentation.

const std = @import("std");
const agent_wire = @import("agent_wire.zig");

pub const max_servers: usize = 8;
pub const max_server_id_bytes: usize = 64;
pub const max_endpoint_bytes: usize = 2048;
pub const max_scope_summary_bytes: usize = 1024;
pub const max_runtime_label_bytes: usize = 192;
pub const max_error_bytes: usize = 256;
pub const max_operation_id_bytes: usize = 36;

pub const CredentialSource = enum {
    none,
    host_environment,
    macos_keychain,
    linux_secret_service,
    reviewed_provider,

    pub fn label(source: CredentialSource) []const u8 {
        return switch (source) {
            .none => "No credential required",
            .host_environment => "Credential · Host environment",
            .macos_keychain => "Credential · macOS Keychain",
            .linux_secret_service => "Credential · Linux Secret Service",
            .reviewed_provider => "Credential · Reviewed provider",
        };
    }
};

pub const ServerView = struct {
    index: u8 = 0,
    server_id_storage: [max_server_id_bytes]u8 = [_]u8{0} ** max_server_id_bytes,
    server_id_len: usize = 0,
    endpoint_storage: [max_endpoint_bytes]u8 = [_]u8{0} ** max_endpoint_bytes,
    endpoint_len: usize = 0,
    scope_summary_storage: [max_scope_summary_bytes]u8 = [_]u8{0} ** max_scope_summary_bytes,
    scope_summary_len: usize = 0,
    runtime_label_storage: [max_runtime_label_bytes]u8 = [_]u8{0} ** max_runtime_label_bytes,
    runtime_label_len: usize = 0,
    requested_scope_count: u8 = 0,
    tool_count: u16 = 0,
    active: bool = false,
    connecting: bool = false,
    connect_disabled: bool = false,
    credential_source: CredentialSource = .none,

    pub fn serverId(server: *const ServerView) []const u8 {
        return server.server_id_storage[0..server.server_id_len];
    }

    pub fn endpoint(server: *const ServerView) []const u8 {
        return server.endpoint_storage[0..server.endpoint_len];
    }

    pub fn scopeSummary(server: *const ServerView) []const u8 {
        if (server.scope_summary_len == 0) return "No OAuth scopes requested";
        return server.scope_summary_storage[0..server.scope_summary_len];
    }

    pub fn runtimeLabel(server: *const ServerView) []const u8 {
        if (server.runtime_label_len == 0) return "Runtime not connected";
        return server.runtime_label_storage[0..server.runtime_label_len];
    }

    pub fn statusLabel(server: *const ServerView) []const u8 {
        if (server.active) return "Connected";
        if (server.connecting) return "Approval pending";
        return "Configured";
    }

    pub fn actionLabel(server: *const ServerView) []const u8 {
        if (server.active) return "Connected";
        if (server.connecting) return "Waiting for approval";
        return "Connect";
    }

    pub fn toolSummary(server: *const ServerView, arena: std.mem.Allocator) []const u8 {
        if (!server.active) return "Tools are discovered only after approval";
        return std.fmt.allocPrint(
            arena,
            "{d} reviewed tool{s} discovered",
            .{ server.tool_count, if (server.tool_count == 1) "" else "s" },
        ) catch "Connected runtime catalog unavailable";
    }
};

pub const State = struct {
    session_id: u8 = 0,
    loaded: bool = false,
    status_in_flight: bool = false,
    connect_request_in_flight: bool = false,
    panel_open: bool = false,
    servers: [max_servers]ServerView = [_]ServerView{.{}} ** max_servers,
    server_count: usize = 0,
    error_storage: [max_error_bytes]u8 = [_]u8{0} ** max_error_bytes,
    error_len: usize = 0,
    error_sticky: bool = false,
    pending_operation_id_storage: [max_operation_id_bytes]u8 = [_]u8{0} ** max_operation_id_bytes,
    pending_operation_id_len: usize = 0,
    permission_decision_in_flight: bool = false,

    pub fn reset(state: *State, session_id: u8) void {
        state.* = .{ .session_id = session_id };
    }

    pub fn visibleServers(state: *const State) []const ServerView {
        return state.servers[0..state.server_count];
    }

    pub fn connectedCount(state: *const State) usize {
        var count: usize = 0;
        for (state.visibleServers()) |server| count += @intFromBool(server.active);
        return count;
    }

    pub fn hasPendingConnect(state: *const State) bool {
        for (state.visibleServers()) |server| {
            if (server.connecting) return true;
        }
        return false;
    }

    pub fn pendingCredentialSource(state: *const State) CredentialSource {
        for (state.visibleServers()) |server| {
            if (server.connecting) return server.credential_source;
        }
        return .none;
    }

    pub fn pendingOperationId(state: *const State) []const u8 {
        return state.pending_operation_id_storage[0..state.pending_operation_id_len];
    }

    pub fn bindPendingOperation(state: *State, operation_id: []const u8) bool {
        if (!state.hasPendingConnect() or operation_id.len != max_operation_id_bytes) return false;
        @memcpy(state.pending_operation_id_storage[0..operation_id.len], operation_id);
        state.pending_operation_id_len = operation_id.len;
        return true;
    }

    pub fn ownsPendingOperation(state: *const State, operation_id: []const u8) bool {
        return state.hasPendingConnect() and
            std.mem.eql(u8, state.pendingOperationId(), operation_id);
    }

    pub fn summary(state: *const State, arena: std.mem.Allocator) []const u8 {
        if (state.error_len > 0 and state.server_count == 0) return "Remote MCP unavailable";
        return std.fmt.allocPrint(
            arena,
            "Remote MCP · {d}/{d}",
            .{ state.connectedCount(), state.server_count },
        ) catch "Remote MCP";
    }

    pub fn errorMessage(state: *const State) []const u8 {
        return state.error_storage[0..state.error_len];
    }

    pub fn setError(state: *State, message: []const u8) void {
        const length = utf8BoundedLength(message, state.error_storage.len);
        @memcpy(state.error_storage[0..length], message[0..length]);
        state.error_len = length;
        state.error_sticky = false;
    }

    pub fn setStickyError(state: *State, message: []const u8) void {
        state.setError(message);
        state.error_sticky = true;
    }

    pub fn clearError(state: *State) void {
        state.error_len = 0;
        state.error_sticky = false;
    }

    pub fn markConnectPending(state: *State, index: u8) bool {
        if (index >= state.server_count or state.status_in_flight or
            state.connect_request_in_flight or state.hasPendingConnect())
        {
            return false;
        }
        const target = &state.servers[index];
        if (target.active or target.connect_disabled) return false;
        for (state.servers[0..state.server_count]) |*server| server.connect_disabled = true;
        target.connecting = true;
        state.connect_request_in_flight = true;
        state.pending_operation_id_len = 0;
        state.permission_decision_in_flight = false;
        state.clearError();
        return true;
    }

    pub fn clearPendingConnect(state: *State) void {
        state.connect_request_in_flight = false;
        state.pending_operation_id_len = 0;
        state.permission_decision_in_flight = false;
        for (state.servers[0..state.server_count]) |*server| {
            server.connecting = false;
            server.connect_disabled = server.active;
        }
    }
};

pub fn projectStatus(state: *State, session_id: u8, body: []const u8) bool {
    const parsed = std.json.parseFromSlice(
        agent_wire.RemoteMcpStatus,
        std.heap.page_allocator,
        body,
        .{ .ignore_unknown_fields = true },
    ) catch return false;
    defer parsed.deinit();
    if (parsed.value.registered.len > max_servers or parsed.value.active.len > max_servers) return false;

    var next: State = .{
        .session_id = session_id,
        .loaded = true,
        .panel_open = state.panel_open,
    };
    if (state.error_sticky) {
        @memcpy(next.error_storage[0..state.error_len], state.error_storage[0..state.error_len]);
        next.error_len = state.error_len;
        next.error_sticky = true;
    }
    for (parsed.value.registered, 0..) |wire, index| {
        if (!validServerId(wire.server_id) or
            !validEndpoint(wire.endpoint) or
            !validDigest(wire.endpoint_identity_digest) or
            wire.requested_scopes.len > 32)
        {
            return false;
        }
        for (parsed.value.registered[0..index]) |prior| {
            if (std.mem.eql(u8, prior.server_id, wire.server_id)) return false;
        }
        const server = &next.servers[index];
        server.index = @intCast(index);
        copyText(&server.server_id_storage, &server.server_id_len, wire.server_id);
        copyText(&server.endpoint_storage, &server.endpoint_len, wire.endpoint);
        server.credential_source = if (wire.credential_provider_id) |provider_id| blk: {
            if (!validServerId(provider_id)) return false;
            if (std.mem.eql(u8, provider_id, "host-env")) break :blk .host_environment;
            if (std.mem.eql(u8, provider_id, "macos-keychain")) break :blk .macos_keychain;
            if (std.mem.eql(u8, provider_id, "linux-secret-service")) break :blk .linux_secret_service;
            break :blk .reviewed_provider;
        } else .none;
        if (findServer(state, wire.server_id)) |previous| {
            if (previous.connecting) {
                server.connecting = true;
                server.connect_disabled = true;
                @memcpy(
                    next.pending_operation_id_storage[0..state.pending_operation_id_len],
                    state.pending_operation_id_storage[0..state.pending_operation_id_len],
                );
                next.pending_operation_id_len = state.pending_operation_id_len;
                next.permission_decision_in_flight = state.permission_decision_in_flight;
            }
        }
        server.requested_scope_count = @intCast(wire.requested_scopes.len);
        for (wire.requested_scopes, 0..) |scope, scope_index| {
            if (!validScope(scope)) return false;
            if (scope_index > 0) appendText(&server.scope_summary_storage, &server.scope_summary_len, ", ");
            appendText(&server.scope_summary_storage, &server.scope_summary_len, scope);
        }
        next.server_count += 1;
    }

    for (parsed.value.active, 0..) |runtime, runtime_index| {
        if (!validServerId(runtime.connect.server_id) or runtime.tools.len > 256) return false;
        for (parsed.value.active[0..runtime_index]) |prior| {
            if (std.mem.eql(u8, prior.connect.server_id, runtime.connect.server_id)) return false;
        }
        const server = findServer(&next, runtime.connect.server_id) orelse return false;
        if (!validRuntimeText(runtime.server_name) or !validRuntimeText(runtime.server_version)) return false;
        server.active = true;
        server.connecting = false;
        server.connect_disabled = true;
        server.tool_count = @intCast(runtime.tools.len);
        const label = std.fmt.bufPrint(
            &server.runtime_label_storage,
            "{s} {s}",
            .{ runtime.server_name, runtime.server_version },
        ) catch return false;
        server.runtime_label_len = label.len;
        for (runtime.tools) |tool| {
            if (!validToolName(tool.name)) return false;
        }
    }

    if (!next.hasPendingConnect()) {
        next.pending_operation_id_len = 0;
        next.permission_decision_in_flight = false;
    }

    state.* = next;
    return true;
}

fn findServer(state: *State, server_id: []const u8) ?*ServerView {
    for (state.servers[0..state.server_count]) |*server| {
        if (std.mem.eql(u8, server.serverId(), server_id)) return server;
    }
    return null;
}

fn validServerId(value: []const u8) bool {
    return value.len > 0 and value.len <= max_server_id_bytes and for (value) |byte| {
        if (!std.ascii.isAlphanumeric(byte) and byte != '-' and byte != '_') break false;
    } else true;
}

fn validEndpoint(value: []const u8) bool {
    return value.len > "https://".len and
        value.len <= max_endpoint_bytes and
        std.mem.startsWith(u8, value, "https://") and
        for (value) |byte| {
            if (byte < 0x21 or byte > 0x7e) break false;
        } else true;
}

fn validDigest(value: []const u8) bool {
    return value.len == 64 and for (value) |byte| {
        if (!std.ascii.isDigit(byte) and !(byte >= 'a' and byte <= 'f')) break false;
    } else true;
}

fn validScope(value: []const u8) bool {
    return value.len > 0 and value.len <= 128 and for (value) |byte| {
        if (byte < 0x21 or byte > 0x7e or std.ascii.isWhitespace(byte)) break false;
    } else true;
}

fn validRuntimeText(value: []const u8) bool {
    return value.len > 0 and value.len <= 95 and for (value) |byte| {
        if (byte < 0x20 or byte > 0x7e) break false;
    } else true;
}

fn validToolName(value: []const u8) bool {
    return value.len > 0 and value.len <= 128 and for (value) |byte| {
        if (byte < 0x20 or byte > 0x7e) break false;
    } else true;
}

fn copyText(destination: anytype, length: *usize, value: []const u8) void {
    const retained = utf8BoundedLength(value, destination.len);
    @memcpy(destination[0..retained], value[0..retained]);
    length.* = retained;
}

fn appendText(destination: anytype, length: *usize, value: []const u8) void {
    if (length.* >= destination.len) return;
    const retained = utf8BoundedLength(value, destination.len - length.*);
    @memcpy(destination[length.*..][0..retained], value[0..retained]);
    length.* += retained;
}

fn utf8BoundedLength(value: []const u8, maximum: usize) usize {
    if (value.len <= maximum) return value.len;
    var length = maximum;
    while (length > 0 and !std.unicode.utf8ValidateSlice(value[0..length])) : (length -= 1) {}
    return length;
}

test "projects redacted Remote MCP inventory and runtime status" {
    var state: State = .{ .panel_open = true };
    const body =
        \\{"registered":[{"server_id":"docs","endpoint":"https://mcp.example.test/rpc","endpoint_identity_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","requested_scopes":["tools.call"],"credential_provider_id":"macos-keychain"}],"active":[{"connect":{"server_id":"docs"},"server_name":"Fixture","server_version":"1.0","tools":[{"name":"search"},{"name":"read"}]}]}
    ;
    try std.testing.expect(projectStatus(&state, 2, body));
    try std.testing.expectEqual(@as(usize, 1), state.server_count);
    try std.testing.expect(state.servers[0].active);
    try std.testing.expectEqual(@as(u16, 2), state.servers[0].tool_count);
    try std.testing.expectEqualStrings("tools.call", state.servers[0].scopeSummary());
    try std.testing.expectEqualStrings("Fixture 1.0", state.servers[0].runtimeLabel());
    try std.testing.expectEqual(CredentialSource.macos_keychain, state.servers[0].credential_source);
    try std.testing.expect(state.panel_open);
}

test "projects Linux Secret Service as a redacted credential class" {
    var state: State = .{};
    const body =
        \\{"registered":[{"server_id":"docs","endpoint":"https://mcp.example.test/rpc","endpoint_identity_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","requested_scopes":[],"credential_provider_id":"linux-secret-service"}],"active":[]}
    ;
    try std.testing.expect(projectStatus(&state, 2, body));
    try std.testing.expectEqual(CredentialSource.linux_secret_service, state.servers[0].credential_source);
    try std.testing.expectEqualStrings(
        "Credential · Linux Secret Service",
        state.servers[0].credential_source.label(),
    );
}

test "rejects duplicate or non-HTTPS Remote MCP inventory" {
    var state: State = .{};
    const body =
        \\{"registered":[{"server_id":"docs","endpoint":"http://mcp.example.test/rpc","endpoint_identity_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","requested_scopes":[]}],"active":[]}
    ;
    try std.testing.expect(!projectStatus(&state, 2, body));
    try std.testing.expectEqual(@as(usize, 0), state.server_count);
}

test "inventory refresh preserves a reviewed connection until its decision resolves" {
    var state: State = .{};
    const body =
        \\{"registered":[{"server_id":"docs","endpoint":"https://mcp.example.test/rpc","endpoint_identity_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","requested_scopes":[]}],"active":[]}
    ;
    try std.testing.expect(projectStatus(&state, 2, body));
    try std.testing.expect(state.markConnectPending(0));
    state.connect_request_in_flight = false;
    const operation_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    try std.testing.expect(state.bindPendingOperation(operation_id));

    try std.testing.expect(projectStatus(&state, 2, body));
    try std.testing.expect(state.servers[0].connecting);
    try std.testing.expect(state.servers[0].connect_disabled);
    try std.testing.expect(state.ownsPendingOperation(operation_id));
}
