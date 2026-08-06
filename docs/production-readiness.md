# Hyper Term production readiness

- Status: draft
- Date: 2026-07-25
- Assessed against: `main` at `72add5b`, ADR 0001–0017

This document records what stands between the current Alpha and a 1.0 that a
person can install, trust, and use every day. It is a delivery plan, not an
architectural decision. Where a gap requires a new or amended decision, it
names the ADR instead of deciding here.

## Current state

The authority architecture is the strongest part of the product and is not on
the critical path. `hyper-term-core` has survived three shell replacements
without acquiring a renderer dependency. The Agent capability plane (`HTAP`),
the operation-scoped execution-context compiler, the sandbox tiers, the
artifact acceptance chain, and the provenance/SBOM gate are implemented and
tested.

What is not ready is the part a user touches for a hundred hours: durable state
that grows without bound, configuration that only exists as command-line flags,
a transcript that silently discards history, a terminal that cannot restore a
screen, and an application that cannot update itself.

Everything below is evidence-backed against the current tree. Line references
are to `main` at the assessed commit.

## Release gates

A build is production ready when all of the following hold on macOS:

1. **Bounded state.** A machine running Hyper Term daily for a month starts in
   the same time as a fresh install, and disk use is bounded by a stated policy.
2. **Authenticated authority.** No same-user process can obtain desktop
   controller authority by connecting to a socket path.
3. **Reachable capability.** Every advertised capability is configurable from
   the installed application without relaunching it from a terminal.
4. **Honest history.** Nothing the Rust kernel journals is silently invisible in
   the product, and no transcript is truncated without the user being told what
   was lost and being able to recover it.
5. **Recoverable terminal.** A daemon restart, renderer crash, or reconnect
   restores the visible screen, not only the last N bytes.
6. **Supportable failure.** Any crash produces a local artifact sufficient to
   diagnose it without asking the user to reproduce under instrumentation.
7. **Safe upgrade.** Installing a new version is a single verified action with a
   defined state-compatibility contract and a tested rollback.

Cross-platform delivery is explicitly **not** a 1.0 gate. See "Out of scope".

---

## P0 — blockers

### P0.1 The operation journal grows without bound

`crates/hyper-term-core/src/journal.rs` implements an fsynced append-only JSONL
writer with no compaction, rotation, retention, or checkpoint materialization.
Every ACP turn, tool call, operation revision, approval decision, artifact
acceptance, and runtime-trace batch appends permanently. The daemon also
revalidates every journal-referenced artifact when it reopens its state
directory (ADR 0004), so startup cost grows with total lifetime history rather
than with live state.

ADR 0006 already specifies the mechanism — "the journal stores one ordered
writer per stream and periodically materializes versioned checkpoints. A
projection is rebuilt from the nearest compatible checkpoint plus later events."
The checkpoint half was never built. ADR 0017 lists "journal compaction and
long-term retention policy" as an unresolved follow-up.

**Do:** implement versioned checkpoint materialization plus a retention policy
for superseded events and orphaned artifact-store entries. Startup must load the
nearest compatible checkpoint, not replay from event zero. Retention must be a
stated, user-visible policy, not an implicit truncation.

**Exit:** a synthetic 100k-operation journal opens within the same budget as a
fresh state directory; the replay digest before and after compaction is
identical; a crash during compaction leaves the previous journal intact.

**Owner ADR:** amend ADR 0006 (checkpoints) and resolve the ADR 0017 follow-up.

**Measured, 2026-08-06.** A state root in daily development use since 2026-07-19
held 83 MB. The journal was 410 KB across 923 events — real unbounded growth,
but not yet the cost the user pays. 76 MB of it was four agent runtime roots
under `agent-runtime/agents/`, one of them a 69 MB Codex home whose
`plugins/` cache alone held four multi-megabyte template assets. The oldest had
survived 18 days.

