import { dirname, join, relative } from "@std/path";

export interface ComponentRecord {
  ecosystem: string;
  name: string;
  version: string;
  license: string;
  source: string;
  scopes: string[];
  integrity?: string;
}

interface LicenseOverride {
  observed: string;
  licenseRef: string;
  evidence: string;
  source: string;
}

interface DeclaredComponent {
  ecosystem: string;
  name: string;
  version: string;
  license: string;
  source: string;
  scope: string;
}

interface PinAssertion {
  path: string;
  contains: string[];
}

export interface ProvenancePolicy {
  formatVersion: number;
  project: {
    name: string;
    version: string;
    license: string;
  };
  allowedLicenseExpressions: string[];
  licenseNormalizations: Record<string, string>;
  forbiddenSourceFragments: string[];
  licenseOverrides: Record<string, LicenseOverride>;
  jsrPackages: Record<string, { license: string; source: string }>;
  denoRoots: string[];
  pinAssertions: PinAssertion[];
  declaredComponents: DeclaredComponent[];
}

interface CargoPackage {
  id: string;
  name: string;
  version: string;
  license: string | null;
  source: string | null;
  manifest_path: string;
  repository: string | null;
}

interface CargoMetadata {
  packages: CargoPackage[];
  workspace_members: string[];
}

interface DenoInfoPackage {
  name: string;
  version: string;
  localPath: string;
  registryUrl: string;
}

interface DenoInfo {
  npmPackages: Record<string, DenoInfoPackage>;
  packages: Record<string, string>;
}

interface PackageJson {
  name?: unknown;
  version?: unknown;
  license?: unknown;
  licenses?: unknown;
  homepage?: unknown;
  repository?: unknown;
}

interface DependencyLock {
  npm?: Record<string, { integrity?: string }>;
  jsr?: Record<string, { integrity?: string }>;
}

interface CapabilityCrate {
  license?: unknown;
  upstreamSpecifications?: unknown;
  dependencies?: unknown;
  implementationProvenance?: unknown;
}

interface CapabilityProvenance {
  formatVersion: number;
  workspaceCrates: Record<string, CapabilityCrate>;
}

function componentKey(component: ComponentRecord): string {
  return `${component.ecosystem}:${component.name}@${component.version}`;
}

function packageVersionKey(name: string, version: string): string {
  return `${name}@${version}`;
}

function sortedUnique(values: Iterable<string>): string[] {
  return [...new Set(values)].sort();
}

function packageSource(packageJson: PackageJson, fallback: string): string {
  if (typeof packageJson.repository === "string") {
    return packageJson.repository;
  }
  if (
    packageJson.repository && typeof packageJson.repository === "object" &&
    "url" in packageJson.repository &&
    typeof packageJson.repository.url === "string"
  ) {
    return packageJson.repository.url;
  }
  if (typeof packageJson.homepage === "string") return packageJson.homepage;
  return fallback;
}

