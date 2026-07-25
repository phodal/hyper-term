# Third-party notices

## OpenAI Codex macOS Seatbelt base policy

`crates/hyper-term-sandbox/src/seatbelt_base_policy.sbpl` and
`crates/hyper-term-sandbox/src/seatbelt_network_policy.sbpl` are derived from
the OpenAI Codex Seatbelt policies at `codex-rs/sandboxing/src`. The derived
base file removes Codex's broad process execution, temporary-directory write,
and network rules so Hyper Term can compile operation-bound executable and
filesystem rules. The network file contains only the platform services needed
alongside an exact Rust-owned loopback proxy port; it does not grant general
outbound, DNS, inbound, or Unix-socket access.

OpenAI Codex is licensed under the Apache License, Version 2.0. The repository
is available at <https://github.com/openai/codex>.

Copyright 2025 OpenAI

## Dependency inventory and non-SPDX terms

`THIRD_PARTY_POLICY.json` is the reviewed license and provenance policy for the
resolved Cargo, Deno, JSR, and packaged ACP dependency graphs. The generated
CycloneDX inventory is published as `hyper-term.cdx.json` and is also embedded
in the macOS application at `Contents/Resources/SBOM.cdx.json`.

The packaged `@anthropic-ai/claude-agent-sdk` packages do not declare an SPDX
open-source license. Their package metadata points to Anthropic's legal
agreements. Hyper Term therefore records the exact reviewed `0.3.207` packages
as `LicenseRef-Anthropic-Legal-Agreements`; changing that version or observed
license text fails the automated provenance gate and requires a fresh review.
