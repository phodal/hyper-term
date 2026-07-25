# Hyper Term SVG adapter

This package is the Hyper Term-specific adapter for the Native SDK's reusable
`canvas.SceneJsonDocument` and `canvas.writeSvg` exporters. The generic scene
schema, parser, renderer, and SVG implementation live in Native SDK; this
directory only projects deterministic Hyper Term fixtures through the real
application model and `.native` view.

The Hyper Term README renderer imports the real desktop `main.zig` and
`app.native`, builds the same widget tree used by the application, and then
passes its display list to this package:

```sh
deno task render:readme
```

The command derives `docs/assets/hyper-term-ui.svg` from the tracked
`snapshots/agent-acp-review/scene.json`. Snapshot fixtures are updated and
checked with:

```sh
deno task snapshot:update -- agent-acp-review
deno task snapshot:check
```

Each snapshot owns a canonical `scene.json`, a readable `semantics.txt`, a
manifest with SHA-256 digests, and a replayed `render.svg`. A reference PNG is
also rendered into `.zig-cache/native-snapshots/` for local visual inspection.
Run `zig build test` inside this directory to compile the application adapter.
