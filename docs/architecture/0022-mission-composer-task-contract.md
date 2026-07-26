# ADR 0022: Compile composer intent into an explicit task contract

- Status: accepted
- Date: 2026-07-25
- Accepted: 2026-07-26
- Depends on: [ADR 0007](0007-react-workbench-and-editors.md),
  [ADR 0011](0011-versioned-block-render-document.md), and
  [ADR 0016](0016-operation-scoped-execution-contexts.md), and
  [ADR 0021](0021-human-shell-in-the-operation-ledger.md)
- Refines: the composer intent decision in
  [ADR 0007](0007-react-workbench-and-editors.md)

## Context

ADR 0007 decided that "the composer retains explicit intent: Ask, Run, Drive, or
Delegate" and that context becomes typed attachments rather than an
uncontrolled dump. None of that shipped. The Native composer is a bounded text
buffer with provider configuration — model, reasoning effort, Skills, and slash
commands — and every prompt carries the same implicit authority.

There is also no way to attach context at all. A user cannot select a file, a
symbol, a diff, or a terminal command and hand it to the agent by reference, so
context arrives as retyped prose and the user never learns what it cost.

`docs/research/idea-new-terminal-audit-2026-07.md` supplies the negative
evidence for the alternative: JetBrains shipped natural-language-to-command
detection, found it mistook `check` and `copy` for prompts, and deprecated it.

## Decision

The composer compiles intent into an explicit, reviewable Task Contract before
an agent acts.

Four intents are distinct authority classes, selected by the user and never
inferred from the text. `Ask` carries no execution authority and may not produce
an operation proposal. `Run` produces exactly one shell operation through the
ordinary broker path. `Delegate` creates or steers a durable agent task. `Drive`
requests Computer Use and stays unavailable until that driver exists. Natural
language may suggest a mode in the UI; only an explicit user action selects one.

Context is attached by reference with disclosed cost. An attachment names a
file, symbol range, diff, artifact revision, or terminal command block from
ADR 0021, and resolves through Rust rather than the renderer. Before any
provider call the composer shows the resolved byte and token cost and the
redactions that will be applied. An attachment is a reference and a digest, not
a copy pasted into the prompt, so the same context can be re-resolved and
audited later.

A Task Contract is a durable, versioned object holding goal, scope,
constraints, definition of done, attached context references, requested
capability profile, and attention policy. It is authored or edited by the user
before dispatch, and it is bound to the task the way an operation is bound to
its revision: editing the contract creates a new revision and invalidates
decisions taken against the old one. It is the inverse of the provider-supplied
plan capsule the Native shell renders today — that is the agent's proposal, this
is the user's instruction.

The contract narrows and never widens. Its requested capability profile is an
input to the ADR 0016 context compiler and the ADR 0014 policy composition,
subject to the same intersection rules. A contract cannot grant authority the
user or managed policy does not already allow, and it cannot select `user`
execution mode for an agent.

## Consequences

- Delegation becomes reviewable before it runs, instead of being reconstructed
  afterwards from a conversation.
- Context stops being invisible: the user learns the cost and the redaction
  before a provider sees anything.
- Attachments need a Rust-owned resolver with its own bounds, because a
  renderer must not read the workspace to build a prompt.
- `Drive` is declared here but remains disabled, so the composer does not
  advertise an authority the product cannot enforce.
- Voice, when it arrives, produces or edits a Task Contract rather than text,
  which is the boundary ADR 0007 requires.

## Implementation evidence

- `hyper-term-protocol::orchestration` defines the versioned contract,
  attachment, binding, disclosure, and intent vocabulary. Contract digests and
  revisions are Rust-owned durable state.
- The daemon resolves bounded attachment references, rejects traversal,
  symlinks, stale digests, oversized inputs, and unreadable inputs, and binds
  every proposed effect to the current contract revision.
- The Agent Gateway records the exact provider payload digest, bytes, estimated
  tokens, adapter protocol, and source ranges only after the provider accepts a
  turn. Failure to persist that receipt cancels the turn.
- Native and Workbench expose an explicit intent control. `Drive` is visibly
  unavailable; prompt text cannot select an intent. Contract blocks have real
  renderers in both hosts.

## Validation

- No prompt text can change the selected intent; `Ask` cannot produce an
  operation proposal under any input.
- Attachment resolution is bounded and fails closed on traversal, symlink,
  oversized, and unreadable inputs, and never runs in the renderer.
- Disclosed byte and token cost matches what the provider request actually
  carries.
- Editing a contract invalidates prior approvals bound to the previous
  revision.
- A workspace-supplied or model-supplied contract cannot widen the compiled
  capability profile beyond user and managed policy.
