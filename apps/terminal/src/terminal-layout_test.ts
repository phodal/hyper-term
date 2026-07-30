import { assert, assertFalse } from "@std/assert";
import { terminalLayoutCanFit } from "./terminal-layout.ts";

Deno.test("background Terminal parking never resizes or reflows the PTY", () => {
  assertFalse(terminalLayoutCanFit(256, 256));
  assertFalse(terminalLayoutCanFit(32, 32));
  assertFalse(terminalLayoutCanFit(255, 600));
  assertFalse(terminalLayoutCanFit(900, 0));
});

Deno.test("a restored Terminal viewport resumes fitting", () => {
  assert(terminalLayoutCanFit(900, 600));
  assertFalse(terminalLayoutCanFit(Number.NaN, 600));
});
