const std = @import("std");
const native_sdk = @import("native_sdk");
const main = @import("main.zig");

const canvas = native_sdk.canvas;
const geometry = native_sdk.geometry;
const testing = std.testing;

const Markup = canvas.MarkupView(main.Model, main.Msg);

fn buildTree(arena: std.mem.Allocator, model: *const main.Model) !main.HyperTermUi.Tree {
    var ui = main.HyperTermUi.init(arena);
    return ui.finalize(main.rootView(&ui, model));
}

fn interpretTree(arena: std.mem.Allocator, model: *const main.Model) !main.HyperTermUi.Tree {
    var view = try Markup.init(arena, main.app_markup);
    var ui = main.HyperTermUi.init(arena);
    return ui.finalize(try view.build(&ui, model));
}

fn findByText(widget: canvas.Widget, kind: canvas.WidgetKind, value: []const u8) ?canvas.Widget {
    if (widget.kind == kind and std.mem.eql(u8, widget.text, value)) return widget;
    for (widget.children) |child| {
        if (findByText(child, kind, value)) |found| return found;
    }
    return null;
}

fn findByLabel(widget: canvas.Widget, value: []const u8) ?canvas.Widget {
    if (std.mem.eql(u8, widget.semantics.label, value)) return widget;
    for (widget.children) |child| {
        if (findByLabel(child, value)) |found| return found;
    }
    return null;
}

fn findAnyByText(widget: canvas.Widget, value: []const u8) ?canvas.Widget {
    if (std.mem.eql(u8, widget.text, value)) return widget;
    for (widget.children) |child| {
        if (findAnyByText(child, value)) |found| return found;
    }
    return null;
}

fn containsText(widget: canvas.Widget, value: []const u8) bool {
    if (std.mem.indexOf(u8, widget.text, value) != null) return true;
    for (widget.children) |child| {
        if (containsText(child, value)) return true;
    }
    return false;
}

fn textOccurrenceCount(widget: canvas.Widget, value: []const u8) usize {
    var count: usize = @intFromBool(std.mem.indexOf(u8, widget.text, value) != null);
    for (widget.children) |child| count += textOccurrenceCount(child, value);
    return count;
}

fn widgetCount(widget: canvas.Widget) usize {
    var count: usize = 1;
    for (widget.children) |child| count += widgetCount(child);
    return count;
}

fn pendingFetchIndexByKey(fx: *main.Effects, key: u64) ?usize {
    for (0..fx.pendingFetchCount()) |index| {
        if (fx.pendingFetchAt(index).?.key == key) return index;
    }
    return null;
}

test "ACP execution context stays compact until the user inspects it" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithProviders(terminal_url, agent_url, "codex-acp");
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_codex_acp_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"session_id":2,"status":"ready","error":null,"context":{"schema_version":1,"sequence":2,"event_id":"11111111-1111-4111-8111-111111111111","recorded_at_ms":1,"task_id":"22222222-2222-4222-8222-222222222222","run_id":null,"operation_id":null,"causation_id":"33333333-3333-4333-8333-333333333333","correlation_id":"33333333-3333-4333-8333-333333333333","payload":{"type":"agent_execution_context_recorded","context":{"provider_id":"codex-acp","protocol":"acp","thread_id":"thread-1","receipts":[{"schema_version":1,"context_id":"agent-provider","context_revision":1,"mode":"hermetic","context_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","environment_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","clear_inherited":true,"bindings":[{}],"credential_bindings":[{}]},{"schema_version":1,"context_id":"mcp:hyper_term","context_revision":1,"mode":"hermetic","context_digest":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","environment_digest":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","clear_inherited":true,"bindings":[],"credential_bindings":[]}]}}},"document":{"revision":2,"blocks":[]}}
        ,
    } }, &fx);

    try testing.expect(model.hasAgentExecutionContext());
    try testing.expectEqualStrings("Hermetic · 2 contexts", model.agentExecutionContextSummary());
    try testing.expectEqual(@as(usize, 2), model.agentExecutionContexts().len);
    try testing.expectEqualStrings("agent-provider", model.agentExecutionContexts()[0].contextId());
    try testing.expectEqualStrings("aaaaaaaa", model.agentExecutionContexts()[0].digestPrefix());

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const arena = arena_state.allocator();
    var tree = try buildTree(arena, &model);
    const inspect = findByLabel(tree.root, "Inspect Agent execution context").?;
    try testing.expect(findByLabel(tree.root, "Agent execution context details") == null);
    main.update(&model, tree.msgForPointer(inspect.id, .up).?, &fx);

    tree = try buildTree(arena, &model);
    try testing.expect(findByLabel(tree.root, "Agent execution context details") != null);
    try testing.expect(containsText(tree.root, "mcp:hyper_term"));
    try testing.expect(containsText(tree.root, "1 environment bindings · 1 credential references"));
    try testing.expect(containsText(tree.root, "cccccccc"));
}

test "ACP execution context rejects uncorrelated evidence" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithProviders(terminal_url, agent_url, "codex-acp");
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_codex_acp_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"session_id":2,"status":"ready","context":{"event_id":"11111111-1111-4111-8111-111111111111","causation_id":"22222222-2222-4222-8222-222222222222","correlation_id":"33333333-3333-4333-8333-333333333333","payload":{"type":"agent_execution_context_recorded","context":{"provider_id":"codex-acp","protocol":"acp","thread_id":"thread-1","receipts":[{"schema_version":1,"context_id":"agent-provider","context_revision":1,"mode":"hermetic","context_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","environment_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","clear_inherited":true}]}}},"document":{"revision":2,"blocks":[]}}
        ,
    } }, &fx);

    try testing.expect(!model.hasAgentExecutionContext());
    try testing.expectEqual(main.AgentTurnStatus.failed, model.agent_turn_status);
    try testing.expectEqualStrings("Agent execution context evidence was invalid", model.agentError());
}

test "Agent snapshot renders trusted operation and approval blocks" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"waiting_approval","error":null,"pending_operation_id":"11111111-1111-4111-8111-111111111111","document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000001","kind":"task","payload":{"type":"task","title":"Agent"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000002","kind":"message","payload":{"type":"message","role":"user","text":"What changed?"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000003","kind":"message","payload":{"type":"message","role":"agent","text":"The Agent tab now streams **BlockDocument** messages."}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000004","block_revision":3,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"11111111-1111-4111-8111-111111111111","kind":{"other":"codex_shell"},"summary":"touch forbidden","risk":"external_effect","state":"waiting_human"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000005","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"11111111-1111-4111-8111-111111111111","operation_revision":3,"approval":{"detail":{"schema_version":1,"operation_id":"11111111-1111-4111-8111-111111111111","operation_revision":3,"action_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","action":{"type":"shell","program":"touch","argv":["forbidden"],"cwd":"/tmp","environment_keys":[]},"risk":"external_effect","effective_capabilities":[],"opaque_effect":false},"detail_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
        \\]}}
        ,
    } }, &fx);

    try testing.expectEqual(main.AgentTurnStatus.waiting_approval, model.agent_turn_status);
    try testing.expectEqual(@as(usize, 5), model.agentBlocks().len);
    try testing.expect(model.agentBlocks()[0].isDiagnostic());
    try testing.expect(std.mem.indexOf(u8, model.agentBlocks()[0].content(), "title: Agent") != null);
    try testing.expectEqualStrings("What changed?", model.agentBlocks()[1].content());
    try testing.expectEqualStrings("The Agent tab now streams **BlockDocument** messages.", model.agentBlocks()[2].content());
    try testing.expect(model.agentBlocks()[3].isOperation());
    try testing.expectEqualStrings("Codex shell request", model.agentBlocks()[3].operationKindLabel());
    try testing.expect(model.agentBlocks()[4].isApprovalPending());
    try testing.expectEqual(@as(u64, 3), model.agentBlocks()[4].operation_revision);

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(containsText(tree.root, "What changed?"));
    try testing.expect(containsText(tree.root, "BlockDocument"));
    try testing.expect(containsText(tree.root, "touch forbidden"));
    try testing.expect(containsText(tree.root, "Program: touch"));
    try testing.expect(containsText(tree.root, "[0] forbidden"));
    try testing.expect(containsText(tree.root, "Allow unavailable until Rust can enforce"));
    try testing.expect(findByLabel(tree.root, "Pending Agent approval actions") != null);
    try testing.expect(containsText(tree.root, "Approval required"));
    try testing.expect(!containsText(tree.root, "Decision controls"));
    try testing.expect(!containsText(tree.root, "Approval actions are pinned below"));
    try testing.expectEqual(@as(usize, 1), textOccurrenceCount(tree.root, "Program: touch"));
    try testing.expect(findByLabel(tree.root, "Agent prompt composer") != null);
    try testing.expect(findByLabel(tree.root, "Stop Agent turn") != null);
    const tokens = main.hyperTermTokens(&model);
    const sweep = canvas.LayoutAuditSweepOptions{
        .tokens = tokens,
        .min_size = geometry.SizeF.init(main.window_min_width, main.window_min_height),
        .default_size = geometry.SizeF.init(main.window_width, main.window_height),
    };
    try canvas.expectLayoutAuditSweepClean(testing.allocator, tree.root, sweep);
    try canvas.expectA11yAuditSweepClean(testing.allocator, tree.root, .{
        .tokens = tokens,
        .min_size = sweep.min_size,
        .default_size = sweep.default_size,
    });

    const reject = findByText(tree.root, .button, "Reject").?;
    model.agent_pending_prompts[1].set("Retry the same GenUI request");
    main.update(&model, tree.msgForPointer(reject.id, .up).?, &fx);
    try testing.expect(model.agentPermissionBusy());
    const request = fx.pendingFetchAt(pendingFetchIndexByKey(&fx, main.agent_permission_effect_key_base + 2).?).?;
    try testing.expectEqual(std.http.Method.POST, request.method);
    try testing.expectEqualStrings(
        "http://127.0.0.1:55321/agent/session/permission?token=abcdef0123456789abcdef0123456789&session_id=2",
        request.url,
    );
    try testing.expectEqualStrings(
        "{\"operation_id\":\"11111111-1111-4111-8111-111111111111\",\"expected_revision\":3,\"approval_detail_digest\":\"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\",\"decision\":\"reject_once\"}",
        request.body,
    );

    main.update(&model, .{ .agent_permission_decided = .{
        .key = main.agent_permission_effect_key_base + 2,
        .status = 202,
        .body = "{\"session_id\":2,\"status\":\"running\"}",
    } }, &fx);
    try testing.expect(!model.agentPermissionBusy());
    try testing.expectEqual(main.AgentTurnStatus.running, model.agent_turn_status);
    try testing.expectEqualStrings("Retry the same GenUI request", model.agentComposerText());

    const resolved_tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(findByLabel(resolved_tree.root, "Pending Agent approval actions") == null);
}