`close_session` did remove a session root on the graceful path, so this was
never visible in a normal quit — only a crash, a forced quit, or a rename of the
session directory scheme left one behind, and nothing ever collected it.
`agent_gateway/runtime_reclaim.rs` now reclaims `agents/` and `brokered-mcp/` at
gateway startup, where the state-root lock guarantees no live session owns them.
This is a separate leak from the journal and does not close P0.1: journal
checkpointing and artifact-store retention remain unbuilt.

### P0.2 The desktop control plane has no authentication (resolved)

The desktop socket now authenticates. `spawn_unix_server` generates a
`DesktopControlCredential` per launch (`unix_server.rs:100`) and the Hello
handler rejects every connection that cannot present it
(`unix_server.rs:801`), answering `upgrade_required` when no credential is
offered and `authentication_failed` when the wrong one is. The check runs
inside the Hello exchange, before any subscription or lease is registered.
`peer_uid_matches_process` (`unix_server.rs:916`) adds the peer-UID check as
defense in depth, using `LOCAL_PEERCRED` on macOS and `getpeereid` elsewhere,
and fails closed on Unix platforms that offer neither.

`desktop_control_rejects_missing_and_incorrect_credentials`
(`crates/hyper-term-daemon/src/client.rs:297`) covers all three outcomes.

**Decision:** ADR 0017 Phase 1 step 2 is implemented. Filesystem permissions
remain defense in depth rather than the control.

### P0.3 Every capability is a command-line flag

`crates/hyper-term-daemon/src/desktop.rs:59-78` exposes twenty options —
remote MCP configuration, Tier 2 Lima runner and image digest, Codex/Claude/
Copilot executable paths, Codex auth file, state directory, shell cwd. The
Native shell has no settings surface, no preferences window, and no
configuration file. The only persisted user preference in the entire product is
the terminal screen-reader toggle, stored in WebView local storage.

A user who installs the signed `.app` and opens it from Finder therefore cannot
reach remote MCP, cannot enable Tier 2 isolation, cannot point at a specific
provider binary, and cannot relocate durable state. The features exist and are
tested; they are unreachable through the shipped launch path.

**Do:** add a Rust-owned, versioned settings store under the state root, a
Native preferences surface for the subset that is safe to expose, and a
documented precedence order (built-in default → settings file → CLI flag). Keep
security-relevant values — Lima image digest, remote MCP endpoints, credential
references — reviewed inputs, not free-text fields, consistent with ADR 0016's
rule that workspace configuration may narrow but never widen policy.

**Exit:** a Finder-launched build can configure a remote MCP server and enable
Tier 2 without a terminal; settings changes are journaled as ordinary
operations; an invalid settings file fails closed with an actionable message
rather than silently reverting to defaults.

**Owner ADR:** new ADR. Settings are a trust-boundary input and deserve one.

### P0.4 The Agent transcript hard-truncates at 128 blocks

`max_agent_blocks = 128` (`apps/desktop/src/desktop_model.zig:24`) is a
fixed-size array in the model (`desktop_model.zig:561`). Blocks beyond the
window are discarded and the model sets `agent_history_clipped`
(`apps/desktop/src/agent_projection.zig:399`). ADR 0011 decided the transcript
is "one variable-height virtual block list" and set a validation gate of
100,000 blocks with stable IDs and anchors. That gate cannot pass against a
truncation window, and 128 blocks is roughly one long agent session.

Rust retains the full history in the journal, so this is a renderer limitation,
not data loss — but the product currently gives no way to reach the retained
history.

**Do:** either implement real virtualization over a windowed Rust projection
(the gateway already streams `BlockSnapshot` + ordered `BlockPatch`, so the
windowing belongs on the Rust side), or — if 128 is an accepted product
constraint — make the clipped state explicit and give the user a path to the
retained journal. Silently dropping the beginning of a conversation is the one
behaviour that is not acceptable.

**Exit:** a 10,000-block session scrolls to its first message; scroll anchors
and expansion state survive patches; Native frame budget holds.

