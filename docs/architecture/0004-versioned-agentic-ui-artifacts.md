# ADR 0004: Represent Agentic UI as versioned artifacts, not native authority

- Status: accepted
- Date: 2026-07-18
- Depends on: [ADR 0002](0002-runtime-authority-boundaries.md),
  [ADR 0003](0003-brokered-deno-sidecar.md)

> Reconciliation (2026-07-25): the trusted declarative `@hyper/ui` registry is
> not implemented. The current product default is digest-bound generated TSX
> compiled by the broker and rendered in the bridge-free isolated preview.
> Declarative UI IR remains a deferred, safer future profile rather than a
> capability the product claims today.

## Context

An AI-era terminal should be able to generate the interface best suited to the
current task: a deployment checklist, trace explorer, approval form, test
dashboard, table, diagram, or debugger. Treating model-generated HTML or TSX as
part of the trusted application would, however, give unreviewed code the same
origin and native bridge as the terminal.

The product also needs to know exactly which source, compiler, dependency set,
component schema, action contract, and permission decision produced the UI the
user saw. A transient React component is not a sufficient history record.

## Decision

Agentic UI is a content-addressed, versioned artifact. The shipped authoring
profile is generated TSX: Rust binds the complete virtual source tree and
compiler inputs into the accepted artifact, and the result executes only in an
isolated preview realm. This is the current default, not an escape hatch from a
declarative path that does not exist.

A declarative UI IR mapped onto a trusted, versioned `@hyper/ui` component
registry remains a deferred safer profile. It must define its schema, registry
versioning, accessibility contract, and migration gates before the product may
advertise or select it.

Source and event revisions are canonical. A JavaScript bundle is a derived,
discardable cache.

Each accepted artifact has a manifest conceptually shaped like:

```text
artifact_id = hash(canonical manifest of every semantic compile input)

semantic inputs
  source tree / entrypoint / dependency lock
  compiler + options / target + WebView capabilities
  component registry / transform + instrumentation policy / limits

UiArtifactManifest
  schema_version
  artifact_id / source_revision / parent_revision
  entrypoint / target / compiler_version / compiler_options_digest
  dependency_lock_digest / component_registry_version
  declared_actions[] / required_view_capabilities[]
  output_digest / source_map_digest / trace_schema_version
  limits / CSP profile / created_by / created_at
```

The output digest is validation data and is not substituted for the semantic
input identity. The compiler returns an `ArtifactCandidate`. Rust validates its
schema, digests, limits, allowed imports, actions, and parent revision before it
becomes an accepted `UiArtifact`. A stale candidate is discarded even if
compilation succeeded. A failed build leaves the last-known-good artifact
visible.

## Preview boundary

Generated TSX executes in a sandboxed iframe, isolated child WebView, or
equivalent separate origin that has:

- no Tauri `invoke` object or raw Rust command channel;
- no Deno, shell, filesystem, credential, clipboard, screen, or network API;
- a strict CSP and no remote script source;
- CPU, memory, message-size, and render-rate limits;
- one schema-validated `postMessage`-style host protocol.

The preview protocol is deliberately small:

```text
Host -> View: Init(snapshot, revision, locale, theme)
Host -> View: Patch(sequence, revision, data_delta)
View -> Host: ProposeAction(action_id, artifact_revision, inputs)
View -> Host: Trace(trace_event, artifact_revision)
View -> Host: RuntimeError(error, source_location)
```

An action declaration is not authority. `ProposeAction` creates or updates a
Rust-owned operation proposal. The permission broker validates its artifact
revision, action schema, target, inputs, and required capabilities. Editing any
of these invalidates an earlier approval.

## Component and package policy

- A future declarative registry must expose accessible, bounded components and
  typed action slots, not arbitrary React component imports.
- Generated TSX may import only explicitly externalized React and registry
  modules plus packages admitted by the artifact profile.
