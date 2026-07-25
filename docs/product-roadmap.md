# Hyper Term product roadmap

- Status: draft
- Date: 2026-07-25
- Assessed against: `main` at `72add5b`
- Grounded in: `docs/research/ai-terminal-user-needs-2026-07.md`,
  `docs/research/idea-new-terminal-audit-2026-07.md`,
  `docs/research/terminal-landscape-2026-07.md`

This is a feature roadmap. It asks what Hyper Term should *do* next, not what
needs hardening. Hardening is tracked separately in `production-readiness.md`.

## The measure

The project's own thesis, from the user-needs study:

```text
Intent → Task → Operation → Effect → Evidence
```

with three pillars — **Mission Composer**, **Operation Ledger**, and a
**shared-control Attention OS** — and an explicit strategy: *Agent Control Tower
as the adoption wedge, Execution Memory as the moat, AI Shell as the expert
compatibility surface.*

Measured against that, the current build has finished the hard half and not yet
started the visible half.

## Where the product actually stands

| Layer | Built | Missing |
|---|---|---|
| **Effect → Evidence** | Operation revisions, permission broker, one-use leases, Tier 1/Tier 2 sandboxes, receipts, fsynced journal, ACP/MCP drivers, artifact acceptance, workspace apply | — |
| **Operation → Effect** | Approvals with bound `ApprovalDetail`, execution contexts, credential brokering | Steer / Pause / Take over / Abort; human shell never becomes an Operation |
| **Task → Operation** | Per-tab Agent session, provider config, plan capsule | Task contract, task graph, worktree and resource leases |
| **Intent → Task** | Free-text composer with Skills, slash commands, model and reasoning selectors | Explicit Ask / Run / Drive / Delegate; typed context attachment; voice |
| **Evidence → human** | Time Travel over accepted artifacts, Bug Capsule, in-tab search | Task story, operation detail, model view, branch view, multi-agent lanes, cross-task search |

The important pattern: **almost every missing feature is a surface over a kernel
that already exists.** `InputLease` is implemented but there is no "Take over"
button. `ContextReceipt` is a protocol type but no model-view screen reads it.
`AttentionState` has five variants but no cross-task inbox consumes them. The
journal records causation and correlation but nothing renders a task story.

This makes the roadmap unusually cheap relative to how large it looks. It also
means the current product under-delivers relative to what it can already prove.

### One strategic observation

Substantial engineering went into generated UI — ADR 0004, 0005, 0011, and the
ADR 0017 visual-quality gate — including a module-slice compiler, an isolated
preview lease protocol, an eleven-environment capture matrix, and a revision-
bound quality report. That work is genuinely differentiated and technically
strong.

It is also a bet the user-needs study never ranked. None of the eight ranked UX
problems is "the agent cannot generate a custom interface." The three highest
ranked — agents waiting unnoticed, history that cannot be trusted or resumed,
and Bash history that cannot explain actor or authority — remain unaddressed at
the product surface.

That is not an argument to stop GenUI work. It is an argument that the next
several waves should go to the ranked problems, and that GenUI should be
positioned as an *evidence and review surface* for those problems rather than a
parallel product.

---

## Wave 1 — The Attention Inbox

*Addresses ranked problem #1 (Critical, high frequency): agents wait for input
or approval without being noticed.*

Today attention is a per-session badge: `AgentAttention` in
`apps/desktop/src/desktop_model.zig:140`, acknowledged per session, across at
most eight tabs (`max_sessions: usize = 8`). A user with three agents running
still polls three tabs.

**Build:**

- A cross-task attention inbox as a first-class surface — not a notification,
  a queue. Every item answers: who is waiting, why, what delay costs, what the
  user must do, and the risk of the proposed next action.
- Complete the state set. `AttentionState`
  (`crates/hyper-term-protocol/src/block.rs:160`) has `None`, `WaitingInput`,
  `WaitingApproval`, `Failed`, `ReviewReady`. The research specifies two more
  that the kernel can already produce: **`UnknownExecution`** — which the
  operation model tracks with real rigour and which is precisely the state a
  human must resolve — and **`Conflict`**, once worktree leases exist (Wave 4).
- Attention policy: aggregation, focus gating, and distinct earcons for
  question / approval / failure / review-ready / completion. A successful
  completion should enter review quietly; a sensitive approval should interrupt.