test "restored Agent history archives approvals from the previous runtime" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"ready","error":null,"history_restored":true,"document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000081","kind":"message","payload":{"type":"message","role":"user","text":"Keep this after restart"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000082","block_revision":3,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"88888888-8888-4888-8888-888888888888","kind":"shell","summary":"Previous runtime command","risk":"external_effect","state":"waiting_human"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000083","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"88888888-8888-4888-8888-888888888888","operation_revision":3,"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
        \\]}}
        ,
    } }, &fx);

    try testing.expect(model.hasAgentRestoredHistory());
    try testing.expectEqual(@as(usize, 0), model.agent_pending_operation_len);

    var first_arena = std.heap.ArenaAllocator.init(testing.allocator);
    defer first_arena.deinit();
    const first_tree = try buildTree(first_arena.allocator(), &model);
    try testing.expect(findByLabel(first_tree.root, "Recovered Agent history") != null);
    try testing.expect(containsText(first_tree.root, "Conversation restored · provider restarted"));
    try testing.expect(containsText(first_tree.root, "Keep this after restart"));
    const archived = findByText(first_tree.root, .button, "Archived approval").?;
    try testing.expect(findByText(first_tree.root, .button, "Allow once") == null);
    try testing.expect(findByText(first_tree.root, .button, "Reject") == null);
    try testing.expect(findByText(first_tree.root, .button, "Cancel") == null);

    main.update(&model, first_tree.msgForPointer(archived.id, .up).?, &fx);
    var expanded_arena = std.heap.ArenaAllocator.init(testing.allocator);
    defer expanded_arena.deinit();
    const expanded_tree = try buildTree(expanded_arena.allocator(), &model);
    try testing.expect(containsText(expanded_tree.root, "Previous Agent runtime ended before a decision"));
}

test "Agent activity renders compact plans goals diffs terminals and hides low-signal tips" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"completed","error":null,"goal":{"objective":"Ship the compact Agent UI without losing terminal speed","status":"active","token_budget":50000,"tokens_used":1200,"time_used_seconds":90},"document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000031","kind":"message","payload":{"type":"message","role":"agent","text":"Warning: Skill descriptions were shortened to fit the budget.\n\nHi! What are we working on today?"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000030","kind":"message","payload":{"type":"message","role":"agent","text":"Model metadata for gpt-5.6-sol is unavailable"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000035","kind":"message","payload":{"type":"message","role":"thought","text":"Inspecting the workspace before editing."}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000032","kind":"agent_tool_call","payload":{"type":"agent_tool_call","turn_id":"turn-1","call":{"tool_call_id":"edit-1","title":"Edit src/lib.rs","kind":"edit","status":"completed","locations":[{"path":"/workspace/src/lib.rs","line":7}],"content":[{"type":"diff","path":"/workspace/src/lib.rs","patch":"--- a/src/lib.rs\n+++ b/src/lib.rs\n-old\n+new\n","added_lines":1,"removed_lines":1},{"type":"terminal","terminal_id":"terminal-7"}],"raw_input":null,"raw_output":"{\"ok\":true}"}}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000034","kind":"agent_tool_call","payload":{"type":"agent_tool_call","turn_id":"turn-1","call":{"tool_call_id":"exec-1","title":"sed -n '1,240p' Cargo.toml && rg -n '^name' --glob Cargo.toml .","kind":"execute","status":"completed","locations":[],"content":[{"type":"terminal","terminal_id":"terminal-9"}],"raw_input":"{\"command\":\"sed Cargo.toml\"}","raw_output":null}}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000033","kind":"agent_plan","payload":{"type":"agent_plan","turn_id":"turn-1","entries":[{"content":"Inspect the workspace","priority":"high","status":"completed"},{"content":"Polish the notes","priority":"low","status":"pending"},{"content":"Verify the edit after reviewing the complete repository architecture","priority":"medium","status":"in_progress"}]}}
        \\]}}
        ,
    } }, &fx);

    try testing.expectEqual(@as(usize, 2), model.agentBlocks().len);
    try testing.expectEqualStrings("Hi! What are we working on today?", model.agentBlocks()[0].content());
    try testing.expect(model.agentBlocks()[1].isActivity());
    try testing.expectEqualStrings("Processed", model.agentBlocks()[1].activityTitle());
    try testing.expectEqualStrings("completed · 2 tools · 1 file · +1 −1", model.agentBlocks()[1].activityMeta());
    try testing.expectEqual(@as(usize, 1), model.agentBlocks()[1].diffFiles().len);
    try testing.expectEqualStrings("/workspace/src/lib.rs", model.agentBlocks()[1].diffFiles()[0].path());
    try testing.expectEqual(@as(u64, 1), model.agentBlocks()[1].diffFiles()[0].added_lines);
    try testing.expectEqual(@as(u64, 1), model.agentBlocks()[1].diffFiles()[0].removed_lines);
    try testing.expect(!model.agentBlocks()[1].expanded);
    const plan = model.agentPlan().?;
    try testing.expect(!plan.expanded);
    try testing.expectEqualStrings("Plan · Verify the edit after reviewing the comple…", plan.activityTitle());
    try testing.expectEqualStrings("1 / 3", plan.activityMeta());
    try testing.expectEqualStrings(
        "- [x] Inspect the workspace\n- [ ] Polish the notes\n- [ ] Verify the edit after reviewing the complete repository architecture\n",
        plan.content(),
    );
    const goal = model.agentGoal().?;
    try testing.expectEqualStrings(
        "Ship the compact Agent UI without losing terminal speed",
        goal.objective(),
    );
    try testing.expectEqualStrings("active · 1m · 1200 / 50000 tokens", goal.meta());
    try testing.expect(!goal.expanded);

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const arena = arena_state.allocator();
    var tree = try buildTree(arena, &model);
    try testing.expect(!containsText(tree.root, "Skill descriptions were shortened"));
    try testing.expect(!containsText(tree.root, "Model metadata for"));
    try testing.expect(containsText(tree.root, "Hi! What are we working on today?"));
    try testing.expect(containsText(tree.root, "Processed"));
    try testing.expect(containsText(tree.root, "Plan · Verify the edit after reviewing the comple…"));
    try testing.expect(findByLabel(tree.root, "Agent context shelf") != null);
    try testing.expectEqual(@as(f32, 1), findByLabel(tree.root, "Agent turn plan").?.layout.grow);
    try testing.expectEqual(@as(f32, 1), findByLabel(tree.root, "Persistent Agent goal").?.layout.grow);
    try testing.expect(containsText(tree.root, "Goal · Ship the compact Agent UI without losing t…"));
    try testing.expect(containsText(tree.root, "active · 1m · 1200 / 50000 tokens"));
    try testing.expectEqualStrings("chevron-right", findByText(tree.root, .button, "Processed").?.icon);
    try testing.expectEqualStrings("chevron-right", findByText(tree.root, .button, "Plan · Verify the edit after reviewing the comple…").?.icon);
    try testing.expectEqualStrings("chevron-right", findByText(tree.root, .button, "Goal · Ship the compact Agent UI without losing t…").?.icon);
    const goal_actions = findByLabel(tree.root, "Goal actions").?;
    try testing.expect(!goal_actions.state.disabled);
    model.agent_composer_focus_requested = true;
    main.update(&model, tree.msgForPointer(goal_actions.id, .up).?, &fx);
    try testing.expect(!model.agentComposerAutofocus());
    arena_state.deinit();
    arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(findByText(tree.root, .menu_item, "Edit goal") != null);
    try testing.expect(findByText(tree.root, .menu_item, "Pause goal") != null);
    try testing.expect(findByText(tree.root, .menu_item, "Clear goal") != null);

    const edit_goal = findByText(tree.root, .menu_item, "Edit goal").?;
    main.update(&model, tree.msgForPointer(edit_goal.id, .up).?, &fx);
    try testing.expectEqualStrings(
        "/goal Ship the compact Agent UI without losing terminal speed",
        model.agentComposerText(),
    );
    try testing.expect(model.agentGoalEditing());
    try testing.expect(!model.agent_goal_menu_open);
    arena_state.deinit();
    arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(findByLabel(tree.root, "Agent prompt").?.autofocus);

    main.update(&model, .toggle_agent_goal_menu, &fx);
    arena_state.deinit();
    arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    tree = try buildTree(arena_state.allocator(), &model);
    const pause_goal = findByText(tree.root, .menu_item, "Pause goal").?;
    main.update(&model, tree.msgForPointer(pause_goal.id, .up).?, &fx);
    const goal_request = fx.pendingFetchAt(pendingFetchIndexByKey(&fx, main.agent_goal_effect_key_base + 2).?).?;
    try testing.expectEqual(std.http.Method.POST, goal_request.method);
    try testing.expectEqualStrings(
        "http://127.0.0.1:55321/agent/session/turn?token=abcdef0123456789abcdef0123456789&session_id=2",
        goal_request.url,
    );
    try testing.expectEqualStrings("/goal pause", goal_request.body);
    try testing.expect(model.agentGoalActionDisabled());
    main.update(&model, .{ .agent_goal_updated = .{
        .key = main.agent_goal_effect_key_base + 2,
        .status = 202,
        .body = "{\"session_id\":2,\"status\":\"ready\"}",
    } }, &fx);
    try testing.expect(!model.agentGoalActionDisabled());
    try testing.expectEqual(@as(usize, 1), fx.pendingTimerCount());
    try testing.expectEqualStrings("/goal resume", main.AgentGoalAction.resume_goal.command());
    try testing.expectEqualStrings("/goal clear", main.AgentGoalAction.clear_goal.command());

    main.update(&model, .toggle_agent_goal, &fx);
    arena_state.deinit();
    arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    tree = try buildTree(arena_state.allocator(), &model);
    try testing.expectEqualStrings("chevron-down", findByText(tree.root, .button, "Goal · Ship the compact Agent UI without losing t…").?.icon);
    try testing.expect(containsText(tree.root, "Ship the compact Agent UI without losing terminal speed"));

    main.update(&model, .{ .toggle_agent_block = plan.id }, &fx);
    arena_state.deinit();
    arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    tree = try buildTree(arena_state.allocator(), &model);
    try testing.expectEqualStrings("chevron-down", findByText(tree.root, .button, "Plan · Verify the edit after reviewing the comple…").?.icon);

    main.update(&model, .{ .toggle_agent_block = model.agentBlocks()[1].id }, &fx);
    arena_state.deinit();
    arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    tree = try buildTree(arena_state.allocator(), &model);
    try testing.expectEqualStrings("chevron-down", findByText(tree.root, .button, "Processed").?.icon);
    try testing.expect(containsText(tree.root, "Inspecting the workspace before editing."));
    try testing.expect(containsText(tree.root, "Edit src/lib.rs"));
    try testing.expect(containsText(tree.root, "Run shell command"));
    try testing.expect(containsText(tree.root, "/workspace/src/lib.rs"));
    try testing.expect(containsText(tree.root, "+new"));
    try testing.expect(containsText(tree.root, "terminal-7"));
    try testing.expect(findByLabel(tree.root, "Changed files") != null);
    try testing.expect(findByLabel(tree.root, "Changed file /workspace/src/lib.rs, plus 1, minus 1") != null);
    const tokens = main.hyperTermTokens(&model);
    const sweep = canvas.LayoutAuditSweepOptions{
        .tokens = tokens,
        .min_size = geometry.SizeF.init(main.window_min_width, main.window_min_height),
        .default_size = geometry.SizeF.init(main.window_width, main.window_height),
    };
    try canvas.expectLayoutAuditSweepClean(testing.allocator, tree.root, sweep);
    try canvas.expectA11yAuditSweepClean(testing.allocator, tree.root, .{
        .tokens = tokens,
        .min_size = sweep.min_size,
        .default_size = sweep.default_size,
    });
}

