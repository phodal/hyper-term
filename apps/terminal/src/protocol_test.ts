import { assertEquals, assertThrows } from "@std/assert";
import {
  decodeTerminalBinary,
  encodeTerminalInput,
  MAX_TERMINAL_INPUT_PAYLOAD_BYTES,
  MAX_TERMINAL_WEB_PAYLOAD_BYTES,
  safeTerminalSnapshotTail,
  terminalInputChunks,
  TerminalWebBinaryKind,
} from "./protocol.ts";

Deno.test("terminal input uses the Rust-compatible binary envelope", () => {
  const encoded = encodeTerminalInput(42n, new Uint8Array([0, 27, 255]));
  const decoded = decodeTerminalBinary(encoded);

  assertEquals(
    [...new Uint8Array(encoded)]
      .map((byte) => byte.toString(16).padStart(2, "0"))
      .join(""),
    "4854575300040100000000000000002a0000000000000000000000000000000000000003001bff",
  );

  assertEquals(decoded, {
    kind: TerminalWebBinaryKind.Input,
    sequence: 42n,
    bytes: new Uint8Array([0, 27, 255]),
  });
});

Deno.test("terminal protocol rejects oversized browser input", () => {
  assertThrows(
    () =>
      encodeTerminalInput(
        1n,
        new Uint8Array(MAX_TERMINAL_WEB_PAYLOAD_BYTES + 1),
      ),
    Error,
    "too large",
  );
});

Deno.test("browser PTY input chunks at the Rust write boundary", () => {
  assertEquals(MAX_TERMINAL_INPUT_PAYLOAD_BYTES, 16 * 1024);
  assertEquals(
    MAX_TERMINAL_WEB_PAYLOAD_BYTES > MAX_TERMINAL_INPUT_PAYLOAD_BYTES,
    true,
  );
  const pasted = new Uint8Array(20 * 1024).map((_, index) => index % 251);
  const chunks = terminalInputChunks(pasted);
  assertEquals(chunks.map((chunk) => chunk.byteLength), [16 * 1024, 4 * 1024]);
  assertEquals(chunks.every((chunk) => chunk.buffer === pasted.buffer), true);
  assertEquals(new Uint8Array(chunks.flatMap((chunk) => [...chunk])), pasted);
});

Deno.test("snapshot replay drops an arbitrary leading terminal control fragment", () => {
  assertEquals(
    safeTerminalSnapshotTail(
      new Uint8Array([
        0x5b,
        0x33,
        0x31,
        0x6d,
        0x78,
        0x0a,
        0x73,
        0x61,
        0x66,
        0x65,
      ]),
    ),
    new TextEncoder().encode("safe"),
  );
  assertEquals(
    safeTerminalSnapshotTail(new TextEncoder().encode("partial-only")),
    new Uint8Array(),
  );
});

Deno.test("terminal protocol rejects a truncated frame", () => {
  assertThrows(
    () => decodeTerminalBinary(new ArrayBuffer(8)),
    Error,
    "truncated",
  );
});
