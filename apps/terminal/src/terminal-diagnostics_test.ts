import { assertEquals } from "@std/assert";
import { TerminalDiagnostics } from "./terminal-diagnostics.ts";

Deno.test("terminal diagnostics expose counters without terminal content", () => {
  const diagnostics = new TerminalDiagnostics();
  diagnostics.recordResize();
  diagnostics.recordRender();
  diagnostics.recordRender();
  diagnostics.recordOutput(1_024, 7n, 42.5, 1_024);
  diagnostics.recordOutput(-1, 8n, 43.5);
  diagnostics.recordParsedOutput(1_024, 7n, 44.5, 0);
  diagnostics.recordOutputBackpressure();

  assertEquals(diagnostics.snapshot(), {
    outputBytes: 1_024,
    outputFrames: 2,
    renderEvents: 2,
    resizeEvents: 1,
    lastSequence: 8,
    lastOutputAt: 43.5,
    parsedOutputBytes: 1_024,
    parsedOutputFrames: 1,
    lastParsedSequence: 7,
    lastParsedAt: 44.5,
    queuedOutputBytes: 0,
    maxQueuedOutputBytes: 1_024,
    outputBackpressureEvents: 1,
  });
  assertEquals("content" in diagnostics.snapshot(), false);
});

Deno.test("terminal diagnostics fail closed on unsafe sequence numbers", () => {
  const diagnostics = new TerminalDiagnostics();
  diagnostics.recordOutput(1, BigInt(Number.MAX_SAFE_INTEGER) + 1n, 1);
  assertEquals(diagnostics.snapshot().lastSequence, 0);
});