test "Agent system notices remain one line until explicitly expanded" {
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices("", agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"completed","error":null,"document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000039","kind":"message","payload":{"type":"message","role":"system","text":"Provider restored a bounded session notice."}}
        \\]}}
        ,
    } }, &fx);

    try testing.expectEqual(@as(usize, 1), model.agentBlocks().len);
    try testing.expect(model.agentBlocks()[0].isSystemMessage());
    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    var tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(containsText(tree.root, "Session notice"));
    try testing.expect(!containsText(tree.root, "Provider restored"));

    main.update(&model, .{ .toggle_agent_block = model.agentBlocks()[0].id }, &fx);
    arena_state.deinit();
    arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(containsText(tree.root, "Provider restored a bounded session notice."));
}

test "schema v4 known blocks use Native renderers while unsupported blocks remain inert diagnostics" {
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices("", agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"completed","document":{"revision":8,"blocks":[
        \\  {"schema_version":4,"block_id":"00000000-0000-4000-8000-000000000071","block_revision":1,"kind":"task","render_slot":"session_header","trust_class":"trusted_chrome","lifecycle":"running","attention":"none","payload":{"type":"task","title":"codex-acp Agent session 9"}},
        \\  {"schema_version":4,"block_id":"00000000-0000-4000-8000-000000000072","block_revision":2,"kind":"receipt","render_slot":"timeline","trust_class":"trusted_chrome","lifecycle":"succeeded","attention":"none","payload":{"type":"operation_receipt","operation_id":"88888888-8888-4888-8888-888888888888","operation_revision":2,"executor":"hyper-term-daemon","succeeded":true,"outcome":"succeeded","summary":"Receipt evidence","result_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}},
        \\  {"schema_version":4,"block_id":"00000000-0000-4000-8000-000000000073","block_revision":3,"kind":"terminal","render_slot":"timeline","trust_class":"trusted_chrome","lifecycle":"running","attention":"none","payload":{"type":"terminal","terminal_id":"77777777-7777-4777-8777-777777777777","command":"cargo test","byte_count":4096}},
        \\  {"schema_version":4,"block_id":"00000000-0000-4000-8000-000000000074","block_revision":1,"kind":"review","render_slot":"attention","trust_class":"trusted_chrome","lifecycle":"succeeded","attention":"review_ready","payload":{"type":"review","summary":"Review is ready"}},
        \\  {"schema_version":4,"block_id":"00000000-0000-4000-8000-000000000075","block_revision":1,"kind":"diagnostic","render_slot":"attention","trust_class":"trusted_chrome","lifecycle":"failed","attention":"failed","payload":{"type":"diagnostic","code":"daemon_protocol","message":"Projection mismatch"}},
        \\  {"schema_version":99,"block_id":"00000000-0000-4000-8000-000000000076","block_revision":1,"kind":"future_kind","render_slot":"timeline","trust_class":"untrusted_content","lifecycle":"draft","attention":"none","payload":{"type":"future_payload"}}
        \\]}}
        ,
    } }, &fx);

    try testing.expectEqual(@as(usize, 6), model.agentBlocks().len);
    try testing.expect(model.agentBlocks()[0].isTask());
    try testing.expectEqualStrings("codex-acp Agent session 9", model.agentBlocks()[0].content());
    try testing.expectEqualStrings("running", model.agentBlocks()[0].activityMeta());
    try testing.expect(model.agentBlocks()[1].kind == .receipt);
    try testing.expect(model.agentBlocks()[2].kind == .terminal);
    try testing.expect(model.agentBlocks()[3].kind == .review);
    for (model.agentBlocks()[4..]) |*block| {
        try testing.expect(block.isDiagnostic());
        try testing.expect(std.mem.indexOf(u8, block.content(), "exposes no actions") != null);
    }
    try testing.expect(std.mem.indexOf(u8, model.agentBlocks()[1].content(), "Receipt evidence") != null);
    try testing.expect(std.mem.indexOf(u8, model.agentBlocks()[1].content(), "executor: hyper-term-daemon") != null);
    try testing.expect(std.mem.indexOf(u8, model.agentBlocks()[2].content(), "terminal:") != null);
    try testing.expect(std.mem.indexOf(u8, model.agentBlocks()[3].content(), "Review is ready") != null);
    try testing.expect(std.mem.indexOf(u8, model.agentBlocks()[4].content(), "daemon_protocol") != null);
    try testing.expect(std.mem.indexOf(u8, model.agentBlocks()[5].content(), "schema_version: 99") != null);

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(findByLabel(tree.root, "Agent session header") != null);
    try testing.expect(findByLabel(tree.root, "Agent attention blocks") != null);
    try testing.expectEqual(@as(usize, 4), main.agentTimelineOptions(&model).item_count);
    try testing.expect(findByLabel(tree.root, "codex-acp Agent session 9") != null);
    try testing.expect(findByLabel(tree.root, "Operation receipt") != null);
    try testing.expect(findByLabel(tree.root, "Agent terminal") != null);
    try testing.expect(findByLabel(tree.root, "Review ready") != null);
    try testing.expect(findByLabel(tree.root, "Agent protocol diagnostic") != null);
    try testing.expect(containsText(tree.root, "Projection mismatch"));
    try testing.expect(containsText(tree.root, "future_kind"));
}

test "Task Contracts and authenticated human shell receipts have Native evidence renderers" {
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices("", agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"completed","document":{"revision":2,"blocks":[
        \\  {"schema_version":4,"block_id":"00000000-0000-4000-8000-000000000091","block_revision":1,"kind":"task_contract","trust_class":"trusted_chrome","payload":{"type":"task_contract","contract":{"schema_version":1,"contract_id":"11111111-1111-4111-8111-111111111111","task_id":"22222222-2222-4222-8222-222222222222","revision":2,"digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","draft":{"intent":"delegate","goal":"Implement the accepted ADRs"}}}},
        \\  {"schema_version":4,"block_id":"00000000-0000-4000-8000-000000000092","block_revision":2,"kind":"terminal","trust_class":"untrusted_content","payload":{"type":"human_shell_command","receipt":{"command_id":"33333333-3333-4333-8333-333333333333","task_id":"22222222-2222-4222-8222-222222222222","command_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","command":"cargo test TOKEN=[REDACTED]","cwd":"/workspace","exit_code":0,"started_at_ms":1,"finished_at_ms":2}}}
        \\]}}
        ,
    } }, &fx);

    try testing.expectEqual(@as(usize, 2), model.agentBlocks().len);
    try testing.expect(model.agentBlocks()[0].kind == .contract);
    try testing.expect(model.agentBlocks()[0].isSessionHeaderBlock());
    try testing.expect(model.agentBlocks()[1].kind == .human_shell);
    try testing.expect(model.agentBlocks()[1].isTimelineBlock());
    try testing.expect(std.mem.indexOf(u8, model.agentBlocks()[0].content(), "Implement the accepted ADRs") != null);
    try testing.expect(std.mem.indexOf(u8, model.agentBlocks()[1].content(), "[REDACTED]") != null);

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(findByLabel(tree.root, "Agent session header") != null);
    try testing.expectEqual(@as(usize, 1), main.agentTimelineOptions(&model).item_count);
    try testing.expect(findByLabel(tree.root, "Task Contract") != null);
    try testing.expect(findByLabel(tree.root, "Human shell command") != null);
}

test "empty ACP plans remain hidden as low-signal activity" {
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices("", agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"completed","error":null,"document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000036","kind":"agent_plan","payload":{"type":"agent_plan","entries":[]}}
        \\]}}
        ,
    } }, &fx);

    try testing.expect(model.agentPlan() == null);
    try testing.expectEqual(@as(usize, 0), model.agentBlocks().len);
}

test "ACP reasoning is one collapsed disclosure instead of transcript prose" {
    var model = main.initialModel();
    model.session_slots[0].mode = .agent;
    model.session_slots[0].title = "Agent";
    model.agent_turn_status = .completed;
    model.agent_block_count = 1;
    model.agent_blocks[0].id = 41;
    model.agent_blocks[0].kind = .message;
    model.agent_blocks[0].role = .thought;
    const thought = "Searching repository\n\nPlanning concise response\n\nConsolidating result";
    @memcpy(model.agent_blocks[0].content_storage[0..thought.len], thought);
    model.agent_blocks[0].content_len = thought.len;

    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;
    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    var tree = try buildTree(arena_state.allocator(), &model);
    try testing.expectEqualStrings("chevron-right", findByText(tree.root, .button, "Processed").?.icon);

    main.update(&model, .{ .toggle_agent_block = 41 }, &fx);
    arena_state.deinit();
    arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    tree = try buildTree(arena_state.allocator(), &model);
    try testing.expectEqualStrings("chevron-down", findByText(tree.root, .button, "Processed").?.icon);
}

test "Agent stream uses a tail-anchored variable timeline with stable block identity" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    const snapshot =
        \\{"status":"running","error":null,"document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000041","kind":"message","payload":{"type":"message","role":"agent","text":"Streaming response"}}
        \\]}}
    ;
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body = snapshot,
    } }, &fx);
    const first_id = model.agentBlocks()[0].id;
    const options = main.agentTimelineOptions(&model);
    try testing.expectEqual(@as(usize, 1), options.item_count);
    try testing.expectEqual(@as(u64, 0), options.index_base);
    try testing.expect(options.extent_estimate != null);
    try testing.expect(options.anchor == .trailing);
    try testing.expect(options.extent_estimate.?(options.extent_context, 0) > 0);

    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body = snapshot,
    } }, &fx);
    try testing.expectEqual(first_id, model.agentBlocks()[0].id);
}

