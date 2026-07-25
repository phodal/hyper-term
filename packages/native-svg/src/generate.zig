const std = @import("std");
const canvas = @import("canvas");
const json = @import("json");
const app = @import("hyper_term_app");

const max_widgets = 2048;
const max_commands = 8192;
const snapshot_root = "snapshots";

const Scenario = enum {
    terminal_default,
    agent_acp_review,

    fn parse(value: []const u8) !Scenario {
        if (std.mem.eql(u8, value, "terminal-default")) return .terminal_default;
        if (std.mem.eql(u8, value, "agent-acp-review")) return .agent_acp_review;
        return error.UnknownSnapshotScenario;
    }

    fn slug(self: Scenario) []const u8 {
        return switch (self) {
            .terminal_default => "terminal-default",
            .agent_acp_review => "agent-acp-review",
        };
    }

    fn viewLabel(self: Scenario) []const u8 {
        return switch (self) {
            .terminal_default => "Hyper Term terminal default",
            .agent_acp_review => "Hyper Term Codex ACP review",
        };
    }
};

const Artifacts = struct {
    manifest: []const u8,
    scene: []const u8,
    semantics: []const u8,
    svg: []const u8,
    png: []const u8,
};

pub fn main(init: std.process.Init) !void {
    const allocator = init.arena.allocator();
    const args = try init.minimal.args.toSlice(allocator);
    if (args.len < 2) return error.ExpectedCommand;

    if (std.mem.eql(u8, args[1], "snapshot-update")) {
        if (args.len != 3) return error.ExpectedSnapshotScenario;
        try updateSnapshot(init.io, allocator, try Scenario.parse(args[2]));
        return;
    }
    if (std.mem.eql(u8, args[1], "snapshot-check")) {
        if (args.len < 3) return error.ExpectedSnapshotScenario;
        for (args[2..]) |arg| try checkSnapshot(init.io, allocator, try Scenario.parse(arg));
        return;
    }
    if (std.mem.eql(u8, args[1], "render-scene") or std.mem.eql(u8, args[1], "render-scene-check")) {
        if (args.len != 4) return error.ExpectedSceneAndOutputPath;
        try renderScene(init.io, allocator, args[2], args[3], std.mem.eql(u8, args[1], "render-scene-check"));
        return;
    }
    return error.UnknownCommand;
}

fn updateSnapshot(io: std.Io, allocator: std.mem.Allocator, scenario: Scenario) !void {
    const artifacts = try generateArtifacts(allocator, scenario);
    try validateArtifacts(artifacts, scenario);
    const directory = try std.fmt.allocPrint(allocator, "{s}/{s}", .{ snapshot_root, scenario.slug() });
    const cwd = std.Io.Dir.cwd();
    try cwd.createDirPath(io, directory);
    try writeArtifact(io, allocator, directory, "snapshot.json", artifacts.manifest);
    try writeArtifact(io, allocator, directory, "scene.json", artifacts.scene);
    try writeArtifact(io, allocator, directory, "semantics.txt", artifacts.semantics);
    try writeArtifact(io, allocator, directory, "render.svg", artifacts.svg);

    const png_directory = ".zig-cache/native-snapshots";
    try cwd.createDirPath(io, png_directory);
    const png_path = try std.fmt.allocPrint(allocator, "{s}/{s}.png", .{ png_directory, scenario.slug() });
    try cwd.writeFile(io, .{ .sub_path = png_path, .data = artifacts.png });
    std.debug.print("updated {s} and {s}\n", .{ directory, png_path });
}

fn checkSnapshot(io: std.Io, allocator: std.mem.Allocator, scenario: Scenario) !void {
    const artifacts = try generateArtifacts(allocator, scenario);
    try validateArtifacts(artifacts, scenario);
    const directory = try std.fmt.allocPrint(allocator, "{s}/{s}", .{ snapshot_root, scenario.slug() });
    try expectArtifact(io, allocator, directory, "snapshot.json", artifacts.manifest);
    try expectArtifact(io, allocator, directory, "scene.json", artifacts.scene);
    try expectArtifact(io, allocator, directory, "semantics.txt", artifacts.semantics);
    try expectArtifact(io, allocator, directory, "render.svg", artifacts.svg);
}

