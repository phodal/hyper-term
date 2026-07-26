import { assertEquals } from "@std/assert";
import {
  extractFactMarkers,
  extractRustSnakeCaseEnum,
  extractRustStringConst,
  extractRustUnsignedConst,
  extractTypeScriptNumberConst,
  extractTypeScriptStringUnion,
} from "./check_adr_facts.ts";

Deno.test("ADR fact parser reads maintained constants and markers", () => {
  assertEquals(
    extractRustUnsignedConst(
      "pub const PROTOCOL_VERSION: u16 = 14;",
      "PROTOCOL_VERSION",
    ),
    "14",
  );
  assertEquals(
    extractRustStringConst(
      'pub const CHECKER_VERSION: &str = "objective-v5";',
      "CHECKER_VERSION",
    ),
    "objective-v5",
  );
  assertEquals(
    extractFactMarkers("<!-- adr-fact: protocol_version=14 -->"),
    [{ key: "protocol_version", value: "14" }],
  );
  assertEquals(
    extractTypeScriptNumberConst(
      "export const BLOCK_SCHEMA_VERSION = 3;",
      "BLOCK_SCHEMA_VERSION",
    ),
    "3",
  );
});

Deno.test("ADR fact parser compares the Rust and Workbench Block vocabulary", () => {
  assertEquals(
    extractRustSnakeCaseEnum(
      "pub enum BlockKind {\n    Task,\n    AgentToolCall,\n}\n",
      "BlockKind",
    ),
    ["task", "agent_tool_call"],
  );
  assertEquals(
    extractTypeScriptStringUnion(
      'export type BlockKind =\n  | "task"\n  | "agent_tool_call";',
      "BlockKind",
    ),
    ["task", "agent_tool_call"],
  );
});
