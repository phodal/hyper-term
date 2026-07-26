//! Bounded Native projection for host-configured local stdio MCP servers.
//!
//! Rust owns configuration, executable identity, sandboxing, process
//! lifecycle, catalog discovery, and approval. Native retains only redacted
//! status and can propose one reviewed launch.

const std = @import("std");
const agent_wire = @import("agent_wire.zig");

pub const max_servers: usize = 8;
pub const max_server_id_bytes: usize = 64;
pub const max_runtime_label_bytes: usize = 192;
pub const max_error_bytes: usize = 256;
pub const max_operation_id_bytes: usize = 36;

pub const ServerView = struct {
    index: u8 = 0,
    server_id_storage: [max_server_id_bytes]u8 = [_]u8{0} ** max_server_id_bytes,
    server_id_len: usize = 0,
    runtime_label_storage: [max_runtime_label_bytes]u8 = [_]u8{0} ** max_runtime_label_bytes,
    runtime_label_len: usize = 0,
    tool_count: u16 = 0,
    active: bool = false,
    launching: bool = false,
    launch_disabled: bool = false,
    split_privilege: bool = false,

    pub fn serverId(server: *const ServerView) []const u8 {
        return server.server_id_storage[0..server.server_id_len];
    }

    pub fn runtimeLabel(server: *const ServerView) []const u8 {
        if (server.runtime_label_len == 0) return "Sandboxed runtime not launched";
        return server.runtime_label_storage[0..server.runtime_label_len];
    }

    pub fn statusLabel(server: *const ServerView) []const u8 {
        if (server.active) return "Running";
        if (server.launching) return "Approval pending";
        return "Configured";
    }

    pub fn actionLabel(server: *const ServerView) []const u8 {
        if (server.active) return "Running";
        if (server.launching) return "Waiting for approval";
        return "Launch";
    }

    pub fn credentialLabel(server: *const ServerView) []const u8 {
        return if (server.split_privilege)
            "Credentials · split privilege"
        else
            "Credentials · server lifetime";
    }

    pub fn toolSummary(server: *const ServerView, arena: std.mem.Allocator) []const u8 {
        if (!server.active) return "Tools are discovered only after approval";
        return std.fmt.allocPrint(
            arena,
            "{d} reviewed tool{s} discovered",
            .{ server.tool_count, if (server.tool_count == 1) "" else "s" },
        ) catch "Runtime catalog unavailable";
    }
};

pub const State = struct {
    session_id: u8 = 0,
    loaded: bool = false,
    status_in_flight: bool = false,
    launch_request_in_flight: bool = false,
    panel_open: bool = false,
    servers: [max_servers]ServerView = [_]ServerView{.{}} ** max_servers,
    server_count: usize = 0,
    error_storage: [max_error_bytes]u8 = [_]u8{0} ** max_error_bytes,
    error_len: usize = 0,
    pending_operation_id_storage: [max_operation_id_bytes]u8 = [_]u8{0} ** max_operation_id_bytes,
    pending_operation_id_len: usize = 0,
    permission_decision_in_flight: bool = false,

    pub fn reset(state: *State, session_id: u8) void {
        state.* = .{ .session_id = session_id };
    }

    pub fn visibleServers(state: *const State) []const ServerView {
        return state.servers[0..state.server_count];
    }

    pub fn activeCount(state: *const State) usize {
        var count: usize = 0;
        for (state.visibleServers()) |server| count += @intFromBool(server.active);
        return count;
    }

    pub fn hasPendingLaunch(state: *const State) bool {
        for (state.visibleServers()) |server| {
            if (server.launching) return true;
        }
        return false;
    }

    pub fn pendingOperationId(state: *const State) []const u8 {
        return state.pending_operation_id_storage[0..state.pending_operation_id_len];
    }

    pub fn bindPendingOperation(state: *State, operation_id: []const u8) bool {
        if (!state.hasPendingLaunch() or operation_id.len != max_operation_id_bytes) return false;
        @memcpy(state.pending_operation_id_storage[0..operation_id.len], operation_id);
        state.pending_operation_id_len = operation_id.len;
        return true;
    }

    pub fn ownsPendingOperation(state: *const State, operation_id: []const u8) bool {
        return state.hasPendingLaunch() and
            std.mem.eql(u8, state.pendingOperationId(), operation_id);
    }

    pub fn summary(state: *const State, arena: std.mem.Allocator) []const u8 {
        if (state.error_len > 0 and state.server_count == 0) return "Local MCP unavailable";
        return std.fmt.allocPrint(
            arena,
            "Local MCP · {d}/{d}",
            .{ state.activeCount(), state.server_count },
        ) catch "Local MCP";
    }

    pub fn errorMessage(state: *const State) []const u8 {
        return state.error_storage[0..state.error_len];
    }

    pub fn setError(state: *State, message: []const u8) void {
        const length = utf8BoundedLength(message, state.error_storage.len);
        @memcpy(state.error_storage[0..length], message[0..length]);
        state.error_len = length;
    }

    pub fn clearError(state: *State) void {
        state.error_len = 0;
    }

    pub fn markLaunchPending(state: *State, index: u8) bool {
        if (index >= state.server_count or state.status_in_flight or
            state.launch_request_in_flight or state.hasPendingLaunch()) return false;
        const target = &state.servers[index];
        if (target.active or target.launch_disabled) return false;
        for (state.servers[0..state.server_count]) |*server| server.launch_disabled = true;
        target.launching = true;
        state.launch_request_in_flight = true;
        state.pending_operation_id_len = 0;
        state.permission_decision_in_flight = false;
        state.clearError();
        return true;
    }

    pub fn clearPendingLaunch(state: *State) void {
        state.launch_request_in_flight = false;
        state.pending_operation_id_len = 0;
        state.permission_decision_in_flight = false;
        for (state.servers[0..state.server_count]) |*server| {
            server.launching = false;
            server.launch_disabled = server.active;
        }
    }
};