fn generateArtifacts(allocator: std.mem.Allocator, scenario: Scenario) !Artifacts {
    var model = app.initialModel();
    try configureScenario(&model, allocator, scenario);
    var ui = app.HyperTermUi.init(allocator);
    const tree = try ui.finalize(app.rootView(&ui, &model));
    const tokens = app.hyperTermTokens(&model);

    try canvas.expectLayoutAuditSweepClean(allocator, tree.root, .{
        .tokens = tokens,
        .min_size = .init(app.window_min_width, app.window_min_height),
        .default_size = .init(app.window_width, app.window_height),
    });
    try canvas.expectA11yAuditSweepClean(allocator, tree.root, .{
        .tokens = tokens,
        .min_size = .init(app.window_min_width, app.window_min_height),
        .default_size = .init(app.window_width, app.window_height),
    });

    var layout_nodes: [max_widgets]canvas.WidgetLayoutNode = undefined;
    const layout = try canvas.layoutWidgetTreeWithTokens(
        tree.root,
        .init(0, 0, app.window_width, app.window_height),
        tokens,
        &layout_nodes,
    );

    var commands: [max_commands]canvas.CanvasCommand = undefined;
    var builder = canvas.Builder.init(&commands);
    try canvas.emitWidgetLayout(&builder, layout, tokens);
    const document = canvas.SceneJsonDocument{
        .scene = .{
            .display_list = builder.displayList(),
            .size = .init(app.window_width, app.window_height),
        },
        .background = tokens.colors.background,
        .title = scenario.viewLabel(),
        .description = "Generated from the real Hyper Term desktop model and Native SDK widget tree.",
    };

    var scene_output = try std.Io.Writer.Allocating.initCapacity(allocator, 256 * 1024);
    try canvas.writeSceneJson(&scene_output.writer, document);
    try scene_output.writer.writeByte('\n');
    const scene = scene_output.written();

    const parsed = try canvas.parseSceneJson(allocator, scene);
    var canonical_output = try std.Io.Writer.Allocating.initCapacity(allocator, scene.len);
    try canvas.writeSceneJson(&canonical_output.writer, parsed);
    try canonical_output.writer.writeByte('\n');
    if (!std.mem.eql(u8, scene, canonical_output.written())) return error.NonCanonicalSceneJson;

    var semantics_output = try std.Io.Writer.Allocating.initCapacity(allocator, 64 * 1024);
    try writeSemantics(&semantics_output.writer, layout, scenario);

    var svg_output = try std.Io.Writer.Allocating.initCapacity(allocator, 256 * 1024);
    try canvas.writeSvg(allocator, &svg_output.writer, parsed.scene, parsed.svgOptions());

    const png = try renderPng(allocator, parsed);
    const scene_digest = sha256Hex(scene);
    const semantics_digest = sha256Hex(semantics_output.written());
    const svg_digest = sha256Hex(svg_output.written());
    var manifest_output = try std.Io.Writer.Allocating.initCapacity(allocator, 1024);
    try manifest_output.writer.print(
        "{{\"schema\":\"hyper-term.native-snapshot\",\"version\":1,\"scenario\":",
        .{},
    );
    try json.writeString(&manifest_output.writer, scenario.slug());
    try manifest_output.writer.writeAll(",\"viewLabel\":");
    try json.writeString(&manifest_output.writer, scenario.viewLabel());
    try manifest_output.writer.print(
        ",\"width\":{d},\"height\":{d},\"colorScheme\":\"dark\",\"sha256\":{{\"scene.json\":\"{s}\",\"semantics.txt\":\"{s}\",\"render.svg\":\"{s}\"}}}}\n",
        .{ app.window_width, app.window_height, &scene_digest, &semantics_digest, &svg_digest },
    );

    return .{
        .manifest = manifest_output.written(),
        .scene = scene,
        .semantics = semantics_output.written(),
        .svg = svg_output.written(),
        .png = png,
    };
}

