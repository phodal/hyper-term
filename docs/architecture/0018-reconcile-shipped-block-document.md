# ADR 0018: Reconcile the Block document with the shipped Native projection

- Status: accepted
- Date: 2026-07-25
- Refines: [ADR 0011](0011-versioned-block-render-document.md)
- Related to: [ADR 0013](0013-native-sdk-default-product-shell.md) and
  [ADR 0017](0017-capability-scoped-daemon-control-planes.md)

<!-- adr-fact: block_schema_version=4 -->

## Context

ADR 0011 described a larger target registry, envelope, patch vocabulary, and
virtualized transcript than the first Native product actually ships. Keeping
that target phrased as current behavior made protocol review unreliable and,
more importantly, allowed valid Rust diagnostics and receipts to disappear at
the final presentation boundary.

## Decision

Block schema version 4 has twelve wire kinds: `task`, `task_contract`, `message`, `operation`,
`approval`, `receipt`, `artifact`, `terminal`, `review`, `diagnostic`,
`agent_tool_call`, and `agent_plan`. `Thought`, `Elicitation`, `ComputerUse`,
`Resource`, and standalone `Diff` blocks are future vocabulary, not shipped
variants. Computer Use remains a planned authority surface; an enum value in an
operation or driver does not advertise a working driver or renderer.

The shipped `BlockEnvelope` contains stable block, document, parent, task, and
operation-payload identity; order, kind, render slot, trust, lifecycle,
attention, payload, and declared actions. It does not currently carry generic
`run_id`, source, causation, payload-reference, presentation-hint, or
`reported_status` fields. Source-specific reported status lives in typed
payloads such as `AgentToolCall.status` until a reviewed schema revision adds a
generic field.

The wire patch vocabulary is exactly `Upsert`, `AppendContent`, and `Remove`.
Lifecycle and attention changes use a complete bounded `Upsert`. Adding more
granular operations is a future wire-version change, not an implied renderer
feature.

The Native transcript is a 128-block tail window. The Rust journal and Block
document remain authoritative, while the Native model sets
`agent_history_clipped` when older blocks are outside that window. Paging and a
variable-height 100,000-block virtualizer are future work. Until they ship, the
old 100,000-block gate in ADR 0011 does not apply to the Native product.

Native rendering uses a compile-time router rather than a dynamically
registered renderer interface. Known task, message, operation, approval,
receipt, terminal, review, Agent tool, and plan blocks keep specialized
projections. The session-header task is a compact Native chrome row instead of
transcript prose. Artifact blocks use the isolated WebView path. Every malformed,
trust-rejected, or future block is projected into an inert native diagnostic card
that shows bounded identity and typed metadata. The card exposes no action and
never interprets payload text as markup or a command. Only deliberately empty
Agent plans and empty-after-filter Agent messages may be hidden.

Native preserves the Rust-assigned presentation lanes instead of flattening the
document into one transcript. `Task` and `TaskContract` project into the
`session_header` lane; ordinary conversation, operations, receipts, terminals,
and diagnostics use the virtualized `timeline`; `Approval` and `Review` use the
`attention` lane. A live approval is rendered once as a pinned card containing
the Rust-bound review detail and its decision controls. It is not repeated as a
second transcript card.

## Consequences

- No journaled block may disappear merely because the Native renderer lacks a
  specialized widget.
- A new `BlockKind`, trust class, or payload shape must add a specialized route
  or prove the diagnostic fallback in Native tests.
- The 128-block window is an explicit product limitation and must be surfaced
  to the user. Raising it requires measured memory, focus, and anchor evidence.
- A plugin-style renderer registry, generic `reported_status`, granular patch
  operations, and large-history paging each require a later ADR or an amendment
  to this one.

## Validation

- Native projection fixtures prove specialized schema-v4 `Task`, `Receipt`,
  `Terminal`, and `Review` renderers, and include `Diagnostic`, trust-rejected
  content, and an unknown future kind to prove a visible inert fallback.
- Native layout fixtures prove session-header and attention blocks are excluded
  from the virtual timeline, and that live approval detail and actions share one
  pinned card.
- Empty Agent plan/message filtering remains explicit and tested.
- Block schema drift is checked mechanically by `deno task check:adr`.