test "desktop registers product and contract markup as hot reload fragments" {
    try testing.expectEqual(@as(usize, 2), main.hyper_term_fragments.len);
    try testing.expectEqualStrings("src/app.native", main.hyper_term_fragments[0].path);
    try testing.expectEqualStrings("src/agent_block_contract.native", main.hyper_term_fragments[1].path);
}

test "Agent timeline mounts only a tail window at the full retained block bound" {
    var model = main.initialModel();
    model.session_slots[0].mode = .agent;
    model.session_slots[0].title = "Agent";
    model.agent_block_count = main.max_agent_blocks;
    model.agent_block_index_base = 4_096;
    for (model.agent_blocks[0..model.agent_block_count], 0..) |*block, index| {
        block.id = @intCast(index + 1);
        block.kind = .message;
        block.role = .agent;
        const text = std.fmt.bufPrint(&block.content_storage, "Message {d}", .{index}) catch unreachable;
        block.content_len = text.len;
    }

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    const timeline = findByLabel(tree.root, "Agent blocks").?;

    try testing.expectEqual(canvas.WidgetKind.scroll_view, timeline.kind);
    try testing.expect(timeline.layout.virtualized);
    try testing.expectEqual(main.max_agent_blocks, timeline.layout.virtual_item_count);
    try testing.expect(timeline.layout.virtual_first_index > 0);
    try testing.expect(timeline.children.len < main.max_agent_blocks / 2);
    try testing.expect(containsText(timeline, "Message 127"));
    try testing.expect(widgetCount(tree.root) < 220);
}

test "Agent history search filters the virtual transcript without copying blocks" {
    var model = main.initialModel();
    model.session_slots[0].mode = .agent;
    model.session_slots[0].title = "Agent";
    model.agent_search_open = true;
    model.agent_search_buffer.set("readme");
    model.agent_block_count = 3;
    const messages = [_][]const u8{
        "Updated README.md release notes",
        "Ran the complete test suite",
        "Reviewed docs/README-design.md",
    };
    for (model.agent_blocks[0..model.agent_block_count], messages, 0..) |*block, message, index| {
        block.id = @intCast(index + 1);
        block.kind = .message;
        block.role = .agent;
        @memcpy(block.content_storage[0..message.len], message);
        block.content_len = message.len;
    }

    const options = main.agentTimelineOptions(&model);
    try testing.expectEqual(@as(usize, 2), model.agentSearchResultCount());
    try testing.expectEqual(@as(usize, 2), options.item_count);
    try testing.expectEqual(@as(u64, 0), options.index_base);
    try testing.expectEqual(@as(@TypeOf(options.anchor), .leading), options.anchor);

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(findByLabel(tree.root, "Agent history search") != null);
    try testing.expect(containsText(tree.root, "Updated README.md release notes"));
    try testing.expect(containsText(tree.root, "Reviewed docs/README-design.md"));
    try testing.expect(!containsText(tree.root, "Ran the complete test suite"));
}

test "closing Agent history search restores the complete transcript" {
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    var model = main.initialModel();
    model.session_slots[0].mode = .agent;
    main.update(&model, .open_agent_search, &fx);
    model.agent_search_buffer.set("README");
    try testing.expect(model.agentSearchOpen());

    main.update(&model, .close_agent_search, &fx);
    try testing.expect(!model.agentSearchOpen());
    try testing.expectEqualStrings("", model.agentSearchText());
}

test "Agent conversation uses responsive reading and composer rails" {
    var model = main.initialModel();
    model.session_slots[0].mode = .agent;
    model.session_slots[0].title = "Agent";

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);

    const reading_rail = findByLabel(tree.root, "Agent reading rail").?;
    const composer_rail = findByLabel(tree.root, "Agent composer rail").?;
    try testing.expectEqual(@as(f32, 1), reading_rail.layout.grow);
    try testing.expectEqual(@as(f32, 0), composer_rail.layout.grow);
    try testing.expectEqual(@as(f32, 0), reading_rail.layout.min_size.width);
    try testing.expectEqual(@as(f32, 0), composer_rail.layout.min_size.width);
}

test "brokered MCP approvals show canonical arguments and expose exact Allow once" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"waiting_approval","error":null,"pending_operation_id":"44444444-4444-4444-8444-444444444444","document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000021","block_revision":3,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"44444444-4444-4444-8444-444444444444","kind":"mcp_tool","summary":"Build a bounded diff review","risk":"read_only","state":"waiting_human"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000022","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"44444444-4444-4444-8444-444444444444","operation_revision":3,"approval":{"detail":{"schema_version":1,"operation_id":"44444444-4444-4444-8444-444444444444","operation_revision":3,"action_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","action":{"type":"brokered_mcp_tool","server_id":"hyper-term","tool_name":"hyper_term.lsp.query","canonical_arguments_preview":"{\n  \"documentPath\": \"src/main.ts\",\n  \"method\": \"textDocument/hover\"\n}","arguments_bytes":4096,"arguments_truncated":true,"arguments_digest":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","proposal_digest":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"},"risk":"read_only","effective_capabilities":["mcp.tool"],"opaque_effect":false},"detail_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
        \\]}}
        ,
    } }, &fx);

    try testing.expectEqual(@as(usize, 2), model.agentBlocks().len);
    try testing.expect(model.agentBlocks()[1].canAllowOnce());
    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(containsText(tree.root, "Brokered read-only tool · receipt recorded"));
    try testing.expect(containsText(tree.root, "Tool: hyper_term.lsp.query"));
    try testing.expect(containsText(tree.root, "src/main.ts"));
    try testing.expect(containsText(tree.root, "textDocument/hover"));
    try testing.expect(containsText(tree.root, "Canonical arguments (4096 bytes, preview truncated)"));
    try testing.expect(containsText(tree.root, "Arguments SHA-256"));
    try testing.expect(containsText(tree.root, "Proposal SHA-256"));
    try testing.expect(!containsText(tree.root, "Allow unavailable until Rust can enforce"));
    const allow = findByText(tree.root, .button, "Allow once").?;
    main.update(&model, tree.msgForPointer(allow.id, .up).?, &fx);
    const request = fx.pendingFetchAt(pendingFetchIndexByKey(&fx, main.agent_permission_effect_key_base + 2).?).?;
    try testing.expectEqualStrings(
        "{\"operation_id\":\"44444444-4444-4444-8444-444444444444\",\"expected_revision\":3,\"approval_detail_digest\":\"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\",\"decision\":\"allow_once\"}",
        request.body,
    );
}

test "local MCP server launch approvals expose the reviewed sandbox boundary" {
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices("", agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"waiting_approval","pending_operation_id":"34343434-3434-4434-8434-343434343434","document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000091","block_revision":1,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"34343434-3434-4434-8434-343434343434","kind":"mcp_server_launch","summary":"Start reviewed local MCP server files","risk":"external_effect","state":"waiting_human"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000092","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"34343434-3434-4434-8434-343434343434","operation_revision":1,"approval":{"detail":{"schema_version":1,"operation_id":"34343434-3434-4434-8434-343434343434","operation_revision":1,"action_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","action":{"type":"mcp_server_launch","server_id":"files","executable":"/usr/local/bin/files-mcp","executable_sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","argument_count":2,"arguments_digest":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","working_directory":"/workspace","sandbox_profile_digest":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"},"risk":"external_effect","effective_capabilities":["mcp.server.launch"],"opaque_effect":false},"detail_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
        \\]}}
        ,
    } }, &fx);

    const approval = &model.agentBlocks()[1];
    try testing.expect(approval.isLocalMcpLaunchReview());
    try testing.expect(approval.canAllowOnce());
    try testing.expectEqualStrings("Local MCP server launch", approval.operationKindLabel());
    try testing.expect(std.mem.indexOf(u8, approval.approvalDetail(), "Sandbox profile SHA-256") != null);

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(containsText(tree.root, "Reviewed local MCP process · sandbox profile checked"));
    try testing.expect(findByText(tree.root, .button, "Allow once") != null);
}

test "local MCP tool approvals require and expose bound runtime identity" {
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices("", agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"waiting_approval","pending_operation_id":"35353535-3535-4535-8535-353535353535","document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000093","block_revision":1,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"35353535-3535-4535-8535-353535353535","kind":"mcp_tool","summary":"Call the reviewed local MCP tool","risk":"external_effect","state":"waiting_human"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000094","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"35353535-3535-4535-8535-353535353535","operation_revision":1,"approval":{"detail":{"schema_version":1,"operation_id":"35353535-3535-4535-8535-353535353535","operation_revision":1,"action_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","action":{"type":"mcp_tool","server_id":"files","tool_name":"read_file","runtime_identity_digest":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","catalog_digest":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","tool_contract_digest":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee","arguments_digest":"ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"},"risk":"external_effect","effective_capabilities":["mcp.tool"],"opaque_effect":false},"detail_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
        \\]}}
        ,
    } }, &fx);

    const approval = &model.agentBlocks()[1];
    try testing.expect(approval.isLocalMcpReview());
    try testing.expect(approval.canAllowOnce());
    try testing.expect(std.mem.indexOf(u8, approval.approvalDetail(), "Runtime identity SHA-256") != null);
    try testing.expect(std.mem.indexOf(u8, approval.approvalDetail(), "Catalog SHA-256") != null);
    try testing.expect(std.mem.indexOf(u8, approval.approvalDetail(), "Tool contract SHA-256") != null);

    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"waiting_approval","pending_operation_id":"35353535-3535-4535-8535-353535353535","document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000093","block_revision":1,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"35353535-3535-4535-8535-353535353535","kind":"mcp_tool","summary":"Call the reviewed local MCP tool","risk":"external_effect","state":"waiting_human"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000094","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"35353535-3535-4535-8535-353535353535","operation_revision":1,"approval":{"detail":{"schema_version":1,"operation_id":"35353535-3535-4535-8535-353535353535","operation_revision":1,"action_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","action":{"type":"mcp_tool","server_id":"files","tool_name":"read_file","runtime_identity_digest":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","catalog_digest":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","arguments_digest":"ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"},"risk":"external_effect","effective_capabilities":["mcp.tool"],"opaque_effect":false},"detail_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
        \\]}}
        ,
    } }, &fx);
    try testing.expect(!model.agentBlocks()[1].approval_detail_valid);
    try testing.expect(!model.agentBlocks()[1].canAllowOnce());
}