**Owner ADR:** supersede the virtualization section of ADR 0011.

### P0.5 Projected block kinds require an explicit Native route (resolved)

The Native router now gives `Task`, `Receipt`, `Terminal`, and `Review`
specialized bounded renderers. Authenticated human-shell terminal receipts use
their existing evidence route. `Diagnostic`, malformed, trust-rejected, and
unknown future blocks use the inert diagnostic fallback instead of disappearing.

The fallback is keyed by `block_id`, bounded to the Native block capacity, and
exposes no actions. It keeps protocol failures visible without treating payload
text as markup or commands. (`agent_diagnostic_*` in the Zig model remains a
separate client-side session diagnostic.)

**Decision:** `Receipt`, ordinary agent `Terminal`, and `Review` receive
first-class evidence renderers. Unsupported or invalid blocks use the fallback.

**Exit:** a fixture that emits one of every `BlockKind` renders every block; a
new protocol variant added to `BlockKind` fails a test until it has a renderer
or an explicit fallback registration.

### P0.6 The terminal cannot restore a screen

`crates/hyper-term-core/src/terminal.rs:117` is a 4 MiB ordered byte replay
buffer. There is no VT parser, cell grid, or damage model anywhere in the
workspace — neither `wezterm-term` nor `alacritty_terminal` is a dependency.
ADR 0013 describes the terminal plane as sending "ordered cell-grid snapshots
and damage records"; the implementation sends bytes.

Consequences for daily use: any scrollback beyond 4 MiB is unrecoverable after
a reconnect; a reattaching client replays raw bytes rather than restoring a
screen, so alternate-screen programs, in-place progress output, and partial
escape sequences reattach incorrectly; ADR 0001's exit gates for 10 MiB and
100 MiB bursts and for scrollback memory at 100k and 1M lines have never been
measured (current evidence is an 8 MiB burst).

ADR 0017 already lists "canonical VT screen-state snapshots for Terminal
recovery" as an unresolved follow-up.

**Do:** add a Rust-side VT screen model behind the existing `TerminalModel`
seam. Ship snapshot-plus-delta reattachment. Measure the ADR 0001 gates once the
model exists. This does not require the native cell renderer — xterm.js remains
the presentation layer.

**Exit:** kill and reattach a client mid-`vim` and mid-`top` and restore the
correct screen; 100 MiB burst with zero lost bytes and bounded memory;
documented scrollback memory at 100k and 1M lines.

**Owner ADR:** new ADR, or amend ADR 0013's rendering-planes section, which
currently describes something that was not built.

### P0.7 No in-app update path

`docs/release/macos-app.md` states plainly: "The Alpha has no in-app updater."
Upgrade is a documented manual sequence — download, verify SHA-256, `codesign
--verify`, `spctl --assess`, back up `~/Library/Application Support/Hyper Term`,
rename the previous app, install, verify, keep the old bundle for rollback. The
same document declines to claim backward-compatible state migration: "the
project does not claim arbitrary backward-compatible state migrations."

For a locally installed application that owns durable state, that is not a
shippable upgrade story. It is also a security property: without an update
channel, a shipped vulnerability stays on user machines.

**Do:** two separate pieces of work.

- A signed update channel with staged download, signature and notarization
  verification before replacement, atomic install, and tested rollback. ADR 0003
  already establishes the constraint that Hyper Term updates the signed bundle
  as a unit and does not hot-replace the nested Deno executable.
- A **state compatibility contract**: every durable store already carries a
  schema version and several have tested migrations (artifact editor v2,
  runtime trace v2, bug capsule v2, artifact storage v2). What is missing is the
  policy — which versions a build accepts, what happens on downgrade, and
  whether a rejected state directory is quarantined rather than discarded.

**Exit:** an in-place upgrade and a rollback both preserve Terminal and Agent
state and are covered by an automated gate; a state directory from an unknown
future schema fails closed with a recovery path instead of being overwritten.

