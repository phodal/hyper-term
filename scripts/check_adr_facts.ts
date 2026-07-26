const ADR_CHECKER_VERSION = "1";

export function extractRustUnsignedConst(source: string, name: string): string {
  const match = source.match(
    new RegExp(
      `pub\\s+const\\s+${name}\\s*:\\s*u(?:16|32|64|size)\\s*=\\s*(\\d+)\\s*;`,
    ),
  );
  if (!match) throw new Error(`cannot find Rust constant ${name}`);
  return match[1];
}

export function extractRustStringConst(source: string, name: string): string {
  const match = source.match(
    new RegExp(`pub\\s+const\\s+${name}\\s*:\\s*&str\\s*=\\s*"([^"]+)"\\s*;`),
  );
  if (!match) throw new Error(`cannot find Rust string constant ${name}`);
  return match[1];
}

export function extractTypeScriptNumberConst(
  source: string,
  name: string,
): string {
  const match = source.match(
    new RegExp(`export\\s+const\\s+${name}\\s*=\\s*(\\d+)\\s*;`),
  );
  if (!match) throw new Error(`cannot find TypeScript constant ${name}`);
  return match[1];
}

export function extractRustSnakeCaseEnum(
  source: string,
  name: string,
): string[] {
  const body = source.match(
    new RegExp(`pub\\s+enum\\s+${name}\\s*\\{([\\s\\S]*?)\\n\\}`, "m"),
  )?.[1];
  if (!body) throw new Error(`cannot find Rust enum ${name}`);
  return Array.from(
    body.matchAll(/^\s*([A-Z][A-Za-z0-9]*),?\s*$/gm),
    (match) => match[1].replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase(),
  );
}

export function extractTypeScriptStringUnion(
  source: string,
  name: string,
): string[] {
  const body = source.match(
    new RegExp(`export\\s+type\\s+${name}\\s*=([\\s\\S]*?);`, "m"),
  )?.[1];
  if (!body) throw new Error(`cannot find TypeScript union ${name}`);
  return Array.from(body.matchAll(/\|\s*"([^"]+)"/g), (match) => match[1]);
}

export function extractFactMarkers(
  source: string,
): Array<{ key: string; value: string }> {
  return Array.from(
    source.matchAll(/<!--\s*adr-fact:\s*([a-z0-9_]+)=([^\s]+)\s*-->/g),
    (match) => ({ key: match[1], value: match[2] }),
  );
}

function extractZigVersion(source: string): string {
  const match = source.match(/\.minimum_zig_version\s*=\s*"([^"]+)"/);
  if (!match) throw new Error("cannot find minimum Zig version");
  return match[1];
}

function componentVersion(
  policy: { declaredComponents?: Array<{ name?: string; version?: string }> },
  name: string,
): string {
  const version = policy.declaredComponents?.find((entry) =>
    entry.name === name
  )
    ?.version;
  if (!version) throw new Error(`cannot find declared component ${name}`);
  return version;
}

export async function checkAdrFacts(root = "."): Promise<void> {
  const protocol = await Deno.readTextFile(
    `${root}/crates/hyper-term-protocol/src/lib.rs`,
  );
  const artifactProtocol = await Deno.readTextFile(
    `${root}/crates/hyper-term-protocol/src/artifact.rs`,
  );
  const blockProtocol = await Deno.readTextFile(
    `${root}/crates/hyper-term-protocol/src/block.rs`,
  );
  const workbenchProtocol = await Deno.readTextFile(
    `${root}/apps/workbench/src/protocol.ts`,
  );
  const denoManifest = JSON.parse(
    await Deno.readTextFile(`${root}/runtime/deno-manifest.json`),
  ) as { version?: string };
  const policy = JSON.parse(
    await Deno.readTextFile(`${root}/THIRD_PARTY_POLICY.json`),
  ) as {
    formatVersion?: number;
    declaredComponents?: Array<{ name?: string; version?: string }>;
  };
  const zigBuild = await Deno.readTextFile(
    `${root}/apps/desktop/.native/build/build.zig.zon`,
  );
  const expected = new Map<string, string>([
    [
      "protocol_version",
      extractRustUnsignedConst(protocol, "PROTOCOL_VERSION"),
    ],
    [
      "block_schema_version",
      extractRustUnsignedConst(protocol, "BLOCK_SCHEMA_VERSION"),
    ],
    ["deno_version", denoManifest.version ?? ""],
    ["native_sdk_version", componentVersion(policy, "native-sdk")],
    ["zig_version", extractZigVersion(zigBuild)],
    ["provenance_policy_version", String(policy.formatVersion ?? "")],
    [
      "visual_quality_checker_version",
      extractRustStringConst(
        artifactProtocol,
        "GENUI_VISUAL_QUALITY_CHECKER_VERSION",
      ),
    ],
    ["adr_checker_version", ADR_CHECKER_VERSION],
  ]);
  const rustBlockSchemaVersion = expected.get("block_schema_version")!;
  const workbenchBlockSchemaVersion = extractTypeScriptNumberConst(
    workbenchProtocol,
    "BLOCK_SCHEMA_VERSION",
  );
  if (workbenchBlockSchemaVersion !== rustBlockSchemaVersion) {
    throw new Error(
      `Workbench BLOCK_SCHEMA_VERSION=${workbenchBlockSchemaVersion}, Rust says ${rustBlockSchemaVersion}`,
    );
  }
  const rustBlockKinds = extractRustSnakeCaseEnum(blockProtocol, "BlockKind");
  const workbenchBlockKinds = extractTypeScriptStringUnion(
    workbenchProtocol,
    "BlockKind",
  );
  if (rustBlockKinds.join(",") !== workbenchBlockKinds.join(",")) {
    throw new Error(
      `Workbench BlockKind=${workbenchBlockKinds.join(",")}, Rust says ${
        rustBlockKinds.join(",")
      }`,
    );
  }
  const observed = new Map<string, { value: string; file: string }>();
  const architecture = `${root}/docs/architecture`;
  for await (const entry of Deno.readDir(architecture)) {
    if (!entry.isFile || !entry.name.endsWith(".md")) continue;
    const path = `${architecture}/${entry.name}`;
    const source = await Deno.readTextFile(path);
    for (const marker of extractFactMarkers(source)) {
      if (!expected.has(marker.key)) {
        throw new Error(`unknown ADR fact ${marker.key} in ${entry.name}`);
      }
      if (observed.has(marker.key)) {
        throw new Error(`duplicate ADR fact ${marker.key} in ${entry.name}`);
      }
      observed.set(marker.key, { value: marker.value, file: entry.name });
    }
  }
  const failures: string[] = [];
  for (const [key, value] of expected) {
    const marker = observed.get(key);
    if (!marker) {
      failures.push(`missing marker ${key}=${value}`);
    } else if (marker.value !== value) {
      failures.push(
        `${marker.file}: ${key}=${marker.value}, source says ${value}`,
      );
    }
  }
  if (failures.length > 0) {
    throw new Error(`ADR fact drift:\n${failures.join("\n")}`);
  }
  console.log(`ADR facts verified (${expected.size} maintained facts)`);
}

if (import.meta.main) await checkAdrFacts(Deno.args[0] ?? ".");