fn configureScenario(model: *app.Model, allocator: std.mem.Allocator, scenario: Scenario) !void {
    if (scenario == .terminal_default) return;

    model.session_slots[1] = .{
        .id = 2,
        .mode = .agent,
        .title = "Codex ACP",
        .icon = "circle-dot",
        .agent_provider = .codex_acp,
        .agent_connection = .ready,
        .agent_attention_status = .waiting_approval,
        .agent_attention_revision = 7,
    };
    model.session_count = 2;
    model.active_session_id = 2;
    model.next_session_id = 3;
    model.selected_agent_provider = .codex_acp;
    model.available_agent_providers = 2;
    model.authenticated_agent_providers = 2;
    model.agent_snapshot_in_flight_session_id = 2;

    var effects = app.Effects.init(allocator);
    defer effects.deinit();
    effects.executor = .fake;
    app.update(model, .{ .agent_snapshot_received = .{
        .key = app.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body = agent_snapshot,
    } }, &effects);
    if (model.agentBlocks().len < 4 or model.agentPlan() == null) return error.InvalidAgentFixture;
}

const agent_snapshot =
    \\{"status":"waiting_approval","error":null,"pending_operation_id":"44444444-4444-4444-8444-444444444444","document":{"blocks":[
    \\  {"block_id":"00000000-0000-4000-8000-000000000001","kind":"message","payload":{"type":"message","role":"user","text":"Review the bounded LSP proposal before execution."}},
    \\  {"block_id":"00000000-0000-4000-8000-000000000002","kind":"message","payload":{"type":"message","role":"agent","text":"I inspected the Rust-owned boundary and prepared an exact read-only request."}},
    \\  {"block_id":"00000000-0000-4000-8000-000000000003","kind":"agent_tool_call","payload":{"type":"agent_tool_call","turn_id":"turn-1","call":{"tool_call_id":"inspect-1","title":"Inspect permission broker","kind":"read","status":"completed","locations":[{"path":"crates/hyper-term-core/src/lib.rs","line":1}],"content":[],"raw_input":null,"raw_output":null}}},
    \\  {"block_id":"00000000-0000-4000-8000-000000000004","kind":"agent_plan","payload":{"type":"agent_plan","turn_id":"turn-1","entries":[{"content":"Inspect the Rust boundary","priority":"high","status":"completed"},{"content":"Review the exact proposal","priority":"high","status":"in_progress"},{"content":"Run the bounded verification","priority":"medium","status":"pending"}]}},
    \\  {"block_id":"00000000-0000-4000-8000-000000000005","block_revision":3,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"44444444-4444-4444-8444-444444444444","kind":"mcp_tool","summary":"Query hover information for src/main.ts","risk":"read_only","state":"waiting_human"}},
    \\  {"block_id":"00000000-0000-4000-8000-000000000006","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"44444444-4444-4444-8444-444444444444","operation_revision":3,"approval":{"detail":{"schema_version":1,"operation_id":"44444444-4444-4444-8444-444444444444","operation_revision":3,"action_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","action":{"type":"brokered_mcp_tool","server_id":"hyper-term","tool_name":"hyper_term.lsp.query","canonical_arguments_preview":"{\\n  \\\"documentPath\\\": \\\"src/main.ts\\\",\\n  \\\"method\\\": \\\"textDocument/hover\\\"\\n}","arguments_bytes":84,"arguments_truncated":false,"arguments_digest":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","proposal_digest":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"},"risk":"read_only","effective_capabilities":["mcp.tool"],"opaque_effect":false},"detail_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
    \\]}}
