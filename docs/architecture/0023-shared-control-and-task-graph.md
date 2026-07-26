# ADR 0023: Separate shared-control verbs and own the task graph

- Status: accepted
- Date: 2026-07-25
- Accepted: 2026-07-26
- Depends on: [ADR 0014](0014-rust-owned-coding-agent-sandbox.md),
  [ADR 0016](0016-operation-scoped-execution-contexts.md), and
  [ADR 0020](0020-cross-task-attention-inbox.md)
- Related to: [ADR 0009](0009-rust-acp-mcp-adapters.md)

## Context

The product offers one control action for a running agent: cancel the turn.
`Ctrl-C` and a stop button cannot express the difference between "adjust your
direction", "stop taking new work", "interrupt what is running now", and "give
me the keyboard".

Orchestration is equally thin. Parallel work means parallel tabs, capped at
eight, with no dependency, ownership, budget, or conflict model. The user-needs
study ranks both problems Critical to High: stopping an agent does not reliably
stop or account for its children, and many agents degenerate into tab
management.

The kernel is further along than the surface. `InputLease` is implemented and
enforced, ADR 0014 already separates the user-shell path from the Agent effect
port, and `hyper-term-sandbox` creates exact-commit private worktrees. What is
missing is a vocabulary over those mechanisms and arbitration between tasks.

## Decision

Shared control has six verbs with distinct, Rust-owned semantics. They are not
collapsed into cancellation.

- `Steer` queues a direction and delivers it at the next safe turn boundary. It
  does not interrupt an operation in flight.
- `Pause` stops scheduling new work after the current operation completes. The
  task stays alive and retains leases only until their explicit bounded expiry;
  pause never turns a lease into an indefinite lock.
- `Interrupt` signals the active operation's process group only.
- `Take over` revokes the agent's `InputLease` and grants the surface to the
  human. The agent cannot reacquire it without a new lease.
- `Abort` terminates the task's owned process tree and releases its leases.
- `Resume` re-observes state before continuing, and reports what it could not
  verify rather than assuming the world is unchanged.

Each verb has a defined interaction with uncertainty. If an effect may already
have executed when a verb is applied, the operation becomes `UnknownExecution`
and is never silently replayed, preserving the ADR 0009 and ADR 0014 contract.

Rust owns a task graph as a projection, not a renderer structure. A task node
carries owner, parent task, current operation, held workspace and resource
leases, permissions and budgets, progress evidence, blocking reason, and the
next useful human action. A pane becomes a debugging view of a task rather than
the unit of orchestration, which is what removes the eight-tab ceiling as an
orchestration limit.

Parallel tasks arbitrate through leases. A workspace, worktree, or named
resource is held by at most one task at a time; a second claimant does not
silently proceed or silently block. It produces the `Conflict` attention state
reserved by ADR 0020, naming both holders and the resource. Lease release is
tied to task termination on every path, including crash recovery.

Process ownership is explicit. Every task owns a registry of the process groups
it created, so `Abort` is verifiable rather than hopeful, and orphans surviving
a daemon restart are reconciled into `UnknownExecution` or terminated rather
than abandoned.

An agent still may not write to a normal user terminal. `Take over` moves the
lease toward the human; nothing moves it the other way without an explicit
brokered grant, per ADR 0014.

## Consequences

- Cancellation stops being a lossy summary of five different intentions.
- The task graph becomes the orchestration model, and tabs become a view — the
  change the landscape and user-needs studies both call for.
- Lease arbitration is new shared state in the daemon and needs deterministic
  release on every failure path, including crash recovery.
- `Conflict` becomes reachable, completing the ADR 0020 attention state set.
- Multi-task budgets — model, tool, process, wall time — become meaningful
  because a task, not a tab, owns them.

## Implementation evidence

- The event-sourced task graph projects parentage, owner, permissions, budgets,
  bounded progress evidence, dependencies, leases, process identities,
  blocking reason, and control state.
- The daemon implements all six typed control requests. Interrupt signals only
  task terminals, take-over revokes their input leases, and abort closes task
  terminals and releases leases; opaque in-flight effects fail to
  `UnknownExecution`.
- Resource leases use compare-and-set task revisions, bounded TTLs, explicit
  release events, and conflict attention. Startup expires stale leases and
  conservatively reconciles surviving unverified process identities to
  `UnknownExecution`.

## Validation

- Each verb has a fixture proving it does exactly its own job: `Pause` does not
  interrupt a running operation, `Interrupt` does not kill the task, `Abort`
  leaves no surviving process in the task's groups.
- Applying any verb during an in-flight opaque effect yields
  `UnknownExecution`, never a silent replay or a false `Failed`.
- `Take over` revokes the agent lease atomically; the agent cannot write the
  surface afterwards.
- Two tasks claiming one worktree produce a `Conflict` item naming both; the
  existing holder retains its lease and the second claimant does not proceed.
- Daemon restart reconciles orphaned process groups and releases stale leases;
  a leaked lease blocks new claims rather than being silently reused.
