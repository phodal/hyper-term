# ADR 0003: Bundle Deno as a brokered sidecar and defer in-process embedding

- Status: accepted
- Date: 2026-07-18
- Depends on: [ADR 0002](0002-runtime-authority-boundaries.md)

> Platform reconciliation (2026-07-25): packaged Deno runtime artifacts are
> currently qualified only for Apple Silicon and Intel macOS. Linux containment
> tests do not constitute a packaged Linux product, and Windows is unsupported.
> Per-platform size gates apply only when a new target is explicitly qualified.

## Context

The Agentic UI toolchain needs TypeScript/TSX, npm and JSR packages, language
services, formatting, checking, and a runtime for pure extension logic. Deno is
implemented in Rust and uses V8 and Tokio, but that does not make linking its
internal crates into the terminal process the safest integration.

`deno_core` supplies a V8 `JsRuntime`, an event loop, extensions, and Rust ops.
It does not supply the complete Deno CLI, TypeScript toolchain, npm/JSR loading,
or the CLI permission model. `deno_runtime` adds many `Deno.*` operations but is
a slim, rapidly changing internal layer; the full CLI plumbing is still not a
stable embeddable library. An in-process V8 fatal error, out-of-memory failure,
or dependency upgrade would share the PTY process's fate.

## Decision

Hyper Term will distribute an exact, signed Deno executable as an external
binary and run it as one or more Rust-supervised sidecars.

Each application release records the Deno version, target triple, SHA-256,
signing identity, and tool protocol version in a runtime manifest. The Rust
supervisor verifies this manifest before launch, places the child in an OS
process group or job object, sanitizes its environment, applies resource and
deadline limits, and owns restart and update rollback.

The sidecar communicates over a dedicated local Unix socket or Windows named
pipe using framed, versioned JSON messages. Standard error is a bounded log
stream and is never mixed with protocol frames.

Different trust domains use different processes, not merely different ES
modules or workers. A package-analysis process, a workspace language-service
process, and a future extension process may therefore have different capability
profiles and failure budgets.

## Permission integration

The production boundary does not depend on Deno's external permission broker.
Rust's `PermissionBroker` authorizes the exact compile, LSP, or package operation
before launch, and the Rust-compiled OS sandbox is the runtime enforcement
boundary. The supervised process receives no interactive prompt or ambient
workspace capability.

A compatible shipped Deno may additionally use `DENO_PERMISSION_BROKER_PATH`
with a private Unix socket or named pipe. When enabled, malformed, reordered,
disconnected, and unavailable broker traffic must terminate the sidecar. This
remains defense in depth: initial imports, CLI internals, FFI, and native code
cannot be assumed to cross the runtime permission API. Hyper Term therefore
does not weaken its curated graph, offline cache, selected paths, provenance,
or OS containment when that optional hook is unavailable.

The runtime policy is:

- normal edit and replay sessions are offline. Commands that support the flags,
  such as relevant check, bundle, or install steps, use frozen and cache-only
  modes; LSP and other long-lived modes use a prewarmed cache, denied network,
  selected working directories, and OS containment;
- import maps, `deno.lock`, package cache, and allowed origins are release or
  workspace artifacts with content digests;
- dependency installation is a separate, user-visible operation with network
  capability. Rust validates, accepts, and records the resulting lock/cache
  revision before another runtime may use it;
- `run`, FFI, Node-API native addons, and arbitrary executable access are denied;
- agents and MCP servers are always launched by Rust, never by Deno;
- all broker decisions are linked to the requesting operation and runtime PID.

Initial static module graph imports can load local, npm, JSR, or remote modules
without a Deno runtime permission check. Deno CLI tooling also cannot be assumed
to route every internal read or network action through runtime permissions, and
FFI or native code can bypass the permission layer. Curated import maps, frozen
locks where supported, prewarmed offline caches, selected working directories,
OS containment, and provenance checks therefore remain mandatory.

