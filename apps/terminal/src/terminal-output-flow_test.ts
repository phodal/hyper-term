import { assertEquals, assertThrows } from "@std/assert";
import {
  MAX_TERMINAL_RENDERER_QUEUE_BYTES,
  TerminalOutputFlow,
} from "./terminal-output-flow.ts";

Deno.test("terminal output flow bounds xterm parser backlog", () => {
  const flow = new TerminalOutputFlow(8);
  assertEquals(flow.enqueue(5), true);
  assertEquals(flow.queuedBytes, 5);
  assertEquals(flow.enqueue(4), false);
  assertEquals(flow.backpressured, true);
  assertEquals(flow.enqueue(1), false);

  flow.complete(5);
  assertEquals(flow.queuedBytes, 0);
  assertEquals(flow.backpressured, false);
  assertEquals(flow.enqueue(8), true);
});

Deno.test("terminal output flow rejects invalid accounting", () => {
  assertEquals(MAX_TERMINAL_RENDERER_QUEUE_BYTES, 512 * 1024);
  assertThrows(() => new TerminalOutputFlow(0), Error, "positive");
  const flow = new TerminalOutputFlow(8);
  assertThrows(() => flow.complete(1), Error, "exceeds");
});
