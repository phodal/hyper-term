import { assertEquals } from "@std/assert";
import {
  buildCycloneDx,
  type ComponentRecord,
  effectiveLicense,
  type ProvenancePolicy,
  validateComponents,
} from "./check_third_party_provenance.ts";

function policy(): ProvenancePolicy {
  return {
    formatVersion: 1,
    project: { name: "fixture", version: "1.0.0", license: "Apache-2.0" },
    allowedLicenseExpressions: ["Apache-2.0", "MIT"],
    licenseNormalizations: {},
    forbiddenSourceFragments: ["github.com/warpdotdev/warp"],
    licenseOverrides: {
      "npm:commercial-sdk@1.0.0": {
        observed: "SEE LICENSE IN LICENSE.md",
        licenseRef: "LicenseRef-Commercial-Terms",
        evidence: "LICENSE.md",
        source: "https://example.com/terms",
      },
    },
    jsrPackages: {},
    denoRoots: [],
    pinAssertions: [],
    declaredComponents: [],
  };
}

function component(overrides: Partial<ComponentRecord> = {}): ComponentRecord {
  return {
    ecosystem: "cargo",
    name: "permissive",
    version: "1.0.0",
    license: "MIT",
    source: "registry+https://github.com/rust-lang/crates.io-index",
    scopes: ["cargo-lock"],
    ...overrides,
  };
}

Deno.test("exact license expressions pass the allowlist", () => {
  assertEquals(validateComponents([component()], policy()), []);
});

Deno.test("legacy Cargo license syntax is normalized only in the SBOM", () => {
  const reviewed = policy();
  reviewed.allowedLicenseExpressions.push("MIT/Apache-2.0");
  reviewed.licenseNormalizations["MIT/Apache-2.0"] = "MIT OR Apache-2.0";
  const item = component({ license: "MIT/Apache-2.0" });
  assertEquals(effectiveLicense(item, reviewed), "MIT OR Apache-2.0");
  assertEquals(validateComponents([item], reviewed), []);
});

Deno.test("version-scoped LicenseRef overrides preserve the observed license", () => {
  const item = component({
    ecosystem: "npm",
    name: "commercial-sdk",
    license: "SEE LICENSE IN LICENSE.md",
  });
  assertEquals(effectiveLicense(item, policy()), "LicenseRef-Commercial-Terms");
  assertEquals(validateComponents([item], policy()), []);
});

Deno.test("unreviewed licenses and Warp sources fail without being hidden", () => {
  const item = component({
    name: "copied-agent",
    license: "AGPL-3.0-only",
    source: "https://github.com/warpdotdev/warp",
  });
  assertEquals(validateComponents([item], policy()), [
    "cargo:copied-agent@1.0.0 has unreviewed license AGPL-3.0-only",
    "cargo:copied-agent@1.0.0 uses forbidden source https://github.com/warpdotdev/warp",
  ]);

  const bom = buildCycloneDx([item], policy());
  const components = bom.components as Array<{ name: string }>;
  assertEquals(components.map((entry) => entry.name), ["copied-agent"]);
});