;

fn writeSemantics(writer: *std.Io.Writer, layout: canvas.WidgetLayoutTree, scenario: Scenario) !void {
    var nodes: [max_widgets]canvas.WidgetSemanticsNode = undefined;
    const semantics = try layout.collectSemantics(&nodes);
    try writer.print("schema=hyper-term.native-semantics/1\nscenario={s}\nview=", .{scenario.slug()});
    try json.writeString(writer, scenario.viewLabel());
    try writer.print("\nsize={d}x{d}\ncolor-scheme=dark\n", .{ app.window_width, app.window_height });
    for (semantics, 0..) |node, index| {
        try writer.print("node[{d}] id={d} parent=", .{ index, node.id });
        if (node.parent_index) |parent| try writer.print("{d}", .{parent}) else try writer.writeAll("none");
        try writer.print(" role={s} label=", .{@tagName(node.role)});
        try json.writeString(writer, node.label);
        try writer.writeAll(" text=");
        try json.writeString(writer, node.text_value);
        try writer.print(
            " bounds={d},{d},{d},{d} focusable={s} disabled={s} selected={s} expanded=",
            .{
                node.bounds.x,
                node.bounds.y,
                node.bounds.width,
                node.bounds.height,
                boolText(node.focusable),
                boolText(node.state.disabled),
                boolText(node.state.selected),
            },
        );
        if (node.state.expanded) |expanded| try writer.writeAll(boolText(expanded)) else try writer.writeAll("none");
        try writer.print(
            " actions=focus:{s},press:{s},toggle:{s},set_text:{s},select:{s},dismiss:{s}\n",
            .{
                boolText(node.actions.focus),
                boolText(node.actions.press),
                boolText(node.actions.toggle),
                boolText(node.actions.set_text),
                boolText(node.actions.select),
                boolText(node.actions.dismiss),
            },
        );
    }
}

fn renderPng(allocator: std.mem.Allocator, document: canvas.SceneJsonDocument) ![]const u8 {
    const width: usize = @intFromFloat(@ceil(document.scene.size.width));
    const height: usize = @intFromFloat(@ceil(document.scene.size.height));
    const pixel_len = try canvas.png.pixelByteLen(width, height);
    const pixels = try allocator.alloc(u8, pixel_len);
    const scratch = try allocator.alloc(u8, pixel_len);
    const command_storage = try allocator.alloc(canvas.RenderCommand, document.scene.display_list.commands.len);
    const plan = try document.scene.display_list.renderPlan(command_storage);
    const background = document.background orelse canvas.Color.rgba(0, 0, 0, 0);
    const surface = (try canvas.ReferenceRenderSurface.initWithScratch(width, height, pixels, scratch))
        .withImages(document.scene.resources.images)
        .withFonts(document.scene.resources.fonts);
    try surface.renderPass(.{
        .surface_size = document.scene.size,
        .scale = 1,
        .full_repaint = true,
        .commands = plan.commands,
    }, background);
    var output = try std.Io.Writer.Allocating.initCapacity(allocator, try canvas.png.encodedRgba8ByteLen(width, height));
    try canvas.png.writeRgba8(&output.writer, width, height, pixels);
    return output.written();
}

fn renderScene(io: std.Io, allocator: std.mem.Allocator, scene_path: []const u8, output_path: []const u8, check_only: bool) !void {
    const cwd = std.Io.Dir.cwd();
    const source = try cwd.readFileAlloc(io, scene_path, allocator, .limited(64 * 1024 * 1024));
    const document = try canvas.parseSceneJson(allocator, source);
    var output = try std.Io.Writer.Allocating.initCapacity(allocator, 256 * 1024);
    try canvas.writeSvg(allocator, &output.writer, document.scene, document.svgOptions());
    if (check_only) {
        const existing = try cwd.readFileAlloc(io, output_path, allocator, .limited(64 * 1024 * 1024));
        if (!std.mem.eql(u8, existing, output.written())) {
            std.debug.print("{s} is stale; run `deno task render:readme`\n", .{output_path});
            return error.ReadmeSvgOutOfDate;
        }
        return;
    }
    if (std.fs.path.dirname(output_path)) |directory| try cwd.createDirPath(io, directory);
    try cwd.writeFile(io, .{ .sub_path = output_path, .data = output.written() });
}