- Host components never pass native handles, secrets, or executable callbacks
  into the preview.
- HTML strings and terminal output are rendered as untrusted text unless a
  dedicated sanitizer and content type explicitly permit markup.

## Consequences

This design makes generated interfaces inspectable, replayable, shareable, and
revocable without turning them into plugins with ambient machine access. It
adds a compiler/validator step and prevents arbitrary npm UI packages from
running in the trusted shell. Some sophisticated generated views will require a
new registry component or an explicit elevated artifact profile.

## Rejected alternatives

- **Model emits HTML directly into the main document.** This collapses content
  and authority and makes CSP, event history, and source mapping unreliable.
- **Generated React imports the Tauri API.** A presentation artifact could
  execute effects without a stable operation revision.
- **Persist only the final bundle.** The source, dependency, compiler, and
  action history needed for debugging and reproducibility would be lost.
- **Allow arbitrary remote modules during compile or render.** The same source
  revision could produce different behavior and bypass dependency approval.

## Implementation evidence (2026-07-19)

Block schema version 3 introduced the `ArtifactAccepted` event
and an `isolated_artifact` Block containing accepted metadata only. The daemon
accepts a `GenUiArtifactCandidate` only for the exact revision of a dispatching
`hyper_term.genui.compile` operation. It revalidates bounded fields and digests,
writes bundle, CSS, and source map to an atomic private `0600` file, and verifies
every journal-referenced artifact again when reopening its state directory.

The projector keeps one stable artifact Block per task. A newer accepted event
revises that Block; an invalid candidate emits no accepted event and leaves the
last-known-good artifact and file intact. Integration tests cover acceptance,
rejection, restart validation, and projection after reopen.

The Agent gateway exposes task-bound preview and source-map endpoints only after
session authentication. It refuses stale artifact IDs, sends `no-store`, and
serves the preview capsule with a CSP whose `connect-src` is `none`. The Native
SDK compositor maps only a validated `isolated_artifact` Block into its dedicated
WebView pane; the pane has no native bridge. The current bounded source map is
injected into the preview capsule, retained outside artifact globals, and used
to render source-mapped runtime failures inside the isolated WebView itself. A
browser run of the same compiled capsule rendered an interactive React artifact,
mapped an intentional failure back to `/App.tsx`, and recovered after editing,
while Native layout tests prove Terminal/Agent tab switching, a full-width
default Agent conversation, and conditional mounting of the bounded editor
pane only for ACP sessions with a current artifact.

The hostile-artifact matrix now has executable browser and macOS evidence. The
browser gate types a hostile component through CodeMirror, waits for the real
`esbuild-wasm` rebuild, and proves that the opaque `allow-scripts` iframe cannot
reach its parent document, open a popup, write the clipboard, connect to the
network, or obtain a host API. It also sends a channel-matching message over
the 64 KiB envelope budget; the trusted Workbench rejects it without leaving
the ready state. A separate credential-using Claude ACP gate compiles the same
kind of probe through the approved MCP path inside the packaged Native SDK
application. The iframe observes no `window.zero` bridge, emits only the
bounded `security.native_denied` checkpoint, and the authenticated Rust runtime
trace endpoint journals that denial. The gate fails if
`security.native_exposed` ever appears.

New acceptance now also requires the exact bounded virtual source tree passed
to the supervised compiler. Rust attaches that snapshot after the Deno child
returns, validates its entrypoint, normalized paths, file count, and byte
budget, then persists it beside bundle, CSS, and source map in the private
artifact file. A task-current authenticated `/source` endpoint returns this
snapshot for the trusted editor; wrong tokens and stale artifact IDs fail
closed. A separate bounded history projection now derives the latest 64
accepted revisions from the Rust JSONL journal. Historical source is readable
only through an authenticated session and a still-current Artifact fence, so an
old Workbench URL cannot continue traversing revisions after the task advances.
Pre-source artifacts remain previewable during migration but cannot claim
editable-source availability.