- OS-level projection: a menu-bar or Dock badge that survives the window being
  hidden, and a notification that deep-links to the exact blocked operation.

**Leverage:** the daemon already streams task-scoped `BlockPatch` frames with
`AttentionState` per block. The inbox is a second consumer of an existing
stream.

**Also unblocks:** the 8-session cap becomes a product decision rather than an
accident, because tasks stop needing a tab each.

---

## Wave 2 — Human shell in the Operation Ledger

*Addresses ranked problem #3 (Critical, emerging-high): Bash history cannot
explain actor, intent, authority, or side effects.*

This is the single largest gap between the researched product and the built one,
and it is the moat. Today `OpenUserShell` creates an ordinary PTY. No command
boundaries are captured — only OSC 7 (cwd) is parsed, in the terminal WebView's
metadata path. Human commands produce no Operation, no receipt, no ledger entry.
The result: Hyper Term's ledger explains what the *agent* did and is silent about
what the *person* did, in the same workspace, in the same minute.

**Build:**

- **Shell integration as untrusted hints.** Ingest OSC 133 / 633 prompt, command,
  and exit markers, plus OSC 7 cwd. Per ADR 0009 and the IDEA audit these are
  forgeable presentation hints — they improve grouping and never establish
  authority. Ship the shell init snippets for zsh and bash.
- **Command blocks for the human terminal.** Command, cwd, actor, byte range in
  the transcript, exit status, duration, and linked agent run — the primitive
  every product in the landscape study has and Hyper Term does not.
- **One ledger, two actors.** A human command becomes a ledger entry with
  `Actor::User` and no approval requirement; an agent command becomes one with a
  proposal, approval, and lease. Same timeline, same query surface, honest about
  which authority ran it.
- **Block context attachment.** Select a command block and attach it to the
  composer by reference — the mechanism the research calls for and the wedge into
  Wave 3.

**Depends on:** the VT screen model from `production-readiness.md` P0.6. Command
byte ranges need stable screen state, so sequence these together.

**Note the honest limit:** without shell integration installed, blocks degrade to
the current undifferentiated stream. That is the correct failure mode — the
terminal must stay transparent, per the IDEA audit's central lesson.

---

## Wave 3 — Mission Composer

*Addresses ranked problems #2 and #7: fuzzy requests become unsafe delegations;
typing long technical intent is slow.*

ADR 0007 already decided this: "The composer retains explicit intent: Ask, Run,
Drive, or Delegate." None of the four exists. The Native composer is free text
plus provider configuration.

**Build:**

- **Explicit intent modes.** `Ask` (no execution authority), `Run` (one exact
  shell operation), `Delegate` (create or steer a durable task), `Drive`
  (Computer Use — gated on Wave 6). Never infer the mode from natural language;
  the IDEA audit documents JetBrains deprecating exactly that heuristic after it
  mistook `check` and `copy` for prompts.
- **Typed context attachment.** Files, symbols, terminal blocks (from Wave 2),
  diffs, screenshots, and artifacts attach *by reference* with a visible preview
  and a stated byte/token cost before any provider call. This is the landscape
  study's "explicit context" primitive and it is currently absent entirely.
- **Editable Task Contract.** Goal, scope, constraints, definition of done,
  attached context, capability lease, attention policy — shown and editable
  *before* the agent acts. The Native shell already renders a Goal capsule from
  the provider's `PlanBlock`; a Task Contract is the inverse, authored by the
  user and binding on the agent.

**Leverage:** the capability-lease and execution-context machinery to enforce a
contract already exists. This is a composer and a projection, not new authority.

---

## Wave 4 — Shared control and the task graph

*Addresses ranked problems #4 and #6: stopping an agent does not reliably stop
its children; many agents become tab management.*

**Build:**