pub fn projectStatus(state: *State, session_id: u8, body: []const u8) bool {
    const parsed = std.json.parseFromSlice(
        agent_wire.LocalMcpStatus,
        std.heap.page_allocator,
        body,
        .{ .ignore_unknown_fields = true },
    ) catch return false;
    defer parsed.deinit();
    if (parsed.value.registered.len > max_servers or parsed.value.active.len > max_servers) return false;

    var next: State = .{ .session_id = session_id, .loaded = true, .panel_open = state.panel_open };
    for (parsed.value.registered, 0..) |wire, index| {
        if (!validServerId(wire.server_id) or !validDigest(wire.runtime_identity_digest) or
            !std.mem.eql(u8, wire.lifecycle, "one_task") or
            (!std.mem.eql(u8, wire.credential_scope, "server_lifetime") and
                !std.mem.eql(u8, wire.credential_scope, "split_privilege"))) return false;
        for (parsed.value.registered[0..index]) |prior| {
            if (std.mem.eql(u8, prior.server_id, wire.server_id)) return false;
        }
        const server = &next.servers[index];
        server.index = @intCast(index);
        copyText(&server.server_id_storage, &server.server_id_len, wire.server_id);
        server.split_privilege = std.mem.eql(u8, wire.credential_scope, "split_privilege");
        if (findServer(state, wire.server_id)) |previous| {
            if (previous.launching) {
                server.launching = true;
                server.launch_disabled = true;
                @memcpy(
                    next.pending_operation_id_storage[0..state.pending_operation_id_len],
                    state.pending_operation_id_storage[0..state.pending_operation_id_len],
                );
                next.pending_operation_id_len = state.pending_operation_id_len;
                next.permission_decision_in_flight = state.permission_decision_in_flight;
            }
        }
        next.server_count += 1;
    }

    for (parsed.value.active, 0..) |runtime, runtime_index| {
        if (runtime.schema_version != 1 or runtime.launch.schema_version != 1 or
            !validServerId(runtime.launch.server_id) or
            !validDigest(runtime.launch.runtime_identity_digest) or
            !validDigest(runtime.runtime_identity_digest) or runtime.tools.len > 256 or
            !validRuntimeText(runtime.server_name) or !validRuntimeText(runtime.server_version)) return false;
        for (parsed.value.active[0..runtime_index]) |prior| {
            if (std.mem.eql(u8, prior.launch.server_id, runtime.launch.server_id)) return false;
        }
        const server = findServer(&next, runtime.launch.server_id) orelse return false;
        if (!std.mem.eql(u8, runtime.launch.lifecycle, "one_task") or
            !std.mem.eql(u8, runtime.launch.credential_scope, if (server.split_privilege) "split_privilege" else "server_lifetime")) return false;
        server.active = true;
        server.launching = false;
        server.launch_disabled = true;
        server.tool_count = @intCast(runtime.tools.len);
        const label = std.fmt.bufPrint(
            &server.runtime_label_storage,
            "{s} {s}",
            .{ runtime.server_name, runtime.server_version },
        ) catch return false;
        server.runtime_label_len = label.len;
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
    if (value.len == 0 or value.len > max_server_id_bytes) return false;
    for (value) |byte| {
        if (!std.ascii.isAlphanumeric(byte) and byte != '-' and byte != '_' and byte != '.') return false;
    }
    return true;
}

fn validDigest(value: []const u8) bool {
    if (value.len != 64) return false;
    for (value) |byte| {
        if (!std.ascii.isDigit(byte) and !(byte >= 'a' and byte <= 'f')) return false;
    }
    return true;
}

fn validRuntimeText(value: []const u8) bool {
    return value.len > 0 and value.len <= 80 and std.unicode.utf8ValidateSlice(value);
}

fn copyText(storage: []u8, length: *usize, value: []const u8) void {
    const size = utf8BoundedLength(value, storage.len);
    @memcpy(storage[0..size], value[0..size]);
    length.* = size;
}

fn utf8BoundedLength(value: []const u8, maximum: usize) usize {
    var end = @min(value.len, maximum);
    while (end > 0 and !std.unicode.utf8ValidateSlice(value[0..end])) end -= 1;
    return end;
}