test "remote MCP approval exposes endpoint OAuth scope and opaque boundary" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"waiting_approval","error":null,"pending_operation_id":"45454545-4545-4545-8545-454545454545","document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000061","block_revision":3,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"45454545-4545-4545-8545-454545454545","kind":"remote_mcp_connect","summary":"Connect to reviewed remote MCP server docs","risk":"external_effect","state":"waiting_human"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000062","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"45454545-4545-4545-8545-454545454545","operation_revision":3,"approval":{"detail":{"schema_version":1,"operation_id":"45454545-4545-4545-8545-454545454545","operation_revision":3,"action_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","action":{"type":"remote_mcp_connect","server_id":"docs","endpoint":"https://mcp.example.com/v1","endpoint_identity_digest":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","oauth_resource":"https://mcp.example.com/","auth_audience":"mcp-docs","requested_scopes":["tools.call"],"credential_binding_id":"docs-oauth","tool_call_budget":8,"output_budget_bytes":1048576,"wall_time_budget_ms":60000},"risk":"external_effect","effective_capabilities":["mcp.remote.connect"],"opaque_effect":false},"detail_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
        \\]}}
        ,
    } }, &fx);

    try testing.expectEqual(@as(usize, 2), model.agentBlocks().len);
    try testing.expect(model.agentBlocks()[1].canAllowOnce());
    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(containsText(tree.root, "Remote MCP connection"));
    try testing.expect(containsText(tree.root, "https://mcp.example.com/v1"));
    try testing.expect(containsText(tree.root, "Token audience: mcp-docs"));
    try testing.expect(containsText(tree.root, "Scopes: tools.call"));
    try testing.expect(containsText(tree.root, "Budgets: 8 tool calls"));
    try testing.expect(containsText(tree.root, "redirects and transparent retries are disabled"));
}

test "remote MCP tool approvals expose bound endpoint runtime and contract identities" {
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices("", agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"waiting_approval","pending_operation_id":"36363636-3636-4636-8636-363636363636","document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000095","block_revision":1,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"36363636-3636-4636-8636-363636363636","kind":"remote_mcp_tool","summary":"Call the reviewed remote MCP tool","risk":"external_effect","state":"waiting_human"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000096","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"36363636-3636-4636-8636-363636363636","operation_revision":1,"approval":{"detail":{"schema_version":1,"operation_id":"36363636-3636-4636-8636-363636363636","operation_revision":1,"action_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","action":{"type":"remote_mcp_tool","server_id":"docs","endpoint_identity_digest":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","tool_name":"search","runtime_identity_digest":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","catalog_digest":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee","tool_contract_digest":"ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff","arguments_digest":"1111111111111111111111111111111111111111111111111111111111111111"},"risk":"external_effect","effective_capabilities":["mcp.remote.tool"],"opaque_effect":false},"detail_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
        \\]}}
        ,
    } }, &fx);

    const approval = &model.agentBlocks()[1];
    try testing.expect(approval.isRemoteMcpReview());
    try testing.expect(approval.canAllowOnce());
    try testing.expect(std.mem.indexOf(u8, approval.approvalDetail(), "Endpoint identity SHA-256") != null);
    try testing.expect(std.mem.indexOf(u8, approval.approvalDetail(), "Runtime identity SHA-256") != null);
    try testing.expect(std.mem.indexOf(u8, approval.approvalDetail(), "Tool contract SHA-256") != null);
}

test "reviewed Tier 2 workspace edits expose a compact exact approval" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"waiting_approval","error":null,"pending_operation_id":"55555555-5555-4555-8555-555555555555","document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000031","block_revision":3,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"55555555-5555-4555-8555-555555555555","kind":"file_edit","summary":"Apply 1 reviewed Tier 2 file: src/main.rs","risk":"workspace_write","state":"waiting_human"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000032","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"55555555-5555-4555-8555-555555555555","operation_revision":3,"approval":{"detail":{"schema_version":1,"operation_id":"55555555-5555-4555-8555-555555555555","operation_revision":3,"action_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","action":{"type":"opaque","kind":"hyper_term.workspace.apply","payload_digest":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"},"risk":"workspace_write","effective_capabilities":["workspace.write"],"opaque_effect":false},"detail_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
        \\]}}
        ,
    } }, &fx);

    try testing.expectEqual(@as(usize, 2), model.agentBlocks().len);
    const approval = &model.agentBlocks()[1];
    try testing.expect(approval.canAllowOnce());
    try testing.expect(approval.isWorkspaceReview());
    try testing.expectEqualStrings("Apply 1 reviewed Tier 2 file: src/main.rs", approval.content());
    const options = main.agentTimelineOptions(&model);
    try testing.expectEqual(@as(usize, 1), options.item_count);

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(containsText(tree.root, "Rust-verified Diff · durable apply"));
    try testing.expect(!containsText(tree.root, "Proposal-only safety gate"));
    const allow = findByText(tree.root, .button, "Allow once").?;
    main.update(&model, tree.msgForPointer(allow.id, .up).?, &fx);
    const request = fx.pendingFetchAt(pendingFetchIndexByKey(&fx, main.agent_permission_effect_key_base + 2).?).?;
    try testing.expectEqualStrings(
        "{\"operation_id\":\"55555555-5555-4555-8555-555555555555\",\"expected_revision\":3,\"approval_detail_digest\":\"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\",\"decision\":\"allow_once\"}",
        request.body,
    );
}

test "ACP Tier 2 terminal approvals expose the Rust-backed Allow once action" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"waiting_approval","error":null,"pending_operation_id":"66666666-6666-4666-8666-666666666666","document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000041","block_revision":3,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"66666666-6666-4666-8666-666666666666","kind":"shell","summary":"Agent terminal in Tier 2: cargo test","risk":"external_effect","required_capabilities":["shell","sandbox.isolated_task"],"state":"waiting_human"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000042","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"66666666-6666-4666-8666-666666666666","operation_revision":3,"approval":{"detail":{"schema_version":1,"operation_id":"66666666-6666-4666-8666-666666666666","operation_revision":3,"action_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","action":{"type":"shell","program":"cargo","argv":["test"],"cwd":"/workspace","environment_keys":["LANG"]},"risk":"external_effect","effective_capabilities":["shell","sandbox.isolated_task"],"opaque_effect":false},"detail_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
        \\]}}
        ,
    } }, &fx);

    const approval = &model.agentBlocks()[1];
    try testing.expect(approval.canAllowOnce());
    try testing.expect(approval.isTier2TerminalReview());
    try testing.expectEqualStrings("Isolated Tier 2 command · no ordinary PTY access", approval.approvalBoundaryLabel());

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(containsText(tree.root, "Agent terminal in Tier 2: cargo test"));
    try testing.expect(containsText(tree.root, "Program: cargo"));
    try testing.expect(containsText(tree.root, "[0] test"));
    try testing.expect(containsText(tree.root, "Isolated Tier 2 command · no ordinary PTY access"));
    const operation_id = "66666666-6666-4666-8666-666666666666";
    const cancel = findByText(tree.root, .button, "Cancel").?;
    const reject = findByText(tree.root, .button, "Reject").?;
    const allow = findByText(tree.root, .button, "Allow once").?;
    try testing.expectEqual(
        canvas.globalWidgetId(.button, canvas.uiKey("approval:" ++ operation_id ++ ":cancel")),
        cancel.id,
    );
    try testing.expectEqual(
        canvas.globalWidgetId(.button, canvas.uiKey("approval:" ++ operation_id ++ ":reject")),
        reject.id,
    );
    try testing.expectEqual(
        canvas.globalWidgetId(.button, canvas.uiKey("approval:" ++ operation_id ++ ":allow")),
        allow.id,
    );
    main.update(&model, tree.msgForPointer(allow.id, .up).?, &fx);
    const request = fx.pendingFetchAt(pendingFetchIndexByKey(&fx, main.agent_permission_effect_key_base + 2).?).?;
    try testing.expectEqualStrings(
        "{\"operation_id\":\"66666666-6666-4666-8666-666666666666\",\"expected_revision\":3,\"approval_detail_digest\":\"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\",\"decision\":\"allow_once\"}",
        request.body,
    );
}

test "bound ACP provider permission exposes an Allow once decision" {
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices("", agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"waiting_approval","pending_operation_id":"17171717-1717-4717-8717-171717171717","document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000081","block_revision":1,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"17171717-1717-4717-8717-171717171717","kind":{"other":"agent_shell"},"summary":"Read the requested skill file","risk":"external_effect","required_capabilities":["shell"],"state":"waiting_human"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000082","block_revision":1,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"17171717-1717-4717-8717-171717171717","operation_revision":1,"approval":{"detail":{"schema_version":1,"operation_id":"17171717-1717-4717-8717-171717171717","operation_revision":1,"action_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","action":{"type":"provider_permission","method":"session/request_permission","payload_digest":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","allow_once_available":true},"risk":"external_effect","effective_capabilities":["shell"],"opaque_effect":true},"detail_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":null}}
        \\]}}
        ,
    } }, &fx);

    const approval = &model.agentBlocks()[1];
    try testing.expect(approval.isAgentProviderReview());
    try testing.expect(approval.canAllowOnce());
    try testing.expect(std.mem.indexOf(u8, approval.approvalDetail(), "still-pending request") != null);

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    const allow = findByText(tree.root, .button, "Allow once").?;
    try testing.expect(!containsText(tree.root, "Allow is disabled"));
    main.update(&model, tree.msgForPointer(allow.id, .up).?, &fx);
    const request = fx.pendingFetchAt(pendingFetchIndexByKey(&fx, main.agent_permission_effect_key_base + 2).?).?;
    try testing.expect(std.mem.indexOf(u8, request.body, "\"decision\":\"allow_once\"") != null);
}

test "resolved Agent approval names Allow once explicitly" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"running","error":null,"document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000051","block_revision":4,"kind":"operation","trust_class":"trusted_chrome","payload":{"type":"operation","operation_id":"77777777-7777-4777-8777-777777777777","kind":"mcp_tool","summary":"Read workspace status","risk":"read_only","required_capabilities":[],"state":"authorized"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000052","block_revision":2,"kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"77777777-7777-4777-8777-777777777777","operation_revision":3,"prompt":"Allow this exact operation once?","options":["allow_once","reject_once","cancelled"],"decision":"allow_once"}}
        \\]}}
        ,
    } }, &fx);

    const approval = &model.agentBlocks()[1];
    try testing.expectEqualStrings("Allowed once", approval.approvalTitle());
    try testing.expectEqualStrings("allowed once", approval.decisionLabel());
    try testing.expect(!approval.canAllowOnce());
    const timeline_options = main.agentTimelineOptions(&model);
    try testing.expectEqual(@as(usize, 1), timeline_options.item_count);

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    var tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(!containsText(tree.root, "Decision: allowed once"));
    try testing.expect(findByText(tree.root, .button, "Allow once") == null);
    const disclosure = findByText(tree.root, .button, "Allowed once").?;
    try testing.expectEqualStrings("chevron-right", disclosure.icon);

    main.update(&model, tree.msgForPointer(disclosure.id, .up).?, &fx);
    try testing.expect(model.agentBlocks()[1].expanded);
    arena_state.deinit();
    arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(containsText(tree.root, "Decision: allowed once"));
    try testing.expectEqualStrings("chevron-down", findByText(tree.root, .button, "Allowed once").?.icon);
}

