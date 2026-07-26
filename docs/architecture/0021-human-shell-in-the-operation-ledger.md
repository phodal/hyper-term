# ADR 0021: Record human shell work in the same operation ledger

- Status: accepted
- Date: 2026-07-25
- Accepted: 2026-07-26
- Depends on: [ADR 0002](0002-runtime-authority-boundaries.md),
  [ADR 0009](0009-rust-acp-mcp-adapters.md),
  [ADR 0011](0011-versioned-block-render-document.md), and
  [ADR 0014](0014-rust-owned-coding-agent-sandbox.md)
- Refines: the user-shell boundary in
  [ADR 0014](0014-rust-owned-coding-agent-sandbox.md)

## Context

`OpenUserShell` creates an ordinary interactive PTY and records nothing beyond
a terminal session and its byte replay. Only OSC 7 is parsed today, in the
terminal WebView's metadata path. No command boundary, exit status, duration,
or actor reaches the journal.

The result is a ledger that explains in detail what an agent did and is silent
about what the person did, in the same workspace, in the same minute. The
user-needs study ranks "Bash history cannot explain actor, intent, authority, or
side effects" as a Critical problem and names a shared human/agent ledger as the
product's durable differentiation. The landscape study reaches the same
conclusion from the other direction: command blocks with actor, cwd, exit, and
duration are table stakes that Hyper Term currently lacks.

## Decision

Human shell work is recorded in the same Operation Ledger as agent work.
Recording is not governing: this ADR adds evidence, and changes neither the
authority nor the semantics of an ordinary terminal.

Reviewed zsh and bash integration supplies command boundaries over an
authenticated, one-session side channel. The daemon issues a random token to
the shell integration, validates an HMAC over each framed marker, consumes the
token before user commands run, and never places it in the transcript. Raw OSC
133 or OSC 633 emitted by a child remains untrusted terminal output and cannot
create or group a human command block. OSC 7 may still update presentation cwd
metadata, but it never establishes actor identity, satisfies an approval, mints
a lease, asserts completion, or changes policy.

A completed human command becomes a ledger entry with `Actor::User`,
`SandboxEnforcement` absent, and no approval — because the user already had that
authority. An agent command remains a proposal with an approval, a compiled
profile, and a one-use lease. Both appear on one timeline with the same query
surface, and each states which authority actually ran it. The receipt for a
human command records a redacted command presentation, a digest of the exact
command bytes, cwd, exit or signal, duration, terminal identity, and transcript
byte range; it does not claim a sandbox boundary that was not applied.

The user terminal keeps its existing contract exactly. Keystrokes, signals,
resize, alternate screen, job control, and mouse reporting reach the PTY
unmodified. Recording is passive and derived from the existing ordered
transcript; it does not sit in the input path. Without shell integration
installed the terminal degrades to today's undifferentiated stream, which is the
correct failure mode and follows the central lesson of
`docs/research/idea-new-terminal-audit-2026-07.md`.

Command output is referenced, not copied. A block records a bounded transcript
range and content digest; retained bytes stay under the existing terminal
replay and retention policy rather than being duplicated into the journal.
Human shell recording is a user-visible setting that can be disabled per
workspace, and disabling it removes future entries rather than silently
degrading them.

A human command block is attachable to the composer by reference under
ADR 0022. Attaching a block discloses its byte and token cost before any
provider call; recording a command never sends it anywhere.

## Consequences

- The ledger can finally answer "who did this" across both actors, which is the
  precondition for task story, model view, and cross-task search in ADR 0024.
- Command blocks use offsets in the existing ordered PTY transcript. They do
  not depend on a canonical VT cell-grid model.
- A new class of potentially sensitive content enters durable state. Retention,
  redaction, and the per-workspace opt-out are part of this decision, not a
  follow-up.
- `BlockKind::Terminal` gains a real payload and therefore a real Native
  renderer, replacing the inert fallback it currently receives.

## Implementation evidence

- `shell-integration/hyper-term.{zsh,bash}` implements the reviewed framing
  snippets; `hyper_term_daemon::shell_integration` validates authentication,
  ordering, bounds, and redaction before journaling.
- `OpenUserShell` remains unchanged. Recording is opt-in through the distinct
  `OpenRecordedUserShell` request and therefore fails back to the ordinary PTY
  path without changing terminal input semantics.
- Human receipts project into the same ledger and `BlockKind::Terminal` path as
  agent operations, with `Actor::User` and `sandbox_enforced = false`.

## Validation

- An ordinary shell session with integration disabled behaves byte-identically
  to today, including signals, resize, job control, and final output drain.
- Forged OSC 133 and OSC 633 sequences emitted by a child process cannot create
  a human-authored block, alter an actor, or satisfy an approval.
- Human and agent commands issued in the same workspace appear on one ordered
  timeline with correct and distinguishable actor attribution.
- A human receipt never reports a sandbox backend or an enforcement claim.
- Disabling recording stops new entries without corrupting existing ones;
  secret-bearing fixtures respect the retention and redaction policy.
