#!/usr/bin/env bash
set -euo pipefail

hyper_repo_root=$(cd "$(dirname "$0")/.." && pwd)
hyper_output=${1:-"$hyper_repo_root/dist/macos/Hyper Term.app"}
if [[ "$hyper_output" != /* ]]; then
  hyper_output="$PWD/$hyper_output"
fi

if [[ $(uname -s) != Darwin ]]; then
  echo "macOS application packaging requires a macOS host" >&2
  exit 1
fi
if [[ -e "$hyper_output" ]]; then
  echo "output already exists; move or remove it first: $hyper_output" >&2
  exit 1
fi
for hyper_command in cargo native codesign plutil; do
  if ! command -v "$hyper_command" >/dev/null 2>&1; then
    echo "required command is unavailable: $hyper_command" >&2
    exit 1
  fi
done

if [[ -n ${HYPER_TERM_DENO:-} ]]; then
  hyper_deno=$HYPER_TERM_DENO
elif [[ -x "$hyper_repo_root/.tools/deno/2.9.3/deno" ]]; then
  hyper_deno="$hyper_repo_root/.tools/deno/2.9.3/deno"
else
  hyper_deno=$(command -v deno || true)
fi
if [[ -z "$hyper_deno" || ! -x "$hyper_deno" ]]; then
  echo "Deno 2.9.3 is required; set HYPER_TERM_DENO to its executable" >&2
  exit 1
fi
if [[ $("$hyper_deno" --version | head -n 1) != "deno 2.9.3"* ]]; then
  echo "Hyper Term packaging requires the pinned Deno 2.9.3 runtime" >&2
  exit 1
fi

hyper_staging_root=$(mktemp -d)
trap 'rm -rf "$hyper_staging_root"' EXIT
hyper_staging_app="$hyper_staging_root/Hyper Term.app"

cd "$hyper_repo_root"
hyper_source_commit=${HYPER_TERM_SOURCE_COMMIT:-}
if [[ -z "$hyper_source_commit" ]]; then
  hyper_source_commit=$(git rev-parse HEAD)
fi
"$hyper_deno" task check
"$hyper_deno" task test
"$hyper_deno" task build:terminal
"$hyper_deno" task build:workbench
"$hyper_deno" task build:runtime
"$hyper_deno" task sbom
HYPER_TERM_SOURCE_COMMIT="$hyper_source_commit" cargo build \
  --locked \
  --release \
  --package hyper-term-daemon \
  --bin hyper-term-desktop \
  --bin hyper-term-mcp

cd "$hyper_repo_root/apps/desktop"
native check --strict
native test
native build --release=fast -Dtrace=off
native package \
  --target macos \
  --output "$hyper_staging_app" \
  --binary zig-out/bin/hyper-term \
  --assets assets \
  --web-engine system \
  --web-layer include \
  --signing none

"$hyper_repo_root/scripts/assemble_macos_app.sh" \
  "$hyper_staging_app" \
  "$hyper_repo_root/target/release/hyper-term-desktop" \
  "$hyper_repo_root/target/release/hyper-term-mcp" \
  "$hyper_repo_root/dist/terminal" \
  "$hyper_repo_root/dist/workbench" \
  "$hyper_deno" \
  "$hyper_repo_root/dist/runtime" \
  "$hyper_repo_root/dist/sbom/hyper-term.cdx.json"

"$hyper_staging_app/Contents/MacOS/hyper-term" --help \
  | grep -F -- "--lima-image-sha256" >/dev/null

codesign --force --sign - "$hyper_staging_app/Contents/MacOS/hyper-term-ui"
codesign --force --sign - "$hyper_staging_app/Contents/MacOS/hyper-term-mcp"
codesign --force --sign - "$hyper_staging_app/Contents/MacOS/hyper-term"
codesign \
  --force \
  --options runtime \
  --entitlements "$hyper_repo_root/runtime/deno.entitlements.plist" \
  --sign - \
  "$hyper_staging_app/Contents/Resources/runtime/deno"
codesign --force --sign - "$hyper_staging_app"
codesign --verify --deep --strict "$hyper_staging_app"
"$hyper_staging_app/Contents/MacOS/hyper-term" --verify-bundle \
  | grep -F "Hyper Term bundle verified:" >/dev/null

hyper_bundle_executable=$(plutil -extract CFBundleExecutable raw -o - \
  "$hyper_staging_app/Contents/Info.plist")
if [[ $hyper_bundle_executable != hyper-term ]]; then
  echo "unexpected CFBundleExecutable: $hyper_bundle_executable" >&2
  exit 1
fi
if [[ ! -x "$hyper_staging_app/Contents/MacOS/hyper-term-ui" ]]; then
  echo "packaged Native renderer is unavailable" >&2
  exit 1
fi
if [[ ! -x "$hyper_staging_app/Contents/MacOS/hyper-term-mcp" ]]; then
  echo "packaged MCP connector is unavailable" >&2
  exit 1
fi
if [[ ! -f "$hyper_staging_app/Contents/Resources/terminal/index.html" ]]; then
  echo "packaged terminal renderer is unavailable" >&2
  exit 1
fi
if [[ ! -f "$hyper_staging_app/Contents/Resources/workbench/index.html" \
  || ! -f "$hyper_staging_app/Contents/Resources/workbench/esbuild.wasm" ]]; then
  echo "packaged trusted artifact Workbench is unavailable" >&2
  exit 1
fi
if [[ ! -x "$hyper_staging_app/Contents/Resources/runtime/deno" \
  || ! -f "$hyper_staging_app/Contents/Resources/runtime/genui-compiler.js" \
  || ! -f "$hyper_staging_app/Contents/Resources/runtime/esbuild.wasm" \
  || ! -f "$hyper_staging_app/Contents/Resources/runtime/genui/preview.html" \
  || ! -f "$hyper_staging_app/Contents/Resources/runtime/acp/manifest.json" \
  || ! -f "$hyper_staging_app/Contents/Resources/runtime/acp/node_modules/@agentclientprotocol/codex-acp/dist/index.js" \
  || ! -f "$hyper_staging_app/Contents/Resources/runtime/acp/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js" ]]; then
  echo "packaged brokered GenUI/ACP runtime is unavailable" >&2
  exit 1
fi
if [[ ! -f "$hyper_staging_app/Contents/Resources/SBOM.cdx.json" ]]; then
  echo "packaged dependency SBOM is unavailable" >&2
  exit 1
fi

mkdir -p "$(dirname "$hyper_output")"
mv "$hyper_staging_app" "$hyper_output"
echo "$hyper_output"
