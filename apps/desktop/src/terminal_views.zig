//! Stable per-session Terminal WebViews for the Native desktop shell.
//!
//! The retained Canvas layout resolves the Terminal viewport. This controller
//! mirrors that safe frame onto one live WKWebView per Terminal session.
//! Switching tabs therefore changes only sibling layers and keeps
//! xterm/WebSocket state intact.

const std = @import("std");
const native_sdk = @import("native_sdk");
const desktop_model = @import("desktop_model.zig");

const geometry = native_sdk.geometry;

pub const canvas_label = "hyper-term-canvas";
pub const session_view_label_prefix = "hyper-term-terminal-session-";
pub const viewport_anchor = "Terminal viewport";
pub const active_layer: i32 = 20;
pub const hidden_layer: i32 = -1;
pub const parked_extent: f32 = 256;
pub const focus_settle_timer_id: u64 = 0x4854_5102;
const focus_settle_delay_ns: u64 = 1_000_000;

/// Reclaims input after AppKit finishes a Native Canvas pointer gesture.
pub const FocusSettleLease = struct {
    armed: bool = false,

    pub fn arm(self: *FocusSettleLease, runtime: *native_sdk.Runtime) !void {
        if (self.armed) runtime.cancelTimer(focus_settle_timer_id) catch {};
        try runtime.startTimer(focus_settle_timer_id, focus_settle_delay_ns, false);
        self.armed = true;
    }

    pub fn consume(self: *FocusSettleLease, timer_id: u64) bool {
        if (timer_id != focus_settle_timer_id) return false;
        self.armed = false;
        return true;
    }
};

const Projection = struct {
    frame: geometry.RectF = .{},
    layer: i32 = 0,
    valid: bool = false,
};