async function packageLicense(
  packageJson: PackageJson,
  packageDirectory: string,
): Promise<string> {
  if (typeof packageJson.license === "string") return packageJson.license;
  if (typeof packageJson.licenses === "string") return packageJson.licenses;
  if (Array.isArray(packageJson.licenses)) {
    const expressions = packageJson.licenses.flatMap((item) => {
      if (typeof item === "string") return [item];
      if (
        item && typeof item === "object" && "type" in item &&
        typeof item.type === "string"
      ) return [item.type];
      return [];
    });
    if (expressions.length > 0) return sortedUnique(expressions).join(" AND ");
  }
  for (const name of ["LICENSE", "LICENSE.md", "LICENSE.txt"]) {
    try {
      const source = await Deno.readTextFile(join(packageDirectory, name));
      if (/Apache License\s+Version 2\.0/i.test(source)) return "Apache-2.0";
      if (
        /Permission is hereby granted, free of charge/i.test(source) &&
        /THE SOFTWARE IS PROVIDED [“\"]AS IS[”\"]/i.test(source)
      ) return "MIT";
    } catch (error) {
      if (!(error instanceof Deno.errors.NotFound)) throw error;
    }
  }
  return "<missing>";
}

function parseCanonicalPackage(
  value: string,
): { name: string; version: string } {
  const separator = value.lastIndexOf("@");
  if (separator <= 0 || separator === value.length - 1) {
    throw new Error(`invalid canonical package identifier: ${value}`);
  }
  return {
    name: value.slice(0, separator),
    version: value.slice(separator + 1),
  };
}

function lockIntegrity(
  entries: Record<string, { integrity?: string }> | undefined,
  name: string,
  version: string,
): string | undefined {
  const prefix = packageVersionKey(name, version);
  if (!entries) return undefined;
  for (const [key, value] of Object.entries(entries)) {
    if (key === prefix || key.startsWith(`${prefix}_`)) return value.integrity;
  }
  return undefined;
}

async function readJson<T>(path: string): Promise<T> {
  return JSON.parse(await Deno.readTextFile(path)) as T;
}

async function commandJson<T>(
  command: string,
  args: string[],
  cwd: string,
): Promise<T> {
  const output = await new Deno.Command(command, {
    args,
    cwd,
    stdout: "piped",
    stderr: "piped",
  }).output();
  if (!output.success) {
    const stderr = new TextDecoder().decode(output.stderr).trim();
    throw new Error(`${command} ${args.join(" ")} failed: ${stderr}`);
  }
  return JSON.parse(new TextDecoder().decode(output.stdout)) as T;
}

async function collectCargoComponents(root: string): Promise<{
  components: ComponentRecord[];
  metadata: CargoMetadata;
}> {
  const metadata = await commandJson<CargoMetadata>(
    "cargo",
    ["metadata", "--format-version", "1", "--locked"],
    root,
  );
  const workspaceMembers = new Set(metadata.workspace_members);
  const components = metadata.packages.map((item) => ({
    ecosystem: "cargo",
    name: item.name,
    version: item.version,
    license: item.license ?? "<missing>",
    source: item.repository ?? item.source ??
      (workspaceMembers.has(item.id)
        ? "https://github.com/phodal/hyper-term"
        : `file://${item.manifest_path}`),
    scopes: [workspaceMembers.has(item.id) ? "workspace" : "cargo-lock"],
  }));
  return { components, metadata };
}

async function collectDenoComponents(
  root: string,
  policy: ProvenancePolicy,
  lock: DependencyLock,
): Promise<ComponentRecord[]> {
  const npmPackages = new Map<string, DenoInfoPackage>();
  const jsrPackages = new Set<string>();
  for (const entrypoint of policy.denoRoots) {
    const info = await commandJson<DenoInfo>(
      Deno.execPath(),
      ["info", "--json", entrypoint],
      root,
    );
    for (const item of Object.values(info.npmPackages ?? {})) {
      npmPackages.set(packageVersionKey(item.name, item.version), item);
    }
    for (const canonical of Object.values(info.packages ?? {})) {
      jsrPackages.add(canonical);
    }
  }

  const components: ComponentRecord[] = [];
  for (const item of npmPackages.values()) {
    const packageJson = await readJson<PackageJson>(
      join(item.localPath, "package.json"),
    );
    components.push({
      ecosystem: "npm",
      name: item.name,
      version: item.version,
      license: await packageLicense(packageJson, item.localPath),
      source: packageSource(
        packageJson,
        `${item.registryUrl}${item.name}/${item.version}`,
      ),
      scopes: ["deno-runtime"],
      integrity: lockIntegrity(lock.npm, item.name, item.version),
    });
  }

  for (const canonical of jsrPackages) {
    const item = parseCanonicalPackage(canonical);
    const reviewed = policy.jsrPackages[canonical];
    components.push({
      ecosystem: "jsr",
      name: item.name,
      version: item.version,
      license: reviewed?.license ?? "<missing>",
      source: reviewed?.source ?? `https://jsr.io/${item.name}/${item.version}`,
      scopes: ["deno-runtime"],
      integrity: lock.jsr?.[canonical]?.integrity,
    });
  }
  return components;
}

async function collectPackageJsonPaths(root: string): Promise<string[]> {
  const paths: string[] = [];
  const visited = new Set<string>();

  async function visit(directory: string): Promise<void> {
    let realDirectory: string;
    try {
      realDirectory = await Deno.realPath(directory);
    } catch (error) {
      if (error instanceof Deno.errors.NotFound) return;
      throw error;
    }
    if (visited.has(realDirectory)) return;
    visited.add(realDirectory);

    const packagePath = join(realDirectory, "package.json");
    try {
      const stat = await Deno.stat(packagePath);
      if (stat.isFile) paths.push(packagePath);
    } catch (error) {
      if (!(error instanceof Deno.errors.NotFound)) throw error;
    }

    for await (const entry of Deno.readDir(realDirectory)) {
      if (entry.name === ".bin") continue;
      const path = join(realDirectory, entry.name);
      let stat: Deno.FileInfo;
      try {
        stat = await Deno.stat(path);
      } catch (error) {
        if (error instanceof Deno.errors.NotFound) continue;
        throw error;
      }
      if (stat.isDirectory) await visit(path);
    }
  }

  await visit(root);
  return sortedUnique(paths);
}

async function collectAcpComponents(
  nodeModules: string,
  lock: DependencyLock,
  scope: string,
  required: boolean,
): Promise<ComponentRecord[]> {
  try {
    if (!(await Deno.stat(nodeModules)).isDirectory) {
      throw new Error(`${nodeModules} is not a directory`);
    }
  } catch (error) {
    if (error instanceof Deno.errors.NotFound) {
      if (!required) return [];
      throw new Error(
        `${nodeModules} is absent; run \`deno task install:acp-runtime\` first`,
      );
    }
    throw error;
  }

  const components: ComponentRecord[] = [];
  for (const path of await collectPackageJsonPaths(nodeModules)) {
    const packageJson = await readJson<PackageJson>(path);
    if (
      typeof packageJson.name !== "string" ||
      typeof packageJson.version !== "string"
    ) continue;
    components.push({
      ecosystem: "npm",
      name: packageJson.name,
      version: packageJson.version,
      license: await packageLicense(packageJson, dirname(path)),
      source: packageSource(
        packageJson,
        `https://registry.npmjs.org/${packageJson.name}/${packageJson.version}`,
      ),
      scopes: [scope],
      integrity: lockIntegrity(
        lock.npm,
        packageJson.name,
        packageJson.version,
      ),
    });
  }
  return components;
}

function mergeComponents(components: ComponentRecord[]): ComponentRecord[] {
  const merged = new Map<string, ComponentRecord>();
  for (const component of components) {
    const key = componentKey(component);
    const existing = merged.get(key);
    if (!existing) {
      merged.set(key, { ...component, scopes: sortedUnique(component.scopes) });
      continue;
    }
    if (existing.license !== component.license) {
      throw new Error(
        `${key} has conflicting license declarations: ` +
          `${existing.license} vs ${component.license}`,
      );
    }
    existing.scopes = sortedUnique([...existing.scopes, ...component.scopes]);
    if (!existing.integrity) existing.integrity = component.integrity;
  }
  return [...merged.values()].sort((left, right) =>
    componentKey(left).localeCompare(componentKey(right))
  );
}

export function effectiveLicense(
  component: ComponentRecord,
  policy: ProvenancePolicy,
): string | null {
  if (policy.allowedLicenseExpressions.includes(component.license)) {
    return policy.licenseNormalizations[component.license] ?? component.license;
  }
  const override = policy.licenseOverrides[componentKey(component)];
  if (override?.observed === component.license) return override.licenseRef;
  return null;
}

export function validateComponents(
  components: ComponentRecord[],
  policy: ProvenancePolicy,
): string[] {
  const violations: string[] = [];
  for (const component of components) {
    const key = componentKey(component);
    if (!effectiveLicense(component, policy)) {
      violations.push(`${key} has unreviewed license ${component.license}`);
    }
    const lowerSource = component.source.toLowerCase();
    for (const fragment of policy.forbiddenSourceFragments) {
      if (lowerSource.includes(fragment.toLowerCase())) {
        violations.push(`${key} uses forbidden source ${component.source}`);
      }
    }
  }
  return violations.sort();
}

async function validateOverrideEvidence(
  root: string,
  components: ComponentRecord[],
  policy: ProvenancePolicy,
): Promise<string[]> {
  const present = new Set(components.map(componentKey));
  const violations: string[] = [];
  for (const [key, override] of Object.entries(policy.licenseOverrides)) {
    if (!present.has(key)) continue;
    try {
      const stat = await Deno.stat(join(root, override.evidence));
      if (!stat.isFile) violations.push(`${key} evidence is not a file`);
    } catch (error) {
      if (error instanceof Deno.errors.NotFound) {
        violations.push(`${key} evidence is missing: ${override.evidence}`);
      } else {
        throw error;
      }
    }
  }
  return violations;
}

async function validateCapabilityProvenance(
  root: string,
  metadata: CargoMetadata,
): Promise<string[]> {
  const path = join(root, "docs/provenance/capability-crates.json");
  const provenance = await readJson<CapabilityProvenance>(path);
  const workspaceIds = new Set(metadata.workspace_members);
  const workspaceNames = metadata.packages
    .filter((item) => workspaceIds.has(item.id))
    .map((item) => item.name)
    .sort();
  const recordedNames = Object.keys(provenance.workspaceCrates).sort();
  const violations: string[] = [];
  if (workspaceNames.join("\n") !== recordedNames.join("\n")) {
    violations.push(
      "capability provenance crate set does not match the Cargo workspace: " +
        `expected ${workspaceNames.join(", ")}; recorded ${
          recordedNames.join(", ")
        }`,
    );
  }
  for (const name of workspaceNames) {
    const record = provenance.workspaceCrates[name];
    if (!record) continue;
    if (typeof record.license !== "string" || record.license.length === 0) {
      violations.push(`${name} does not record a license`);
    }
    if (
      !Array.isArray(record.upstreamSpecifications) ||
      record.upstreamSpecifications.length === 0 ||
      record.upstreamSpecifications.some((value) =>
        typeof value !== "string" || !value.startsWith("https://")
      )
    ) {
      violations.push(`${name} does not record upstream specifications`);
    }
    if (
      !Array.isArray(record.dependencies) || record.dependencies.length === 0
    ) {
      violations.push(`${name} does not record reviewed dependencies`);
    }
    if (
      typeof record.implementationProvenance !== "string" ||
      record.implementationProvenance.length < 20
    ) {
      violations.push(`${name} does not record implementation provenance`);
    }
  }
  return violations;
}

async function validatePinnedInputs(
  root: string,
  metadata: CargoMetadata,
  policy: ProvenancePolicy,
): Promise<string[]> {
  const violations: string[] = [];
  for (const assertion of policy.pinAssertions) {
    const source = await Deno.readTextFile(join(root, assertion.path));
    for (const fragment of assertion.contains) {
      if (!source.includes(fragment)) {
        violations.push(
          `${assertion.path} is missing provenance pin ${fragment}`,
        );
      }
    }
  }

  const workspaceIds = new Set(metadata.workspace_members);
  for (const item of metadata.packages) {
    if (workspaceIds.has(item.id) && item.version !== policy.project.version) {
      violations.push(
        `${item.name} version ${item.version} differs from policy project ` +
          policy.project.version,
      );
    }
  }
  const deno = policy.declaredComponents.find((item) =>
    item.ecosystem === "tool" && item.name === "deno"
  );
  if (!deno || deno.version !== Deno.version.deno) {
    violations.push(
      `running Deno ${Deno.version.deno} differs from the declared component ` +
        `${deno?.version ?? "<missing>"}`,
    );
  }
  return violations;
}

async function manifestPaths(root: string): Promise<string[]> {
  const paths = [
    "Cargo.toml",
    "deno.json",
    "runtime/acp/deno.json",
    "runtime/acp/deno.lock",
    "runtime/acp/package.json",
    "apps/desktop/app.zon",
  ];
  for await (const entry of Deno.readDir(join(root, "crates"))) {
    if (entry.isDirectory) paths.push(`crates/${entry.name}/Cargo.toml`);
  }
  return paths.sort();
}

async function validateManifestSources(
  root: string,
  policy: ProvenancePolicy,
): Promise<string[]> {
  const violations: string[] = [];
  for (const repositoryPath of await manifestPaths(root)) {
    const source = (await Deno.readTextFile(join(root, repositoryPath)))
      .toLowerCase();
    for (const fragment of policy.forbiddenSourceFragments) {
      if (source.includes(fragment.toLowerCase())) {
        violations.push(
          `${repositoryPath} contains forbidden source reference ${fragment}`,
        );
      }
    }
  }
  return violations;
}

function declaredComponents(policy: ProvenancePolicy): ComponentRecord[] {
  return policy.declaredComponents.map((item) => ({
    ecosystem: item.ecosystem,
    name: item.name,
    version: item.version,
    license: item.license,
    source: item.source,
    scopes: [item.scope],
  }));
}

function npmPurl(name: string, version: string): string {
  if (name.startsWith("@")) {
    const slash = name.indexOf("/");
    const scope = encodeURIComponent(name.slice(0, slash));
    return `pkg:npm/${scope}/${name.slice(slash + 1)}@${version}`;
  }
  return `pkg:npm/${name}@${version}`;
}

function componentPurl(component: ComponentRecord): string {
  if (component.ecosystem === "cargo") {
    return `pkg:cargo/${component.name}@${component.version}`;
  }
  if (component.ecosystem === "npm") {
    return npmPurl(component.name, component.version);
  }
  return `pkg:generic/${encodeURIComponent(component.ecosystem)}/` +
    `${encodeURIComponent(component.name)}@${component.version}`;
}

export function buildCycloneDx(
  components: ComponentRecord[],
  policy: ProvenancePolicy,
): Record<string, unknown> {
  return {
    $schema: "https://cyclonedx.org/schema/bom-1.6.schema.json",
    bomFormat: "CycloneDX",
    specVersion: "1.6",
    version: 1,
    metadata: {
      component: {
        type: "application",
        name: policy.project.name,
        version: policy.project.version,
        licenses: [{ expression: policy.project.license }],
      },
      properties: [
        {
          name: "hyper-term:policy-format",
          value: String(policy.formatVersion),
        },
        {
          name: "hyper-term:inventory-kind",
          value: "resolved-source-and-bundled-runtime",
        },
      ],
    },
    components: components.map((component) => {
      const license = effectiveLicense(component, policy) ?? component.license;
      const override = policy.licenseOverrides[componentKey(component)];
      const externalReferences = [
        { type: "distribution", url: component.source },
      ];
      if (override) {
        externalReferences.push({ type: "license", url: override.source });
      }
      const result: Record<string, unknown> = {
        type: component.scopes.includes("workspace")
          ? "application"
          : "library",
        "bom-ref": componentPurl(component),
        name: component.name,
        version: component.version,
        purl: componentPurl(component),
        licenses: [{ expression: license }],
        externalReferences,
        properties: [
          { name: "hyper-term:ecosystem", value: component.ecosystem },
          { name: "hyper-term:scopes", value: component.scopes.join(",") },
          { name: "hyper-term:observed-license", value: component.license },
        ],
      };
      if (component.integrity) {
        result.properties = [
          ...(result.properties as Array<Record<string, string>>),
          { name: "hyper-term:lock-integrity", value: component.integrity },
        ];
      }
      return result;
    }),
  };
}

function parseOutputPath(args: string[]): string {
  const index = args.indexOf("--output");
  if (index === -1 || !args[index + 1]) {
    throw new Error("usage: check_third_party_provenance.ts --output <path>");
  }
  if (args.length !== 2) {
    throw new Error(`unexpected arguments: ${args.join(" ")}`);
  }
  return args[index + 1];
}

async function main(): Promise<void> {
  const root = Deno.cwd();
  const outputPath = parseOutputPath(Deno.args);
  const policy = await readJson<ProvenancePolicy>(
    join(root, "THIRD_PARTY_POLICY.json"),
  );
  if (policy.formatVersion !== 1) {
    throw new Error(`unsupported provenance policy ${policy.formatVersion}`);
  }

  const rootLock = await readJson<DependencyLock>(join(root, "deno.lock"));
  const acpLock = await readJson<DependencyLock>(
    join(root, "runtime/acp/deno.lock"),
  );
  const cargo = await collectCargoComponents(root);
  const components = mergeComponents([
    ...cargo.components,
    ...await collectDenoComponents(root, policy, rootLock),
    ...await collectAcpComponents(
      join(root, "runtime/acp/node_modules"),
      acpLock,
      "acp-install",
      true,
    ),
    ...await collectAcpComponents(
      join(root, "dist/runtime/acp/node_modules"),
      acpLock,
      "bundled-acp-runtime",
      false,
    ),
    ...declaredComponents(policy),
  ]);

  const violations = [
    ...validateComponents(components, policy),
    ...await validateOverrideEvidence(root, components, policy),
    ...await validateCapabilityProvenance(root, cargo.metadata),
    ...await validatePinnedInputs(root, cargo.metadata, policy),
    ...await validateManifestSources(root, policy),
  ].sort();
  if (violations.length > 0) {
    console.error("Third-party provenance validation failed:");
    for (const violation of violations) console.error(`- ${violation}`);
    Deno.exit(1);
  }

  const absoluteOutput = join(root, outputPath);
  await Deno.mkdir(dirname(absoluteOutput), { recursive: true });
  await Deno.writeTextFile(
    absoluteOutput,
    `${JSON.stringify(buildCycloneDx(components, policy), null, 2)}\n`,
  );
  const counts = new Map<string, number>();
  for (const component of components) {
    counts.set(component.ecosystem, (counts.get(component.ecosystem) ?? 0) + 1);
  }
  const summary = [...counts.entries()]
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([ecosystem, count]) => `${ecosystem}=${count}`)
    .join(", ");
  console.log(
    `Third-party provenance passed: ${components.length} components ` +
      `(${summary}); SBOM ${relative(root, absoluteOutput)}.`,
  );
}

if (import.meta.main) await main();