test "Tier 2 results show a bounded Diff before creating workspace approval" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    const source_operation_id = "66666666-6666-4666-8666-666666666666";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body = "{\"session_id\":2,\"status\":\"completed\",\"document\":{\"revision\":1,\"blocks\":[]}}",
    } }, &fx);
    try testing.expect(pendingFetchIndexByKey(&fx, main.agent_tier2_results_effect_key_base + 2) != null);

    main.update(&model, .{ .agent_tier2_results_received = .{
        .key = main.agent_tier2_results_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"results":[{"source_operation_id":"66666666-6666-4666-8666-666666666666","changed_bytes":20,"changed_files":[{"kind":"deleted","path":"README.md","bytes":0,"content_sha256":null},{"kind":"untracked","path":"data.bin","bytes":3,"content_sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"},{"kind":"modified","path":"src/main.rs","bytes":17,"content_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}]}
        ,
    } }, &fx);

    try testing.expectEqual(@as(usize, 1), model.agentTier2Results().len);
    try testing.expectEqual(@as(usize, 1), model.agentTier2Results()[0].deletedFileCount());
    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    var tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(findByLabel(tree.root, "Agent context shelf") != null);
    try testing.expect(containsText(tree.root, "Retained changes"));
    try testing.expect(containsText(tree.root, "3 files · 1 deleted · 20 bytes"));
    try testing.expect(containsText(tree.root, "README.md"));
    try testing.expect(containsText(tree.root, "delete"));
    const review_diff = findByText(tree.root, .button, "Review Diff").?;
    main.update(&model, tree.msgForPointer(review_diff.id, .up).?, &fx);
    const preview_request = fx.pendingFetchAt(pendingFetchIndexByKey(&fx, main.agent_tier2_preview_effect_key_base + 2).?).?;
    try testing.expect(std.mem.endsWith(u8, preview_request.url, "/agent/session/tier2/preview?token=abcdef0123456789abcdef0123456789&session_id=2"));
    try testing.expectEqualStrings(
        "{\"source_operation_id\":\"66666666-6666-4666-8666-666666666666\"}",
        preview_request.body,
    );
    try testing.expect(!model.agentPermissionBusy());

    main.update(&model, .{ .agent_tier2_preview_received = .{
        .key = main.agent_tier2_preview_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"source_operation_id":"66666666-6666-4666-8666-666666666666","result_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","changes":[{"target_path":"README.md","deleted":true,"binary":false,"base_bytes":10,"proposed_bytes":0,"proposed_digest":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","hunks":[{"id":"h0","base_start":1,"base_lines":1,"proposed_start":1,"proposed_lines":0,"patch":"@@ -1 +0,0 @@\n-remove me\n","truncated":false}],"truncated":false},{"target_path":"data.bin","deleted":false,"binary":true,"base_bytes":0,"proposed_bytes":3,"proposed_digest":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","hunks":[],"truncated":false},{"target_path":"src/main.rs","deleted":false,"binary":false,"base_bytes":4,"proposed_bytes":10,"proposed_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","hunks":[{"id":"h1","base_start":1,"base_lines":1,"proposed_start":1,"proposed_lines":1,"patch":"@@ -1 +1 @@\n-old\n+generated\n","truncated":false}],"truncated":false}],"truncated":false}
        ,
    } }, &fx);

    arena_state.deinit();
    arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(containsText(tree.root, "-remove me"));
    try testing.expect(containsText(tree.root, "Binary file · 0 → 3 bytes · SHA-256 cccccccccccc… · no textual Diff"));
    try testing.expect(containsText(tree.root, "+generated"));
    try testing.expect(containsText(tree.root, "Preview only · no workspace permission created"));
    const request_approval = findByText(tree.root, .button, "Request apply approval").?;
    main.update(&model, tree.msgForPointer(request_approval.id, .up).?, &fx);
    const approval_request = fx.pendingFetchAt(pendingFetchIndexByKey(&fx, main.agent_tier2_review_effect_key_base + 2).?).?;
    try testing.expect(std.mem.endsWith(u8, approval_request.url, "/agent/session/tier2/review?token=abcdef0123456789abcdef0123456789&session_id=2"));
    try testing.expectEqualStrings(
        "{\"source_operation_id\":\"66666666-6666-4666-8666-666666666666\"}",
        approval_request.body,
    );
    try testing.expectEqualStrings(source_operation_id, model.agentTier2Results()[0].sourceOperationId());
}

test "untrusted operation metadata cannot enter trusted approval chrome" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body =
        \\{"status":"waiting_approval","error":null,"pending_operation_id":"22222222-2222-4222-8222-222222222222","document":{"blocks":[
        \\  {"block_id":"00000000-0000-4000-8000-000000000010","kind":"operation","trust_class":"untrusted_content","payload":{"type":"operation","operation_id":"22222222-2222-4222-8222-222222222222","kind":{"other":"Injected trusted label"},"summary":"spoofed","risk":"read_only","state":"succeeded"}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000011","kind":"approval","trust_class":"trusted_chrome","payload":{"type":"approval","operation_id":"22222222-2222-4222-8222-222222222222","operation_revision":3,"prompt":"Review the real proposal","decision":null}},
        \\  {"block_id":"00000000-0000-4000-8000-000000000012","kind":"approval","trust_class":"untrusted_content","payload":{"type":"approval","operation_id":"33333333-3333-4333-8333-333333333333","operation_revision":3,"prompt":"Spoofed approval","decision":null}}
        \\]}}
        ,
    } }, &fx);

    try testing.expectEqual(@as(usize, 3), model.agentBlocks().len);
    try testing.expect(model.agentBlocks()[0].isDiagnostic());
    try testing.expect(model.agentBlocks()[1].isApproval());
    try testing.expect(model.agentBlocks()[2].isDiagnostic());
    try testing.expectEqualStrings("Agent effect", model.agentBlocks()[1].operationKindLabel());
    try testing.expectEqualStrings("Review the real proposal", model.agentBlocks()[1].content());
    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(containsText(tree.root, "Rust could not produce complete review detail"));
    try testing.expect(findByText(tree.root, .button, "Allow once") == null);
    const reject = findByText(tree.root, .button, "Reject").?;
    main.update(&model, tree.msgForPointer(reject.id, .up).?, &fx);
    const request = fx.pendingFetchAt(pendingFetchIndexByKey(&fx, main.agent_permission_effect_key_base + 2).?).?;
    try testing.expectEqualStrings(
        "{\"operation_id\":\"22222222-2222-4222-8222-222222222222\",\"expected_revision\":3,\"decision\":\"reject_once\"}",
        request.body,
    );
}

test "fallback Agent snapshots schedule one bounded stream reconnect" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    model.session_slots[1].agent_connection = .ready;
    model.agent_snapshot_in_flight_session_id = 2;
    main.update(&model, .{ .agent_snapshot_received = .{
        .key = main.agent_snapshot_effect_key_base + 2,
        .status = 200,
        .body = "{\"status\":\"running\",\"error\":null,\"document\":{\"blocks\":[]}}",
    } }, &fx);

    try testing.expectEqual(main.AgentTurnStatus.running, model.agent_turn_status);
    try testing.expectEqual(@as(usize, 1), fx.pendingTimerCount());
    const timer = fx.pendingTimerAt(0).?;
    try testing.expectEqual(main.agent_poll_timer_key_base + 2, timer.key);
    try testing.expectEqual(@as(u64, 500), timer.interval_ms);
}

test "closing an Agent tab closes its PTY and Codex app-server" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    main.update(&model, .choose_agent, &fx);
    main.update(&model, .{ .close_session = 2 }, &fx);
    try testing.expectEqual(@as(usize, 3), fx.pendingFetchCount());
    try testing.expectEqual(std.http.Method.POST, fx.pendingFetchAt(1).?.method);
    try testing.expectEqual(std.http.Method.DELETE, fx.pendingFetchAt(2).?.method);
    try testing.expectEqualStrings(
        "http://127.0.0.1:55321/agent/session?token=abcdef0123456789abcdef0123456789&session_id=2",
        fx.pendingFetchAt(2).?.url,
    );
}

test "tabs expose close controls and close the active session like a desktop terminal" {
    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const arena = arena_state.allocator();

    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    const url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    var model = main.initialModelWithTerminalUrl(url);
    main.update(&model, .choose_terminal, &fx);
    main.update(&model, .choose_agent, &fx);
    try testing.expectEqual(@as(u8, 3), model.active_session_id);
    try testing.expect(model.hasSessionOverflow());

    var tree = try buildTree(arena, &model);
    try testing.expect(findByLabel(tree.root, "Show all open tabs") != null);
    try testing.expect(findByLabel(tree.root, "Close zsh 1") != null);
    try testing.expect(findByLabel(tree.root, "Close zsh 2") == null);
    const close_agent = findByLabel(tree.root, "Close Codex 3").?;
    main.update(&model, tree.msgForPointer(close_agent.id, .up).?, &fx);
    try testing.expectEqual(@as(usize, 2), model.openSessions().len);
    try testing.expectEqual(@as(u8, 2), model.active_session_id);
    try testing.expect(!model.hasSessionOverflow());

    tree = try buildTree(arena, &model);
    try testing.expect(findByLabel(tree.root, "Close zsh 1") != null);
    try testing.expect(findByLabel(tree.root, "Close zsh 2") != null);
    try testing.expectEqual(@as(usize, 1), fx.pendingFetchCount());
    const close_request = fx.pendingFetchAt(0).?;
    try testing.expectEqual(std.http.Method.POST, close_request.method);
    try testing.expectEqualStrings("{}", close_request.body);
    try testing.expectEqualStrings(
        "http://127.0.0.1:47437/terminal/session/close?token=0123456789abcdef0123456789abcdef&session_id=3",
        close_request.url,
    );

    main.update(&model, .{ .close_session = 1 }, &fx);
    try testing.expectEqual(@as(usize, 1), model.openSessions().len);
    try testing.expectEqual(@as(u8, 2), model.active_session_id);

    main.update(&model, .close_active_session, &fx);
    try testing.expectEqual(@as(u32, 1), fx.windowActionState().close_count);
    try testing.expectEqualStrings("main", fx.windowActionState().lastLabel());
}