**Owner ADR:** new ADR for the update and state-compatibility contract.

---

## P1 — required for a supportable 1.0

### P1.1 Only renderer crashes produce a report

`crates/hyper-term-daemon/src/desktop_crash.rs` writes bounded, private
metadata for Native renderer crashes only. A panic in the daemon, a driver
supervisor failure, or a supervisor crash produces nothing durable. The Bug
Capsule (ADR 0006) is an excellent artifact but is Agent/Artifact-scoped and
user-initiated.

**Do:** extend the crash-report path to the daemon and supervisor with the same
bounded, redacted, local-only contract. Include daemon instance, protocol
versions, active task/terminal counts, and the last N journal sequence numbers —
never payloads.

### P1.2 Generic local MCP is implemented but unreachable

`local_mcp_runtime.rs` (928 lines), `mcp_client.rs` (1,463 lines), the gateway
routes at `agent_gateway.rs:596-598`, and the macOS integration tests are all
in place. The packaged desktop passes `local_mcp_servers: Vec::new()`
(`desktop.rs:189`). There is no flag, no config file, and no Native surface —
compare remote MCP, which has `--remote-mcp-config`, `desktop_remote_mcp.rs`,
and a 422-line Native panel.

A tested authorization surface that no shipped code path can reach will rot, and
it will rot at a security boundary.

**Do:** fold this into P0.3's settings work, or mark ADR 0016 Phase 2 as
"library implemented, product not exposed" and add a CI assertion that keeps the
path compiling and tested until it ships.

### P1.3 The sandbox receipt cannot answer an audit question

`SandboxReceipt` (`crates/hyper-term-protocol/src/sandbox.rs:250`) carries
backend, `enforced`, two digests, timestamps, outcome, exit code, and
violations. ADR 0014's "Audit and observability" section requires operation and
revision, actor, driver, executable identity, command digest, cwd, worktree
revision, backend version, lease scope, bounded resource and network summaries,
produced artifact digests, and the transparent / sandboxed-opaque /
remote-opaque / unsandboxed classification. None of those fields exist.

Relatedly, `SandboxProfile` (`sandbox.rs:186`) has no `profile_id` or
`profile_revision`, so ADR 0014's five named built-in profiles
(`agent-read-only` through `danger-full-access`) do not exist as objects —
profiles are assembled ad hoc at each call site. `AdditionalPermissions` has no
type at all, so bounded escalation has no protocol representation.

**Do:** introduce the named profile catalog with stable identity and revision,
add `AdditionalPermissions`, and extend the receipt to the ADR's field set. This
is what makes "equivalent profiles compile to stable canonical digests" and
"approval authorizes a bounded escalation" true rather than aspirational.

### P1.4 PTY descendant supervision and session eviction

ADR 0017 lists "complete PTY descendant supervision and exited-session eviction"
as unresolved. `daemon_terminal.rs` transitions on PTY exit but there is no
eviction policy for exited sessions and no descendant accounting. A long-lived
daemon accumulates terminal records and their replay buffers (4 MiB each by
config default).

The 2026-07-29 performance pass releases supervisor ownership when a desktop
tab explicitly ends its reconnect contract, and covers final-output/exit-barrier
delivery during that release. Natural process exit still retains replay for
the existing late-subscribe and Unix reconnect contract, so it does not yet
provide the bounded historical eviction policy required here.

**Do:** define and implement eviction, and bound total resident replay memory
across sessions.

### P1.5 Single window

`apps/desktop/src/app.native` composes one window. ADR 0012's replacement gates —
retained by ADR 0013 — require "native/WebView focus, keyboard lease, drag/drop,
clipboard, menus, multiple windows, isolated origins". Multiple windows is a
baseline expectation for a terminal.

### P1.6 Native canvas accessibility

