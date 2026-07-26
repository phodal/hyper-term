# ADR 0024: Expose the operation ledger as a read model

- Status: accepted
- Date: 2026-07-25
- Accepted: 2026-07-26
- Depends on: [ADR 0006](0006-semantic-time-travel-debug.md),
  [ADR 0011](0011-versioned-block-render-document.md),
  [ADR 0016](0016-operation-scoped-execution-contexts.md), and
  [ADR 0021](0021-human-shell-in-the-operation-ledger.md), and
  [ADR 0023](0023-shared-control-and-task-graph.md)
- Related to: [ADR 0017](0017-capability-scoped-daemon-control-planes.md)

## Context

The ledger is written thoroughly and read almost not at all. Operations,
revisions, approvals, receipts, causation and correlation identity, execution
contexts, and credential-lease metadata are all durable, and the product exposes
Time Travel over accepted artifacts, a Bug Capsule, and in-tab search over one
Agent session's retained blocks.

Execution `ContextReceipt` answers which environment and execution context an
effect received; it does not prove which bytes a provider received. Before this
decision there was no separate provider-disclosure receipt or reader, so the
product could not answer that question accurately.

The user-needs study ranks the consequences Critical and High — history exists
but cannot be found, trusted, or resumed, and users end up reviewing chat and
truncated output instead of verified outcomes. It also names the six views that
close the gap. All six are projections over data the journal already holds.

## Decision

Rust exposes a versioned read model over the journal. It is derived state with
no authority: it can be rebuilt, and rebuilding it must produce the same digest,
consistent with the projection rules in ADR 0006 and ADR 0011.

Six views make up the first read model.

- **Task story** — goal, decisions, actions, and outcome as a narrative ordered
  by causation, not a raw transcript.
- **Operation detail** — one operation's exact argv or effect identity, cwd,
  output references, approval, compiled profile, receipt, and effects.
- **Model view** — which ranges, summaries, and redactions entered model
  context, read from `ModelDisclosureReceipt`.
- **Branch view** — checkpoint and replay lineage, extending artifact Time
  Travel to tasks.
- **Multi-agent lanes** — actor, workspace, dependencies, and conflicts across
  the ADR 0023 task graph.
- **Evidence bundle** — a portable, redacted handoff to another person or agent,
  generalizing the artifact-scoped Bug Capsule to a task.

Search spans tasks and both actors. Intent, outcome, command, path, and artifact
are queryable across the ledger, including the human shell blocks introduced by
ADR 0021, rather than filtering one session's retained blocks.

Safe replay compares preconditions before offering to re-run anything: cwd,
branch, file digests, dependency state, host, and current permissions. It
defaults to a sandbox or temporary worktree, and it states plainly what it
cannot verify. ADR 0006 already establishes that replay never reverses shell
side effects; the read model must say so at the point of action rather than in
documentation.

The model view is a privacy surface, not a debugging convenience. It renders
what was disclosed to a provider and therefore obeys the same redaction rules as
receipts and journals: secret values never enter it, and a redacted range is
shown as a redacted range rather than reconstructed.

The read model depends on bounded history. It assumes the checkpoint and
retention work tracked in `docs/production-readiness.md` P0.1, because a view
that must replay the whole journal to open is not a usable view.

## Consequences

- The moat identified by the research becomes visible for the first time; until
  now its value was entirely latent.
- Model view is a differentiator no product in
  `docs/research/terminal-landscape-2026-07.md` currently offers, and it is
  nearly free here.
- The Bug Capsule generalizes rather than being duplicated: one bundle format,
  two scopes.
- Read-model schema versions join the existing durable-store versions and need
  the same migration discipline.
- Cross-task search over human shell history makes retention and redaction a
  user-facing setting rather than an implementation detail.

## Implementation evidence

- `OrchestrationProjector::ledger_read_model` deterministically derives the six
  versioned views, while task-scoped search intersects results with the caller's
  visible task set.
- Safe replay is proposal-only: changed preconditions reject it, review mode is
  inert, and execution still requires a new permission-broker decision.
- Evidence bundles contain a task-scoped read model plus an included/excluded
  category manifest, are redacted before export, and verify their digest
  offline. Tampering is covered by integration tests.
- Current restart validation replays the bounded journal. Checkpoint compaction
  remains the storage prerequisite tracked by `docs/production-readiness.md`
  P0.1 and does not change the read-model schema or digest rules.

## Validation

- Every view rebuilds from the journal to the same digest across process
  restart. Once P0.1 lands, the same fixture must also pass after checkpoint
  compaction before that storage path ships.
- Model view contains no secret value under secret-bearing fixtures, and shows
  redacted ranges as redacted.
- Safe replay refuses to run when a precondition changed, and reports the exact
  differing precondition.
- Replay in review mode invokes no shell, filesystem, network, MCP, ACP, or
  Computer Use effect.
- An evidence bundle opens offline, verifies its digest, and lists every
  included and excluded category, as the Bug Capsule already does.
- Search results are scoped to the caller's authority and never reveal the
  existence of another task's objects.