pub const Controller = struct {
    mounted_session_ids: [desktop_model.max_sessions]u8 = [_]u8{0} ** desktop_model.max_sessions,
    projections: [desktop_model.max_sessions]Projection = [_]Projection{.{}} ** desktop_model.max_sessions,
    mounted_session_count: usize = 0,
    frame_ready: bool = false,
    platform_update_count: usize = 0,

    pub fn reconcile(
        self: *Controller,
        model: *desktop_model.Model,
        runtime: *native_sdk.Runtime,
        window_id: native_sdk.WindowId,
    ) !void {
        if (!model.terminal_webview_mounted) {
            // Child WKWebViews do not implement ViewPatch.visible on the
            // current Native SDK. A former invisible layout probe therefore
            // remained in the macOS accessibility tree and triggered invalid
            // geometry queries. The retained Canvas tree is the authoritative
            // layout source and needs no platform view of its own.
            model.terminal_webview_mounted = true;
        }

        var mounted_index: usize = 0;
        while (mounted_index < self.mounted_session_count) {
            const session_id = self.mounted_session_ids[mounted_index];
            if (sessionExists(model, session_id)) {
                mounted_index += 1;
                continue;
            }
            var label_storage: [64]u8 = undefined;
            const label = sessionViewLabel(session_id, &label_storage) orelse return;
            try runtime.closeView(window_id, label);
            var cursor = mounted_index;
            while (cursor + 1 < self.mounted_session_count) : (cursor += 1) {
                self.mounted_session_ids[cursor] = self.mounted_session_ids[cursor + 1];
                self.projections[cursor] = self.projections[cursor + 1];
            }
            self.mounted_session_count -= 1;
            self.mounted_session_ids[self.mounted_session_count] = 0;
            self.projections[self.mounted_session_count] = .{};
        }

        // Do not create a WKWebView in a temporary bootstrap rectangle and
        // immediately move it into the retained Canvas layout. WebKit can
        // expose that intermediate attachment to the first macOS AX query,
        // which reports negative descendant geometry even though both the
        // bootstrap and final rectangles are positive. Wait until the Canvas
        // has a trustworthy viewport and create every new view directly in
        // its first durable projection.
        const layout = runtime.canvasWidgetLayout(window_id, canvas_label) catch return;
        const initial_viewport_frame = viewportFrame(layout) orelse return;
        self.frame_ready = true;

        // A restored workspace may contain several Terminal sessions. Mount
        // the selected one first: WKWebView can nominate the first attached
        // document as first responder while its page loads, so attaching an
        // inactive session first creates a short but real hidden-input sink.
        if (model.isTerminal() and !model.agent_provider_picker_open) {
            for (model.openSessions()) |*session| {
                if (session.id != model.active_session_id) continue;
                try self.mountSession(
                    model,
                    runtime,
                    window_id,
                    session,
                    initial_viewport_frame,
                );
                break;
            }
        }
        for (model.openSessions()) |*session| {
            try self.mountSession(
                model,
                runtime,
                window_id,
                session,
                initial_viewport_frame,
            );
        }
    }

    /// Project a common positive viewport frame while preserving every
    /// session's independent WebView identity and frontend state.
    pub fn project(
        self: *Controller,
        model: *const desktop_model.Model,
        runtime: *native_sdk.Runtime,
        window_id: native_sdk.WindowId,
    ) void {
        if (!model.terminal_webview_mounted) return;
        const layout = runtime.canvasWidgetLayout(window_id, canvas_label) catch return;
        const viewport_frame = viewportFrame(layout) orelse return;
        self.frame_ready = true;
        for (self.mounted_session_ids[0..self.mounted_session_count], 0..) |session_id, index| {
            var label_storage: [64]u8 = undefined;
            const label = sessionViewLabel(session_id, &label_storage) orelse continue;
            const active = model.isTerminal() and
                model.active_session_id == session_id and
                !model.agent_provider_picker_open;
            const next: Projection = .{
                .frame = if (active)
                    viewport_frame
                else
                    geometry.RectF.init(0, 0, parked_extent, parked_extent),
                .layer = if (active) active_layer else hidden_layer,
                .valid = true,
            };
            if (projectionEqual(self.projections[index], next)) continue;
            _ = runtime.updateView(window_id, label, .{
                // AppKit exposes covered WKWebViews to AX even behind an
                // opaque sibling. Keep inactive documents behind the Canvas
                // at a positive, non-degenerate frame: 32x32 was small enough
                // for WebKit descendants to acquire negative clipped AX
                // geometry, while this frame remains cheap and the Terminal
                // renderer explicitly ignores it for PTY fitting.
                .frame = next.frame,
                .layer = next.layer,
            }) catch |err| {
                std.log.warn("native Terminal view '{s}' could not project: {s}", .{ label, @errorName(err) });
                continue;
            };
            self.projections[index] = next;
            self.platform_update_count +%= 1;
        }
    }

    pub fn platformUpdateCount(self: *const Controller) usize {
        return self.platform_update_count;
    }

    pub fn mountedSessionCount(self: *const Controller) usize {
        return self.mounted_session_count;
    }

    fn mountSession(
        self: *Controller,
        model: *const desktop_model.Model,
        runtime: *native_sdk.Runtime,
        window_id: native_sdk.WindowId,
        session: *const desktop_model.Session,
        viewport_frame: geometry.RectF,
    ) !void {
        if (session.mode != .terminal or self.isMounted(session.id)) return;
        if (self.mounted_session_count >= self.mounted_session_ids.len) return;
        var label_storage: [64]u8 = undefined;
        var url_storage: [desktop_model.terminal_url_capacity]u8 = undefined;
        const label = sessionViewLabel(session.id, &label_storage) orelse return;
        const url = urlForSession(model, session.id, &url_storage) orelse return;
        const active = model.isTerminal() and
            model.active_session_id == session.id and
            !model.agent_provider_picker_open;
        const initial_projection: Projection = .{
            .frame = if (active)
                viewport_frame
            else
                geometry.RectF.init(0, 0, parked_extent, parked_extent),
            .layer = if (active) active_layer else hidden_layer,
            .valid = true,
        };
        _ = try runtime.createView(.{
            .window_id = window_id,
            .label = label,
            .kind = .webview,
            .parent = canvas_label,
            .frame = initial_projection.frame,
            .layer = initial_projection.layer,
            .url = url,
        });
        self.mounted_session_ids[self.mounted_session_count] = session.id;
        self.projections[self.mounted_session_count] = initial_projection;
        self.mounted_session_count += 1;
    }

    fn isMounted(self: *const Controller, session_id: u8) bool {
        for (self.mounted_session_ids[0..self.mounted_session_count]) |mounted| {
            if (mounted == session_id) return true;
        }
        return false;
    }
};