The terminal has real screen-reader coverage: a focus-only keyboard-operable
toggle, xterm's `role=list` row projection, an assertive live region, and a
browser gate that verifies CJK PTY output reaches list items. The Native canvas
side has layout and accessibility audits in the snapshot fixtures, but there is
no VoiceOver navigation gate for the Agent transcript, approval chrome, or
composer — the surfaces where an approval decision is actually made.

**Do:** add a VoiceOver-driven gate for the approval path specifically. An
approval a screen-reader user cannot read is an approval they cannot give.

### P1.7 Documentation and ADR hygiene

From the architecture review: ADR 0017 cites wire protocol version 12 against
`PROTOCOL_VERSION = 13`; ADR 0004 and 0011 cite Block schema version 2 against
`BLOCK_SCHEMA_VERSION = 4`; ADR 0013's five Zig line-count claims are all stale;
`AGENTS.md:12` still constrains `hyper-term-core` against Tauri, which the
repository no longer contains.

**Do:** add a `deno task check:adr` gate that verifies constants cited in ADR
prose against the code, and move volatile evidence (line counts, timings) out of
ADR bodies into the benchmark documents that already exist for that purpose.

---

## P2 — after 1.0

- **Linux and Windows.** ADR 0014 already reports Windows and broader Linux
  profiles as unsupported and fails closed. `runtime/deno-manifest.json` carries
  only `apple-darwin` targets and `release.yml` builds only macOS. Keeping this
  out of 1.0 is the right call; the ADR 0003 and ADR 0012 validation gates that
  still demand per-platform artifacts should be amended to match.
- **Computer Use.** Currently an enum variant in two places plus a Bug Capsule
  exclusion row, while six ADRs describe it as an in-boundary capability. Either
  demote it to "planned" across those ADRs or write its own decision record.
- **Declarative UI IR.** ADR 0004 decides the IR and the `@hyper/ui` registry are
  the default and generated TSX is the escape hatch. Neither the IR nor the
  registry exists; the product ships only the escape hatch. Amend the ADR to
  match reality, or build the registry.
- **Web Renderer Kit.** `dist/web-renderers` ships as a release asset with its
  own manifest and host contract and is verified in CI, but has no decision
  record beyond a note in ADR 0013.
- **`hyper-term-daemon` decomposition.** 43,525 lines, 62% of the workspace's
  Rust, with `desktop.rs` exactly at the 2,000-line budget. ADR 0016 deliberately
  keeps five crates until a second consumer justifies extraction; that holds, but
  the crate needs internal module boundaries.
- **Repository hygiene.** `.codex-smoke-artifacts/` is untracked and absent from
  `.gitignore`; it contains screenshots, smoke logs, and `keychain-native/` and
  `remote-mcp-native/` directories.

---

## Suggested sequencing

**Milestone A — trustworthy (P0.2, P0.5, P1.1).** Close the authority gap, make
kernel-recorded diagnostics visible, and make failures diagnosable. These are
small, independent, and reduce the risk of everything that follows.

**Milestone B — durable (P0.1, P0.7, P1.4).** Checkpoints and retention, the
state-compatibility contract, and session eviction. Do these together: they all
touch the same durable-state surface, and the update contract depends on knowing
what state a build accepts.

**Milestone C — usable (P0.3, P0.4, P1.2).** Settings store and surface,
transcript history, and local MCP exposure. P0.3 unblocks P1.2, and both need
the same review-and-precedence rules.

**Milestone D — terminal-grade (P0.6, P1.5, P1.6).** VT screen model and
reattachment, multiple windows, approval-path accessibility. This is the largest
single piece of engineering and is deliberately last, because a terminal that
loses scrollback is survivable in Alpha while an unauthenticated control plane
is not.

**Continuous — P1.3, P1.7.** Sandbox profile catalog and receipt fields, and the
ADR consistency gate. Both are incremental and can land alongside any milestone.

## Out of scope for 1.0

Named here so they are decisions rather than omissions: Windows and Linux
application delivery, Computer Use, the declarative UI IR, remote/managed policy
distribution, telemetry of any kind, and multi-user or remote daemon access.