See Deno's [external permission broker](https://docs.deno.com/runtime/fundamentals/security/#permission-broker),
[permission limitations](https://docs.deno.com/runtime/fundamentals/security/#permissions-that-bypass-the-sandbox),
and [supply-chain guidance](https://docs.deno.com/runtime/packages/supply_chain/).

## Deno responsibilities

Deno may provide:

- `deno lsp`, TypeScript diagnostics, completion, formatting, and checking;
- locked npm/JSR graph resolution and cache preparation;
- pure UI source transforms and compiler validation;
- test and export-time verification of generated React projects;
- pure extension adapters whose inputs and outputs are bounded DTOs.

Rust owns workspace file authority and artifact acceptance. Deno receives
immutable virtual source snapshots or a Rust-created read-only snapshot root,
plus a private content-addressed cache and scratch directory. It never writes
the live workspace directly. It does not own PTYs, shell execution, ACP/MCP
effects, Computer Use, permissions, accepted file/cache/artifact revisions, or
the operation journal.

## Deferred choices

- `deno_core` may later host a small, trusted, snapshot-backed script engine on
  a dedicated thread. It is not the v1 UI toolchain.
- `deno_runtime` remains deferred until it exposes a stable embedding surface
  that materially reduces sidecar cost.
- Deno's experimental bundler may be a compiler backend behind the artifact
  protocol; it is not the artifact protocol itself.
- Deno Desktop is not the application host. It is too new and would make the JS
  runtime own the native window and capability bridge.

## Consequences

The main benefit is failure and upgrade isolation while retaining the complete
Deno toolchain. The costs are application size, an additional resident process,
cross-platform binary signing, cache management, and IPC latency. Long-lived,
lazy sidecars amortize startup cost; no Deno process is started for a terminal-
only session.

## Implementation evidence (2026-07-19)

The first cold-path compiler uses one Rust supervisor per Deno child and bounded
JSON Lines over inherited stdio rather than a multiplexed local socket. It
starts only after the permission broker authorizes
`hyper_term.genui.compile`. Rust verifies the Deno executable, compiler script,
and `esbuild.wasm` digests, clears the environment, grants read access only to
the two runtime assets, waits for a versioned ready message, and recomputes the
returned artifact digest. The packaged macOS app carries and signs all three
runtime files; a signed-bundle probe compiles successfully with network, write,
run, FFI, and workspace access absent.

The compiler response remains a candidate. The MCP gateway must submit it to a
separate daemon control request bound to the exact authorized operation and
revision. Rust accepts only a dispatching `hyper_term.genui.compile` operation,
persists the bounded candidate atomically with private permissions, and appends
only accepted metadata to the journal. A rejected candidate cannot replace the
previous artifact or acquire a renderer URL.

The Deno LSP and GenUI services now launch through a Rust-compiled macOS
Seatbelt profile with task lifetime. Before using the wrapper, the supervisor
recomputes the exact inner command digest and requires the manifest to carry
the compiled backend and profile digest. The LSP receives a read-only workspace
snapshot; both services can write only their private cache and scratch roots.
System runtime roots are readable for the signed executable, while only path
metadata needed for canonicalization is exposed above approved roots.

An ignored integration test runs the pinned real Deno binary and proves that a
task profile cannot read an undeclared host file, connect to a loopback listener,
or spawn `/usr/bin/touch`. Real LSP initialization and requests and a real GenUI
compile also pass inside their profiles. Deno flags remain defense in depth;
the test's denial evidence comes from the OS sandbox.

The trusted artifact editor now uses the same pinned LSP driver through an
authenticated ACP-only Agent endpoint. Rust materializes the accepted virtual
source tree into a private per-artifact snapshot, keeps draft changes in LSP
`didOpen`/`didChange` messages, and normalizes bounded diagnostics and completion
items before returning advisory data to CodeMirror. Closing the Agent session
shuts down the Deno process and removes that private snapshot. The WebView never
receives a workspace path or filesystem capability.

The ACP/Codex MCP tool plane now enables the same Deno LSP for workspace
queries without mounting the live workspace into the sidecar. At Agent-session
creation, Rust copies only bounded text/source files into a private snapshot,
skips symlinks and dependency/build trees, rejects file/count/byte/depth limit
violations, and registers that exact root with the outer Rust daemon. The
`hyper-term-mcp` process inside the Agent sandbox receives only tool-availability
flags and the broker control socket; it receives no Deno, compiler, WASM,
snapshot, cache, or scratch path. After approval it sends an operation-bound
execution request back to Rust. Rust validates task, operation, revision, tool
name, proposal digest, and argument digest before launching the Deno Seatbelt
outside the Agent process tree. Identical retries return the cached result;
different-input replays fail closed.

This split is required on macOS because a child inherits the provider's
Seatbelt and cannot apply another `sandbox-exec` profile. Running Deno in the
connector produced `sandbox_apply: Operation not permitted`; dropping the
inner profile would have weakened the boundary. Keeping the connector as a
proposal/proxy process avoids nested Seatbelt while retaining the narrower
Deno filesystem and process policy. Closing the Agent waits for an in-flight
authorized executor, unregisters it, and removes the private runtime root. A
contained ACP integration test obtains the Diff/GenUI/LSP catalog, authorizes
an LSP query through the Rust operation ledger, and returns the result to the
ACP turn.
If the selected directory exceeds or violates the snapshot contract, the
partial snapshot is removed and the session starts with the narrower
Diff/GenUI catalog instead of failing or exposing the live directory. Deno LSP
returns only after the user selects a bounded workspace that can be captured
safely.

The supervisor now treats a request deadline as a lifecycle boundary. If an
effect times out, it sends `SIGTERM` and then `SIGKILL` to the complete process
group, retains `UnknownExecution`, and therefore forbids automatic replay. A
separate test includes a descendant that ignores `SIGTERM` and proves the group
is gone before `stop` succeeds. Frames, the event queue, and stderr tail are
bounded, so a child cannot create an unbounded in-process output buffer. The
supervisor now enforces an 8 MiB pending-output budget by decoded payload bytes,
releasing the budget only as events are consumed. The separate Codex and LSP
inboxes apply the same byte budget after removing events from the supervisor
queue, closing the queue-to-inbox transfer loophole. A test floods two valid
frames whose aggregate exceeds the budget and proves fail-closed termination.

MCP execution receipts now distinguish `succeeded`, `failed`, and
`unknown_execution`. The new outcome is additive: legacy journal records with
only the boolean `succeeded` field still replay. A timed-out or output-flooded
effect remains `UnknownExecution` in the operation ledger and Workbench rather
than being collapsed into a definitive failure. The failed call is never
retried. Its terminal driver is discarded, while its immutable launch config is
retained so a later, separately proposed and authorized tool call may start a
fresh sidecar lazily.

This closes distribution, framing, least-Deno-permission, macOS task
containment, bounded in-process output, process-group hang/kill, and safe lazy
sidecar replacement slices.

## Resource and platform reconciliation (2026-07-25)

Every production Deno GenUI and LSP driver now carries a 1 GiB resident-memory
budget; ACP/Codex provider drivers carry a separate 2 GiB budget. A dedicated
Rust supervisor thread reads macOS `PROC_PIDTASKINFO` or Linux `/proc` resident
accounting every 50 ms. Crossing the budget emits a bounded protocol failure,
terminates the complete process group, and retains `UnknownExecution` whenever
an effect was in flight. A regression test forces the limit, proves that the
sidecar dies without becoming replayable, and immediately starts another
healthy supervised process to show that the Rust kernel remains available.
This is an explicit host-enforced RSS budget, not a claim that Seatbelt or Deno
permissions are a memory sandbox.

Linux Deno containment uses the same Rust-compiled profile through Bubblewrap;
the real Ubuntu gate proves offline, out-of-scope file, and child-process denial.
The browser and cold-process benchmarks publish warm latency and scale evidence,
while package assembly pins and signs the Deno/runtime manifest and now ships a
complete SBOM. Hyper Term updates the signed application bundle as a unit, so it
does not independently hot-replace a Deno executable whose rollback would need
a second updater transaction. The optional Deno external broker remains an
additional hook; the required allow/deny/unavailable behavior is already owned
and tested at the Rust operation broker before any sidecar launch.

## Validation gates

- Measure cold start, warm request latency, idle CPU, resident memory, and
  installer-size delta on every supported target.
- Keep kill, hang, output-flood, and uncertain-outcome regression probes green;
  memory-pressure the sidecar and prove the Rust kernel and PTYs remain healthy
  without replaying effects.
- Verify allow, deny, malformed, reordered, disconnected, and unavailable
  permission-broker cases fail closed.
- Prove commands supporting `--cached-only --frozen` work with all network
  interfaces unavailable, and separately prove LSP and long-lived modes remain
  offline with prewarmed caches and OS containment.
- Prove `run`, FFI, native addons, undeclared environment, and out-of-scope file
  access are denied by both policy tests and OS containment.
- Sign the nested executable before signing/notarizing the desktop bundle, and
  verify update checksum, atomic replacement, and rollback.