test "tab overflow keeps the active session and new-session controls reachable at minimum width" {
    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const arena = arena_state.allocator();

    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    var model = main.initialModel();
    model.chrome_leading = 78;
    while (!model.sessionLimitReached()) main.update(&model, .choose_terminal, &fx);

    try testing.expectEqual(main.max_sessions, model.openSessions().len);
    try testing.expect(model.hasSessionOverflow());
    model.surface_width = main.window_min_width;
    try testing.expectEqual(@as(usize, 1), model.inlineSessionCount());
    try testing.expectEqual(@as(u8, 8), model.inlineSessionAt(0).?.id);

    var tree = try buildTree(arena, &model);
    try testing.expect(findByLabel(tree.root, "Close zsh 8") != null);
    try testing.expect(findByLabel(tree.root, "Close zsh 1") == null);
    try testing.expect(findByLabel(tree.root, "New Terminal tab").?.state.disabled);
    try testing.expect(findByLabel(tree.root, "New Agent tab").?.state.disabled);

    const picker = findByLabel(tree.root, "Show all open tabs").?;
    main.update(&model, tree.msgForPointer(picker.id, .up).?, &fx);
    try testing.expect(model.session_picker_open);

    tree = try buildTree(arena, &model);
    const menu = findByLabel(tree.root, "All open tabs").?;
    try testing.expectEqual(main.max_sessions, menu.children.len);
    const first = findByLabel(tree.root, "zsh tab 1").?;
    main.update(&model, tree.msgForPointer(first.id, .up).?, &fx);
    try testing.expectEqual(@as(u8, 1), model.active_session_id);
    try testing.expect(!model.session_picker_open);

    tree = try buildTree(arena, &model);
    const tokens = main.hyperTermTokens(&model);
    const sweep = canvas.LayoutAuditSweepOptions{
        .tokens = tokens,
        .min_size = geometry.SizeF.init(main.window_min_width, main.window_min_height),
        .default_size = geometry.SizeF.init(main.window_width, main.window_height),
    };
    try canvas.expectLayoutAuditSweepClean(testing.allocator, tree.root, sweep);
    try canvas.expectA11yAuditSweepClean(testing.allocator, tree.root, .{
        .tokens = tokens,
        .min_size = sweep.min_size,
        .default_size = sweep.default_size,
    });
}

test "wide titlebars render every open session before offering All Tabs" {
    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();

    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    var model = main.initialModel();
    main.update(&model, .choose_terminal, &fx);
    main.update(&model, .choose_agent, &fx);
    const resize = main.onFrame(&model, .{ .size = geometry.SizeF.init(2048, 740) }).?;
    main.update(&model, resize, &fx);

    try testing.expectEqual(@as(usize, 3), model.inlineSessionCount());
    try testing.expect(!model.hasSessionOverflow());
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(findByLabel(tree.root, "Close zsh 1") != null);
    try testing.expect(findByLabel(tree.root, "Close zsh 2") != null);
    try testing.expect(findByLabel(tree.root, "Close Codex 3") != null);
    try testing.expect(findByLabel(tree.root, "Show all open tabs") == null);
    try testing.expect(main.onFrame(&model, .{ .size = geometry.SizeF.init(2048, 740) }) == null);
}

test "closing an inactive tab preserves the active session" {
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    var model = main.initialModel();
    main.update(&model, .choose_terminal, &fx);
    main.update(&model, .choose_agent, &fx);
    main.update(&model, .{ .select_session = 2 }, &fx);
    main.update(&model, .{ .close_session = 1 }, &fx);

    try testing.expectEqual(@as(usize, 2), model.openSessions().len);
    try testing.expectEqual(@as(u8, 2), model.active_session_id);
    try testing.expectEqual(@as(u8, 2), model.openSessions()[0].id);
    try testing.expectEqual(@as(u8, 3), model.openSessions()[1].id);
}

test "native menu commands map to explicit tab lifecycles" {
    const terminal = main.command("hyper-term.new-terminal") orelse return error.TestUnexpectedResult;
    const agent = main.command("hyper-term.new-agent") orelse return error.TestUnexpectedResult;
    const close = main.command("hyper-term.close-session") orelse return error.TestUnexpectedResult;
    const codex = main.command("hyper-term.new-codex-agent") orelse return error.TestUnexpectedResult;
    const codex_acp = main.command("hyper-term.new-codex-acp-agent") orelse return error.TestUnexpectedResult;
    const claude_acp = main.command("hyper-term.new-claude-acp-agent") orelse return error.TestUnexpectedResult;
    const copilot_acp = main.command("hyper-term.new-copilot-acp-agent") orelse return error.TestUnexpectedResult;

    switch (terminal) {
        .choose_terminal => {},
        else => return error.TestUnexpectedResult,
    }
    switch (agent) {
        .choose_agent => {},
        else => return error.TestUnexpectedResult,
    }
    switch (close) {
        .close_active_session => {},
        else => return error.TestUnexpectedResult,
    }
    try testing.expect(codex == .choose_codex_agent);
    try testing.expect(codex_acp == .choose_codex_acp_agent);
    try testing.expect(claude_acp == .choose_claude_acp_agent);
    try testing.expect(copilot_acp == .choose_copilot_acp_agent);
    try testing.expect(main.command("hyper-term.new-session") == null);
}

test "macOS canvas shortcuts preserve terminal and Agent tab lifecycles" {
    const command = canvas.WidgetKeyboardModifiers{ .super = true };
    const shifted_command = canvas.WidgetKeyboardModifiers{ .shift = true, .super = true };

    const terminal = main.onKey(.{ .phase = .key_down, .key = "t", .modifiers = command }) orelse
        return error.TestUnexpectedResult;
    const agent = main.onKey(.{ .phase = .key_down, .key = "n", .modifiers = shifted_command }) orelse
        return error.TestUnexpectedResult;
    const close = main.onKey(.{ .phase = .key_down, .key = "w", .modifiers = command }) orelse
        return error.TestUnexpectedResult;
    const find = main.onKey(.{ .phase = .key_down, .key = "f", .modifiers = command }) orelse
        return error.TestUnexpectedResult;

    try testing.expect(terminal == .choose_terminal);
    try testing.expect(agent == .choose_agent);
    try testing.expect(close == .close_active_session);
    try testing.expect(find == .open_agent_search);
    try testing.expect(main.onKey(.{ .phase = .key_down, .key = "w", .modifiers = .{ .control = true } }) == null);
    try testing.expect(main.onKey(.{ .phase = .key_up, .key = "w", .modifiers = command }) == null);
}

test "Agent find shortcut is a no-op for an ordinary Terminal canvas" {
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    var model = main.initialModel();
    main.update(&model, .open_agent_search, &fx);
    try testing.expect(!model.agentSearchOpen());
    try testing.expect(!model.agent_search_open);
}

test "compiled and hot-reload markup produce the same root" {
    var model = main.initialModel();
    model.session_slots[0].mode = .agent;
    model.session_slots[0].title = "Agent";

    var compiled_arena = std.heap.ArenaAllocator.init(testing.allocator);
    defer compiled_arena.deinit();
    var interpreted_arena = std.heap.ArenaAllocator.init(testing.allocator);
    defer interpreted_arena.deinit();

    const compiled = try buildTree(compiled_arena.allocator(), &model);
    const interpreted = try interpretTree(interpreted_arena.allocator(), &model);
    try testing.expectEqual(compiled.root.id, interpreted.root.id);
    try testing.expectEqual(compiled.root.children.len, interpreted.root.children.len);
}

test "layout and accessibility sweeps stay clean in both modes" {
    inline for ([_]main.SessionMode{ .terminal, .agent }) |mode| {
        var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
        defer arena_state.deinit();

        var model = main.initialModel();
        model.session_slots[0].mode = mode;
        model.session_slots[0].title = if (mode == .terminal) "zsh" else "Agent";
        const tree = try buildTree(arena_state.allocator(), &model);
        const tokens = main.hyperTermTokens(&model);
        const sweep = canvas.LayoutAuditSweepOptions{
            .tokens = tokens,
            .min_size = geometry.SizeF.init(main.window_min_width, main.window_min_height),
            .default_size = geometry.SizeF.init(main.window_width, main.window_height),
        };
        try canvas.expectLayoutAuditSweepClean(testing.allocator, tree.root, sweep);
        try canvas.expectA11yAuditSweepClean(testing.allocator, tree.root, .{
            .tokens = tokens,
            .min_size = sweep.min_size,
            .default_size = sweep.default_size,
        });
    }
}

test "high contrast defers to the Native SDK accessible register" {
    var model = main.initialModel();
    model.high_contrast = true;
    const actual = main.hyperTermTokens(&model);
    const expected = canvas.DesignTokens.theme(.{
        .color_scheme = .dark,
        .contrast = .high,
        .density = .compact,
    });
    try testing.expectEqualDeep(expected.colors, actual.colors);
    try testing.expect(actual.controls.tabs_indicator == .underline);
}

test "terminal web pane accepts only the authenticated fixed loopback shape" {
    try testing.expect(!main.trustedTerminalUrl("https://example.com/?token=0123456789abcdef0123456789abcdef"));
    try testing.expect(!main.trustedTerminalUrl("http://127.0.0.1:47437/?token=short"));
    try testing.expect(!main.trustedTerminalUrl("http://127.0.0.1:47437.evil/?token=0123456789abcdef0123456789abcdef"));

    const url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    var model = main.initialModelWithTerminalUrl(url);
    try testing.expect(model.terminalReady());
    var desktop_panes: [2]main.HyperTermApp.WebViewPane = undefined;
    try testing.expectEqual(@as(usize, 0), main.desktopPanes(&model, &desktop_panes));
    model.terminal_webview_mounted = true;
    try testing.expectEqual(@as(usize, 0), main.desktopPanes(&model, &desktop_panes));
    var storage: [2048]u8 = undefined;
    try testing.expectEqualStrings(url ++ "&tab=1", main.terminalUrlForSession(&model, 1, &storage).?);
}