The private Artifact store now separates the compiler candidate contract from
its durable format. New files use storage schema version 2: a bounded envelope
contains the still-versioned candidate plus a SHA-256 identity over the source
revision, entrypoint, and complete ordered virtual source tree. On first read,
Rust validates an older raw version 1 candidate against the accepted journal
metadata, writes the version 2 envelope through an fsynced atomic replacement,
and preserves source-less legacy Artifacts as preview-only records. Source-tree
substitution, unknown future storage schemas, symlink targets, oversized files,
and journal metadata mismatches fail closed. This migration changes neither the
Agent compiler input schema nor the accepted journal event.

The trusted Workbench now keeps that complete fixed-path source tree as one
draft. A horizontally responsive file strip selects each source without
discarding edits in other files; dirty state is tracked per path, Deno LSP is
rebound to the selected document, and every live `esbuild-wasm` compile receives
the complete snapshot plus the Rust-selected entrypoint. Artifact publish sends
the complete file set and rejects local attempts to add or drop paths. Runtime
source-map failures select the owning file when it is present. Workspace apply
maps an explicit bounded subset of Artifact source paths to unique
workspace-relative targets rather than assuming `/App.tsx` or writing the
whole Artifact implicitly. Rust returns immutable digest-bound line hunks for
that mapping, and the Workbench submits only selected hunk IDs for one separately
approved workspace transaction.

The Time Travel surface reads those durable accepted revisions newest-first.
Loading an older source creates an ordinary local multi-file draft, switches to
Diff, and recompiles only the isolated local preview; it does not re-run the
operation, Agent, MCP tool, shell command, or workspace write that produced the
revision. Restart tests prove the same history and historical source can be
recovered from the journal and private Artifact store.

This closes the accepted-artifact, last-known-good delivery, initial
runtime-error mapping, source-recovery, fixed-file-tree editor navigation,
accepted-revision replay, workspace hunk-selection, and hostile-artifact
isolation slices.

## Isolation and visual-quality reconciliation (2026-07-25)

The accepted preview now has an explicit surface lease in addition to its
opaque sandbox and channel token. Every host/view message carries the surface,
renderer generation, random lease token, Artifact identity, and source
revision. The host rejects expired generations, wrong tokens, cross-surface or
cross-Artifact events, and stale revisions; the iframe accepts control only
from its parent and cannot use its bootstrap lease after an Artifact is
mounted. The real browser gate replays that expired bootstrap envelope and
observes no renderer response.

Logical resources are bounded independently of the WebView implementation:
source is limited to 1,000 files and 1 MiB, accepted render bytes and source
maps have fixed caps, control messages are limited to 64 KiB, runtime trace and
error payloads have tighter caps, scheduling retains only the newest waiting
compile, and the active task owns at most one mounted isolated Artifact
surface. The fixed visual-quality matrix measures eleven narrow, tablet,
desktop, light, dark, reduced-motion, focus, CJK content-stress, and declared
state scenarios before Rust records the review result. Keyboard semantics,
focus visibility, source-mapped recovery, hostile network/native/clipboard/
popup attempts, and narrow layouts run against the built product. Platform
process memory and CPU pressure remain supervisor/host responsibilities under
ADR 0003 and ADR 0014; they are deliberately not authority granted to an
Artifact manifest.

## Validation gates

- Attempt native API, network, popup, clipboard, cross-origin, and oversized
  message access from a hostile artifact and prove denial.
- Rebuild an artifact from its source and lock revision and verify all declared
  deterministic output digests.
- Verify a changed source, action input, target, or artifact revision invalidates
  approval and stale compiler results.
- Force compilation and runtime failures and prove last-known-good rendering,
  source-mapped diagnostics, and recovery.
- Accessibility, keyboard, IME, CJK, and screen-reader tests apply to both the
  trusted registry and sandbox focus boundary.
