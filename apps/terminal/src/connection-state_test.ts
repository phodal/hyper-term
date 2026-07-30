import { assertEquals, assertThrows } from "@std/assert";
import {
  terminalAttachmentStorageKey,
  TerminalConnectionState,
  terminalInheritedSessionId,
  terminalInitialCwd,
  TerminalPendingInputBuffer,
  terminalReconnectPresentation,
  terminalSessionId,
} from "./connection-state.ts";

Deno.test("an open socket cannot send terminal data before protocol ready", () => {
  const state = new TerminalConnectionState();
  state.beginConnection();

  assertEquals(state.canSend(true), false);
  assertThrows(() => state.takeInputSequence(), Error, "not ready");
  assertThrows(() => state.takeResizeGeneration(), Error, "not ready");
});

Deno.test("reconnect status remains visible for both attached and cold terminals", () => {
  assertEquals(terminalReconnectPresentation(true, 300), {
    message: "Reattaching…",
    visible: true,
  });
  assertEquals(terminalReconnectPresentation(false, 300), {
    message: "Disconnected · retrying in 0.3s",
    visible: true,
  });
});

Deno.test("input typed during hello or reconnect is buffered without assigning sequences", () => {
  const pending = new TerminalPendingInputBuffer(8);
  const source = new Uint8Array([1, 2, 3]);
  assertEquals(pending.push(source), true);
  source[0] = 9;
  assertEquals(pending.push(new Uint8Array([4, 5, 6, 7, 8, 9])), false);
  assertEquals(pending.byteLength, 3);
  assertEquals(pending.takeAll(), [new Uint8Array([1, 2, 3])]);
  assertEquals(pending.byteLength, 0);
});

Deno.test("reconnect input coalesces small writes into bounded protocol chunks", () => {
  const pending = new TerminalPendingInputBuffer();
  const byte = new Uint8Array([120]);
  for (let index = 0; index < 20_000; index += 1) {
    assertEquals(pending.push(byte), true);
  }

  const chunks = pending.takeAll();
  assertEquals(chunks.map((chunk) => chunk.byteLength), [16 * 1024, 3_616]);
  assertEquals(
    chunks.every((chunk) => chunk.every((value) => value === 120)),
    true,
  );
});

Deno.test("terminal tabs keep independent reconnect attachments", () => {
  const first = terminalAttachmentStorageKey(
    "http://127.0.0.1:47437/?token=x&tab=1",
  );
  const second = terminalAttachmentStorageKey(
    "http://127.0.0.1:47437/?token=x&tab=2",
  );

  assertEquals(first, "hyper-term.terminal-attachment.v1.tab-1");
  assertEquals(second, "hyper-term.terminal-attachment.v1.tab-2");
  assertEquals(
    terminalAttachmentStorageKey("http://127.0.0.1:47437/?token=x&tab=invalid"),
    "hyper-term.terminal-attachment.v1",
  );
  assertEquals(terminalSessionId("http://127.0.0.1:47437/?token=x&tab=2"), 2);
  assertEquals(
    terminalSessionId("http://127.0.0.1:47437/?token=x&tab=1000"),
    null,
  );
  assertEquals(
    terminalInitialCwd(
      "http://127.0.0.1:47437/?token=x&tab=2&cwd=%2Ftmp%2Fproject%20one",
    ),
    "/tmp/project one",
  );
  assertEquals(
    terminalInitialCwd("http://127.0.0.1:47437/?tab=2&cwd=relative"),
    null,
  );
  assertEquals(
    terminalInheritedSessionId(
      "http://127.0.0.1:47437/?tab=2&inherit_session=1",
    ),
    1,
  );
  assertEquals(
    terminalInheritedSessionId(
      "http://127.0.0.1:47437/?tab=2&inherit_session=2",
    ),
    null,
  );
});

Deno.test("ready sequences advance and are fenced again on reconnect", () => {
  const state = new TerminalConnectionState();
  state.acceptReady(7, 11);

  assertEquals(state.canSend(true), true);
  assertEquals(state.takeInputSequence(), 7n);
  assertEquals(state.takeInputSequence(), 8n);
  assertEquals(state.takeResizeGeneration(), 12);

  state.disconnect();
  assertEquals(state.canSend(true), false);
  state.beginConnection();
  assertEquals(state.canSend(true), false);

  state.acceptReady(23, 31);
  assertEquals(state.takeInputSequence(), 23n);
  assertEquals(state.takeResizeGeneration(), 32);

  state.markExited();
  assertEquals(state.canAcceptInput(), false);
  assertEquals(state.shouldReconnect(), false);
  assertEquals(state.canSend(true), false);
});