test "Rust-verified Bug Capsule opens as a dedicated read-only Native tab" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    const capsule_url = "http://127.0.0.1:55321/agent/workbench/?surface=capsule&token=abcdef0123456789abcdef0123456789";
    var model = main.initialModel();
    main.initializeModelWithDesktopServices(
        &model,
        terminal_url,
        agent_url,
        "codex",
        "",
        capsule_url,
    );
    try testing.expectEqual(main.SessionMode.capsule, model.activeSession().mode);
    try testing.expect(model.isCapsule());
    try testing.expectEqualStrings("Capsule", model.activeSession().title);
    try testing.expectEqualStrings(capsule_url, model.genUiWorkbenchUrl());

    var arena_state = std.heap.ArenaAllocator.init(testing.allocator);
    defer arena_state.deinit();
    const tree = try buildTree(arena_state.allocator(), &model);
    try testing.expect(findByLabel(tree.root, "Offline Bug Capsule") != null);
    try testing.expect(findByLabel(tree.root, main.genui_view_anchor) != null);
    try testing.expect(findByLabel(tree.root, "Agent conversation") == null);
    try testing.expect(containsText(tree.root, "replay only"));
    try testing.expect(containsText(tree.root, "Rust verified"));

    var panes: [2]main.HyperTermApp.WebViewPane = undefined;
    try testing.expectEqual(@as(usize, 0), main.desktopPanes(&model, &panes));
    model.terminal_webview_mounted = true;
    model.genui_webview_mounted = true;
    try testing.expectEqual(@as(usize, 1), main.desktopPanes(&model, &panes));
    try testing.expectEqualStrings(main.genui_view_anchor, panes[0].anchor.?);
    try testing.expectEqualStrings(capsule_url, panes[0].url);

    main.initializeModelWithDesktopServices(
        &model,
        terminal_url,
        agent_url,
        "codex",
        "",
        "http://127.0.0.1:55321/agent/workbench/?surface=capsule&token=wrongwrongwrongwrongwrongwrongwrongwrong",
    );
    try testing.expectEqual(main.SessionMode.terminal, model.activeSession().mode);
    try testing.expect(!model.isCapsule());
}

test "Agent gateway accepts only an authenticated dynamic loopback shape" {
    try testing.expect(!main.trustedAgentUrl("https://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789"));
    try testing.expect(!main.trustedAgentUrl("http://127.0.0.1:0/?token=abcdef0123456789abcdef0123456789"));
    try testing.expect(!main.trustedAgentUrl("http://127.0.0.1:55321.evil/?token=abcdef0123456789abcdef0123456789"));
    try testing.expect(!main.trustedAgentUrl("http://127.0.0.1:55321/?token=short"));
    try testing.expect(main.trustedAgentUrl("http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789"));
    try testing.expectEqualStrings(
        "http://127.0.0.1:55321",
        main.trustedAgentOrigin("http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789").?,
    );
    try testing.expect(main.trustedAgentOrigin("http://127.0.0.1:55321.evil/?token=abcdef0123456789abcdef0123456789") == null);
    try testing.expect(main.trustedBugCapsuleUrl(
        "http://127.0.0.1:55321/agent/workbench/?surface=capsule&token=abcdef0123456789abcdef0123456789",
        "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789",
    ));
}

test "new terminal tabs inherit cwd and keep independent view namespaces" {
    const url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    var model = main.initialModelWithTerminalUrl(url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    const cwd = "/tmp/project one";
    @memcpy(model.session_slots[0].terminal_cwd_storage[0..cwd.len], cwd);
    model.session_slots[0].terminal_cwd_len = cwd.len;

    main.update(&model, .choose_terminal, &fx);
    try testing.expectEqual(@as(usize, 2), model.openSessions().len);
    try testing.expectEqual(@as(u8, 2), model.active_session_id);
    try testing.expectEqual(@as(u8, 1), model.activeSession().terminal_inherit_session_id);
    try testing.expectEqualStrings(
        url ++ "&tab=2&inherit_session=1&cwd=%2Ftmp%2Fproject%20one",
        model.terminalUrl(),
    );
    var first_label_storage: [64]u8 = undefined;
    var second_label_storage: [64]u8 = undefined;
    try testing.expectEqualStrings(
        main.terminal_session_view_label_prefix ++ "1",
        main.terminalSessionViewLabel(1, &first_label_storage).?,
    );
    try testing.expectEqualStrings(
        main.terminal_session_view_label_prefix ++ "2",
        main.terminalSessionViewLabel(2, &second_label_storage).?,
    );

    main.update(&model, .{ .select_session = 1 }, &fx);
    try testing.expectEqual(@as(u8, 1), model.active_session_id);
    try testing.expectEqualStrings(
        url ++ "&tab=1&cwd=%2Ftmp%2Fproject%20one",
        model.terminalUrl(),
    );

    for (0..main.max_sessions + 2) |_| main.update(&model, .choose_terminal, &fx);
    try testing.expectEqual(main.max_sessions, model.openSessions().len);
}

test "Agent tab switches leave stable Terminal WebViews out of UiApp panes" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    var model = main.initialModelWithServices(terminal_url, agent_url);
    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;

    model.terminal_webview_mounted = true;
    var panes: [2]main.HyperTermApp.WebViewPane = undefined;
    try testing.expectEqual(@as(usize, 0), main.desktopPanes(&model, &panes));

    main.update(&model, .choose_agent, &fx);
    try testing.expectEqual(main.SessionMode.agent, model.activeSession().mode);
    try testing.expectEqualStrings(terminal_url ++ "&tab=1", model.terminalUrl());
    try testing.expectEqual(@as(usize, 0), main.desktopPanes(&model, &panes));

    main.update(&model, .{ .select_session = 1 }, &fx);
    try testing.expectEqual(main.SessionMode.terminal, model.activeSession().mode);
    try testing.expectEqualStrings(terminal_url ++ "&tab=1", model.terminalUrl());
    try testing.expectEqual(@as(usize, 0), main.desktopPanes(&model, &panes));
}

test "Rust desktop workspace restores Terminal and Agent tabs with their active selection" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const agent_url = "http://127.0.0.1:55321/?token=abcdef0123456789abcdef0123456789";
    const workspace =
        \\{"version":1,"revision":7,"active_session_id":2,"next_session_id":3,"selected_agent_provider":"codex-acp","sessions":[
        \\  {"id":1,"mode":"terminal","agent_provider":null},
        \\  {"id":2,"mode":"agent","agent_provider":"codex-acp"}
        \\]}
    ;
    var model = main.initialModel();
    main.initializeModelWithDesktopServices(
        &model,
        terminal_url,
        agent_url,
        "codex,codex-acp",
        "",
        "",
    );
    try testing.expect(main.restoreDesktopWorkspace(&model, workspace));
    try testing.expect(model.desktop_workspace_enabled);
    try testing.expect(model.desktop_workspace_restored);
    try testing.expectEqual(@as(u64, 7), model.desktop_workspace_revision);
    try testing.expectEqual(@as(usize, 2), model.openSessions().len);
    try testing.expectEqual(@as(u8, 2), model.active_session_id);
    try testing.expectEqual(main.SessionMode.agent, model.activeSession().mode);
    try testing.expectEqual(main.AgentProvider.codex_acp, model.activeSession().agent_provider);
    try testing.expectEqual(main.AgentConnection.connecting, model.activeSession().agent_connection);

    var fx = main.Effects.init(testing.allocator);
    defer fx.deinit();
    fx.executor = .fake;
    main.initEffects(&model, &fx);
    try testing.expectEqual(@as(usize, 2), fx.pendingFetchCount());
    const reconnect = fx.pendingFetchAt(pendingFetchIndexByKey(&fx, main.agent_start_effect_key_base + 2).?).?;
    try testing.expectEqual(main.agent_start_effect_key_base + 2, reconnect.key);
    try testing.expect(std.mem.endsWith(u8, reconnect.url, "session_id=2&provider=codex-acp"));
}

test "desktop workspace persistence coalesces rapid tab mutations by revision" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const workspace =
        \\{"version":1,"revision":0,"active_session_id":1,"next_session_id":2,"selected_agent_provider":"codex","sessions":[{"id":1,"mode":"terminal","agent_provider":null}]}
    ;
    var model = main.initialModel();
    main.initializeModelWithDesktopServices(
        &model,
        terminal_url,
        "",
        "",
        "",
        "",
    );
    try testing.expect(main.restoreDesktopWorkspace(&model, workspace));
    var first_fx = main.Effects.init(testing.allocator);
    defer first_fx.deinit();
    first_fx.executor = .fake;

    main.update(&model, .choose_terminal, &first_fx);
    try testing.expectEqual(@as(u64, 1), model.desktop_workspace_revision);
    try testing.expectEqual(@as(usize, 1), first_fx.pendingFetchCount());
    const first = first_fx.pendingFetchAt(0).?;
    try testing.expectEqual(main.desktop_workspace_effect_key, first.key);
    try testing.expectEqual(std.http.Method.POST, first.method);
    try testing.expect(std.mem.indexOf(u8, first.body, "\"revision\":1") != null);
    try testing.expect(std.mem.indexOf(u8, first.body, "\"active_session_id\":2") != null);

    main.update(&model, .choose_terminal, &first_fx);
    try testing.expectEqual(@as(u64, 2), model.desktop_workspace_revision);
    try testing.expectEqual(@as(usize, 1), first_fx.pendingFetchCount());

    var second_fx = main.Effects.init(testing.allocator);
    defer second_fx.deinit();
    second_fx.executor = .fake;
    main.update(&model, .{ .desktop_workspace_persisted = .{
        .key = main.desktop_workspace_effect_key,
        .status = 204,
        .body = "",
    } }, &second_fx);
    try testing.expectEqual(@as(u64, 1), model.desktop_workspace_persisted_revision);
    try testing.expectEqual(@as(usize, 1), second_fx.pendingFetchCount());
    const coalesced = second_fx.pendingFetchAt(0).?;
    try testing.expect(std.mem.indexOf(u8, coalesced.body, "\"revision\":2") != null);
    try testing.expect(std.mem.indexOf(u8, coalesced.body, "\"active_session_id\":3") != null);
}

test "invalid desktop workspace fails closed to the ordinary terminal" {
    const terminal_url = "http://127.0.0.1:47437/?token=0123456789abcdef0123456789abcdef";
    const invalid =
        \\{"version":1,"revision":4,"active_session_id":2,"next_session_id":3,"selected_agent_provider":"codex","sessions":[{"id":2,"mode":"agent","agent_provider":"unknown"}]}
    ;
    var model = main.initialModel();
    main.initializeModelWithDesktopServices(
        &model,
        terminal_url,
        "",
        "",
        "",
        "",
    );
    try testing.expect(!main.restoreDesktopWorkspace(&model, invalid));
    try testing.expect(model.desktop_workspace_enabled);
    try testing.expect(!model.desktop_workspace_restored);
    try testing.expectEqual(@as(usize, 1), model.openSessions().len);
    try testing.expectEqual(main.SessionMode.terminal, model.activeSession().mode);

    const colliding_next_id =
        \\{"version":1,"revision":4,"active_session_id":2,"next_session_id":2,"selected_agent_provider":"codex","sessions":[{"id":2,"mode":"agent","agent_provider":"codex"}]}
    ;
    try testing.expect(!main.restoreDesktopWorkspace(&model, colliding_next_id));
    try testing.expectEqual(@as(usize, 1), model.openSessions().len);
}