fn validateArtifacts(artifacts: Artifacts, scenario: Scenario) !void {
    if (!std.mem.startsWith(u8, artifacts.scene, "{\"schema\":\"native.canvas.scene\"")) return error.InvalidSceneArtifact;
    if (!std.mem.startsWith(u8, artifacts.svg, "<svg")) return error.InvalidSvgArtifact;
    if (!std.mem.startsWith(u8, artifacts.png, &canvas.png.signature)) return error.InvalidPngArtifact;
    const artifacts_to_scan = [_][]const u8{ artifacts.manifest, artifacts.scene, artifacts.semantics, artifacts.svg };
    for (artifacts_to_scan) |artifact| {
        if (std.mem.indexOf(u8, artifact, "token=") != null or
            std.mem.indexOf(u8, artifact, "/Users/") != null or
            std.mem.indexOf(u8, artifact, "/workspace/") != null or
            std.mem.indexOf(u8, artifact, "127.0.0.1") != null)
        {
            return error.SnapshotContainsPrivateRuntimeData;
        }
    }
    const required: []const []const u8 = switch (scenario) {
        .terminal_default => &.{ "Terminal viewport", "zsh" },
        .agent_acp_review => &.{ "Codex ACP", "hyper_term.lsp.query", "Allow once", "Brokered read-only tool" },
    };
    for (required) |needle| {
        if (std.mem.indexOf(u8, artifacts.scene, needle) == null and std.mem.indexOf(u8, artifacts.semantics, needle) == null) {
            std.debug.print("snapshot {s} is missing required UX marker {s}\n", .{ scenario.slug(), needle });
            return error.SnapshotMissingUxMarker;
        }
    }
}

fn writeArtifact(io: std.Io, allocator: std.mem.Allocator, directory: []const u8, name: []const u8, data: []const u8) !void {
    const path = try std.fmt.allocPrint(allocator, "{s}/{s}", .{ directory, name });
    try std.Io.Dir.cwd().writeFile(io, .{ .sub_path = path, .data = data });
}

fn expectArtifact(io: std.Io, allocator: std.mem.Allocator, directory: []const u8, name: []const u8, expected: []const u8) !void {
    const path = try std.fmt.allocPrint(allocator, "{s}/{s}", .{ directory, name });
    const existing = std.Io.Dir.cwd().readFileAlloc(io, path, allocator, .limited(64 * 1024 * 1024)) catch |err| {
        std.debug.print("{s} is missing; run `deno task snapshot:update -- {s}`\n", .{ path, std.fs.path.basename(directory) });
        return err;
    };
    if (!std.mem.eql(u8, existing, expected)) {
        std.debug.print("{s} is stale; run `deno task snapshot:update -- {s}`\n", .{ path, std.fs.path.basename(directory) });
        return error.SnapshotOutOfDate;
    }
}

fn sha256Hex(data: []const u8) [64]u8 {
    var digest: [32]u8 = undefined;
    std.crypto.hash.sha2.Sha256.hash(data, &digest, .{});
    return std.fmt.bytesToHex(digest, .lower);
}

fn boolText(value: bool) []const u8 {
    return if (value) "true" else "false";
}

test "snapshot scenarios have stable slugs" {
    try std.testing.expectEqual(Scenario.terminal_default, try Scenario.parse("terminal-default"));
    try std.testing.expectEqualStrings("agent-acp-review", Scenario.agent_acp_review.slug());
    try std.testing.expectError(error.UnknownSnapshotScenario, Scenario.parse("unknown"));
}