- **Distinct control verbs.** `Steer` (queue direction at the next safe
  boundary), `Pause` (stop scheduling after the current operation), `Interrupt`
  (signal the active operation), `Take over` (revoke the agent's input lease and
  grant it to the human), `Abort` (terminate the task's owned process tree),
  `Resume` (re-observe state before continuing). Today only cancel/stop exists.
  `InputLease` is already implemented in the kernel — `Take over` is a button
  over a mechanism that works.
- **Task graph instead of tabs.** Owner, parent task, current operation,
  workspace and resource leases, permissions, budget, progress evidence,
  blocking reason, next useful human action. A pane becomes a debugging view.
- **Worktree and resource leases** so parallel agents cannot collide.
  `hyper-term-sandbox`'s exact-commit worktree manager is most of this already;
  what is missing is lease arbitration and the `Conflict` attention state.
- **Job registry and orphan reconciliation** — process ownership per task, so
  `Abort` is verifiable rather than hopeful.

---

## Wave 5 — Execution memory made visible

*Addresses ranked problems #2 and #5: history exists but cannot be found or
trusted; users review chat instead of verified outcomes.*

The ledger is written and never read. Five views, all over data the journal
already holds:

- **Task story** — goal → decisions → actions → outcome, as a readable narrative
  rather than a transcript.
- **Operation detail** — exact argv, output, effects, approval, sandbox profile,
  and receipt for one operation.
- **Model view** — exactly which ranges, summaries, and redactions entered model
  context. `ContextReceipt` is already a protocol type
  (`crates/hyper-term-protocol/src/execution_context.rs`) with no reader. This is
  a signature feature: no competitor in the landscape study offers it, and it is
  nearly free here.
- **Branch view** — checkpoint and replay lineage. Time Travel already does this
  for artifacts; extend it to tasks.
- **Cross-task search by intent and outcome.** Today `Command-F` filters one
  Agent tab's retained blocks. Search should span tasks, operations, and
  human shell blocks.
- **Evidence bundle** — a portable handoff to another person or agent. The Bug
  Capsule is 80% of this already; it is artifact-scoped and needs to become
  task-scoped.

**Safe replay** rounds this out: compare current preconditions — cwd, branch,
file digests, dependencies, host, permissions — and default to a sandbox or
temporary worktree. ADR 0006 is explicit that replay never reverses shell side
effects; the UI must say so.

---

## Wave 6 — New executors

Only after the control and memory layers exist, because each of these multiplies
the surface the Attention OS must manage.

- **Computer Use.** Currently an enum variant in two places while six ADRs
  describe it as in-boundary. `docs/research/ai-cli-computer-use-probe-2026-07.md`
  exists as prior work. Needs a capability-scoped driver, a `ComputerUseBlock`,
  approval projection with screenshot evidence, and the `Drive` composer mode.
- **Browser driver.** Named in the IDEA audit's recommended architecture
  (`PTY · Computer · Browser · MCP`) and absent. The natural first use is
  *verification* — an agent claims a page works; the browser driver produces
  evidence in the ledger.
- **SSH and remote execution.** The research calls SSH one of the terminal's five
  preserved properties. The execution-context compiler was designed with remote
  boundaries in mind (`EnforcementBoundary::RemoteService`); a remote host is the
  next enforcement boundary kind.
- **Voice.** ADR 0007 defers it and requires its own permission, retention, and
  transcript-confirmation evidence. The research is emphatic about the shape:
  push-to-talk Quick Talk, longer speech into an editable Task Contract, local
  control verbs handled by the kernel rather than the model, and never voice
  straight to execution. Ranked #7 — real, but not before #1–#6.

---

## Sequencing rationale

Wave 1 first because it is the loudest pain, the cheapest build, and it makes
every later wave observable. Wave 2 second because it is the moat and because it
shares the VT screen-model dependency with production hardening — do them in one
push. Wave 3 needs Wave 2's blocks to have anything interesting to attach. Wave 4
needs Wave 1's inbox to route conflicts to. Wave 5 becomes valuable in proportion
to how much history Waves 2–4 have produced. Wave 6 last because new executors
without the control layer recreate the pane-per-agent problem in a new medium.

## Anti-patterns to hold the line on

Carried from the research; worth restating because each is a tempting shortcut:

- adding a chat sidebar and calling it an AI Terminal;
- guessing whether natural language is a shell command;
- sending voice transcription directly to execution;
- inferring approval or completion from ANSI, title text, silence, or pixels;
- treating raw scrollback as durable memory;
- one agent per pane as the orchestration model;
- human and agent writing one surface concurrently;
- offering only `Ctrl+C` with no steer/pause/takeover semantics;
- global auto-approve to hide permission fatigue;
- reporting task success from process exit alone;
- notifying every completion instead of managing an attention budget.

## What this roadmap does not do

It does not add a second product. GenUI, Time Travel, the visual-quality gate,
and Tier 2 isolation all stay — but they get repositioned as evidence and review
surfaces inside the Operation Ledger rather than as independent features.
