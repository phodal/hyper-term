import { assert, assertFalse } from "@std/assert";
import { isDevelopmentOnlyFile } from "./build_acp_runtime.ts";

Deno.test("type declarations never reach the packaged ACP runtime", () => {
  for (
    const name of [
      "index.d.ts",
      "sdk.d.mts",
      "messages.d.cts",
      "TYPES.D.TS",
    ]
  ) {
    assert(isDevelopmentOnlyFile(name), `${name} should be excluded`);
  }
});

Deno.test("executable adapter sources always ship", () => {
  for (
    const name of [
      "index.js",
      "index.mjs",
      "index.cjs",
      "types.ts",
      "schema.json",
      "package.json",
      "index.js.map",
      "esbuild.wasm",
    ]
  ) {
    assertFalse(isDevelopmentOnlyFile(name), `${name} should ship`);
  }
});

Deno.test("package prose is excluded but distribution notices are not", () => {
  assert(isDevelopmentOnlyFile("README.md"));
  assert(isDevelopmentOnlyFile("CHANGELOG.md"));
  assert(isDevelopmentOnlyFile("SECURITY.md"));
  for (
    const name of [
      "LICENSE.md",
      "license.md",
      "LICENCE.md",
      "NOTICE.md",
      "COPYING.md",
      "COPYRIGHT.md",
      "LICENSE",
      "LICENSE-MIT",
    ]
  ) {
    assertFalse(isDevelopmentOnlyFile(name), `${name} must ship`);
  }
});
