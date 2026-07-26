# ADR 0019: Distribute Web Renderer Kit as presentation-only artifacts

- Status: accepted
- Date: 2026-07-25
- Depends on: [ADR 0002](0002-runtime-authority-boundaries.md),
  [ADR 0004](0004-versioned-agentic-ui-artifacts.md), and
  [ADR 0010](0010-deno-first-static-workbench-build.md)
- Related to: [ADR 0013](0013-native-sdk-default-product-shell.md)

## Context

Hyper Term packages `terminal/` and `workbench/` as a separately verifiable Web
Renderer Kit. The package has its own manifest and a standalone Workbench demo,
so it is an architectural distribution surface even though Native SDK has no
Web target.

## Decision

The Web Renderer Kit is presentation code, never an authority host.

- `terminal/` requires the Rust terminal gateway. Its token, PTY, input lease,
  replay, and process lifecycle remain Rust-owned.
- `workbench/` may open as a standalone demo, but that mode uses an inert demo
  broker. It cannot write a workspace, launch a command, decide a permission,
  or prove that an installed desktop integration works.
- Authoritative operations always require the Rust daemon and an authenticated,
  revision-bound route. No packaged JavaScript API is a generic shell,
  filesystem, MCP, or desktop bridge.
- Generated artifacts remain inside the bridge-free isolated preview contract
  from ADR 0004. Terminal output and artifact messages are untrusted data.
- The package manifest states `native_sdk_web_target=false`,
  `terminal_requires_gateway=true`,
  `authoritative_operations_require_rust=true`, and
  `workbench_standalone_demo=true`. Consumers must fail verification if those
  values drift.

## Distribution and validation

`deno task package:web` assembles the kit only from verified terminal and
Workbench builds. `deno task verify:web` checks the package manifest and file
inventory. `deno task verify:web-browser` proves the browser-visible terminal
and standalone-demo behavior; it is not evidence of native host pixels or Rust
authority. Release artifacts may distribute the kit independently only with
the same manifest and verification report.

## Consequences

The kit can be hosted for demos, embedding, and renderer QA without creating a
second execution authority. A future hosted service that performs real
operations must define authentication, tenant isolation, durable state, and
permission evidence in a separate ADR.