fn projectionEqual(left: Projection, right: Projection) bool {
    return left.valid == right.valid and
        left.layer == right.layer and
        left.frame.x == right.frame.x and
        left.frame.y == right.frame.y and
        left.frame.width == right.frame.width and
        left.frame.height == right.frame.height;
}

fn viewportFrame(layout: native_sdk.canvas.WidgetLayoutTree) ?geometry.RectF {
    for (layout.nodes) |node| {
        if (!std.mem.eql(u8, node.widget.semantics.label, viewport_anchor)) continue;
        const frame = node.frame;
        if (!std.math.isFinite(frame.x) or !std.math.isFinite(frame.y) or
            !std.math.isFinite(frame.width) or !std.math.isFinite(frame.height) or
            frame.x < 0 or frame.y < 0 or
            frame.width <= parked_extent or frame.height <= parked_extent) return null;
        return frame;
    }
    return null;
}

pub fn urlForSession(
    model: *const desktop_model.Model,
    session_id: u8,
    storage: []u8,
) ?[]const u8 {
    const session = blk: {
        for (model.openSessions()) |*candidate| {
            if (candidate.id == session_id) break :blk candidate;
        }
        return null;
    };
    if (session.mode != .terminal or model.terminal_base_url_len == 0) return null;
    const prefix = std.fmt.bufPrint(
        storage,
        "{s}&tab={d}",
        .{ model.terminal_base_url_storage[0..model.terminal_base_url_len], session_id },
    ) catch return null;
    var length = prefix.len;
    if (session.terminal_inherit_session_id != 0) {
        const inherited = std.fmt.bufPrint(
            storage[length..],
            "&inherit_session={d}",
            .{session.terminal_inherit_session_id},
        ) catch return null;
        length += inherited.len;
    }
    const cwd = session.terminalCwd();
    if (cwd.len == 0) return storage[0..length];
    const marker = "&cwd=";
    if (length + marker.len > storage.len) return null;
    @memcpy(storage[length .. length + marker.len], marker);
    length += marker.len;
    const hexadecimal = "0123456789ABCDEF";
    for (cwd) |byte| {
        const unreserved = std.ascii.isAlphanumeric(byte) or
            byte == '-' or byte == '.' or byte == '_' or byte == '~';
        if (unreserved) {
            if (length == storage.len) return null;
            storage[length] = byte;
            length += 1;
        } else {
            if (length + 3 > storage.len) return null;
            storage[length] = '%';
            storage[length + 1] = hexadecimal[byte >> 4];
            storage[length + 2] = hexadecimal[byte & 0x0f];
            length += 3;
        }
    }
    return storage[0..length];
}

pub fn sessionViewLabel(session_id: u8, storage: []u8) ?[]const u8 {
    return std.fmt.bufPrint(
        storage,
        session_view_label_prefix ++ "{d}",
        .{session_id},
    ) catch null;
}

pub fn sessionExists(model: *const desktop_model.Model, session_id: u8) bool {
    for (model.openSessions()) |session| {
        if (session.id == session_id and session.mode == .terminal) return true;
    }
    return false;
}
