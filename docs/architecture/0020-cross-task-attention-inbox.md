# ADR 0020: Project attention as a cross-task inbox

- Status: accepted
- Date: 2026-07-25
- Accepted: 2026-07-26
- Depends on: [ADR 0011](0011-versioned-block-render-document.md),
  [ADR 0013](0013-native-sdk-default-product-shell.md), and
  [ADR 0017](0017-capability-scoped-daemon-control-planes.md)
- Related to: [ADR 0014](0014-rust-owned-coding-agent-sandbox.md)

## Context

Before this decision, attention was only a per-session badge. The Native model
carried one status and one acknowledgement per session slot, and the shell held
at most eight sessions. A user running three agents still had to poll three tabs
to learn which one was blocked, which is the workaround the product exists to
remove.

`docs/research/ai-terminal-user-needs-2026-07.md` ranks "agents wait for input
or approval without being noticed" as the highest-severity, highest-frequency
problem in this category, and records several independent third-party tools
built only to answer "which terminal needs me".

The kernel already produces the necessary state. `AttentionState` is part of
every `BlockEnvelope`, the operation state machine distinguishes
`UnknownExecution` from `Failed`, and the daemon streams task-scoped patches.
What is missing is a projection that spans tasks and a policy that decides when
a state deserves the user's focus.

## Decision

Rust owns a cross-task Attention projection. It is a read model over existing
journal and operation state, not a new authority.

Attention is derived, never asserted. Only Rust-owned operation, turn, and
lease state may produce an attention item. Provider prose, OSC sequences, exit
codes, window titles, output silence, and model self-reports cannot, consistent
with the untrusted-hint rules in ADR 0009 and ADR 0014.

The shipped state set is completed in two steps. `UnknownExecution` is added
now: the kernel already tracks it precisely and it is exactly the state that
requires a human to resolve it. `Conflict` is added when resource leases exist
under ADR 0023. `Completed` remains distinct from `ReviewReady` so an ordinary
success can enter review quietly instead of interrupting.

Every item answers, from typed fields rather than free text: who is waiting,
why, what the delay costs, which action the user must take, and the risk class
of the proposed next action. An item is bound to its task, operation, and
operation revision. Acting from the inbox is therefore the same revision-bound
decision as acting inside the tab, and a stale item fails closed rather than
resolving a newer operation.

Attention policy is host-owned and explicit: aggregation across items of the
same class, focus gating so a foreground task does not also notify, a bounded
interruption budget, and distinct earcons per class. A sensitive approval or a
resource conflict may interrupt immediately; ordinary completion may not.

The operating-system projection is a new external surface and is treated as
one. Notification content is redacted metadata only — never prompt text,
command arguments, paths, provider output, or credentials. A deep link carries
task, operation, and revision identity and never a gateway token. Acknowledgement
is per item and durable, so restarting the renderer does not resurrect handled
items or hide unhandled ones.

## Consequences

- The eight-session cap stops being the orchestration limit, because tasks no
  longer need a tab each to be observable.
- Attention becomes a deterministic reducer over journal state and can be
  tested without a renderer.
- Desktop notifications become a redaction surface with the same discipline as
  receipts and logs.
- Raising an item's severity is a policy change with user-visible consequences
  and belongs in review, not in a renderer.

## Implementation evidence

- `hyper_term_core::orchestration::OrchestrationProjector` derives the ordered,
  digest-stable inbox and the focus-gated, aggregated notification plan from
  journal events.
- The daemon exposes the inbox and revision-bound acknowledgement over both the
  desktop control protocol and the authenticated Agent Gateway.
- The Native shell renders the project inbox independently of session slots and
  derives bounded system-notification metadata from the same Rust projection.
- `AttentionReason` is the orchestration reason vocabulary; it is intentionally
  separate from the per-block `AttentionState` presentation field.

## Validation

- A reducer fixture produces the same ordered inbox from a journal replay as
  from live patches, across process restart.
- No provider text, OSC sequence, silence, or exit code can create, clear, or
  reclassify an item.
- Acting on a stale item is rejected against the current operation revision.
- Secret-bearing fixtures do not appear in any notification payload or deep
  link.
- Focus gating, aggregation, and the interruption budget are covered by
  deterministic tests, not by manual observation.
