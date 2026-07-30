export class TerminalConnectionState {
  #ready = false;
  #ended = false;
  #inputSequence = 1n;
  #resizeGeneration = 0;

  beginConnection(): void {
    this.#ready = false;
  }

  acceptReady(nextInputSequence: number, resizeGeneration: number): void {
    if (this.#ended) throw new Error("terminal process has exited");
    this.#inputSequence = BigInt(nextInputSequence);
    this.#resizeGeneration = resizeGeneration;
    this.#ready = true;
  }

  disconnect(): void {
    this.#ready = false;
  }

  canSend(socketOpen: boolean): boolean {
    return socketOpen && this.#ready && !this.#ended;
  }

  canAcceptInput(): boolean {
    return !this.#ended;
  }

  markExited(): void {
    this.#ready = false;
    this.#ended = true;
  }

  shouldReconnect(): boolean {
    return !this.#ended;
  }

  takeInputSequence(): bigint {
    this.requireReady();
    const sequence = this.#inputSequence;
    this.#inputSequence += 1n;
    return sequence;
  }

  takeResizeGeneration(): number {
    this.requireReady();
    this.#resizeGeneration += 1;
    return this.#resizeGeneration;
  }

  private requireReady(): void {
    if (!this.#ready) throw new Error("terminal protocol is not ready");
  }
}

export const MAX_PENDING_TERMINAL_INPUT_BYTES = 1024 * 1024;
const PENDING_TERMINAL_INPUT_CHUNK_BYTES = 16 * 1024;

interface PendingTerminalInputChunk {
  bytes: Uint8Array;
  length: number;
}

/**
 * Keeps short disconnects and the hello/ready handshake from eating typed or
 * pasted input. Sequence numbers are intentionally assigned only when the
 * bytes are flushed onto a ready connection. Small writes share bounded
 * chunks so a long reconnect cannot create one allocation per keystroke.
 */
export class TerminalPendingInputBuffer {
  readonly #limit: number;
  readonly #chunks: PendingTerminalInputChunk[] = [];
  #byteLength = 0;

  constructor(limit = MAX_PENDING_TERMINAL_INPUT_BYTES) {
    this.#limit = limit;
  }

  get byteLength(): number {
    return this.#byteLength;
  }

  push(bytes: Uint8Array): boolean {
    if (bytes.byteLength === 0) return true;
    if (bytes.byteLength > this.#limit - this.#byteLength) return false;
    let offset = 0;
    while (offset < bytes.byteLength) {
      let chunk = this.#chunks.at(-1);
      if (!chunk || chunk.length === chunk.bytes.byteLength) {
        chunk = {
          bytes: new Uint8Array(
            Math.min(
              PENDING_TERMINAL_INPUT_CHUNK_BYTES,
              this.#limit - this.#byteLength,
            ),
          ),
          length: 0,
        };
        this.#chunks.push(chunk);
      }
      const length = Math.min(
        bytes.byteLength - offset,
        chunk.bytes.byteLength - chunk.length,
      );
      chunk.bytes.set(bytes.subarray(offset, offset + length), chunk.length);
      chunk.length += length;
      offset += length;
      this.#byteLength += length;
    }
    return true;
  }

  takeAll(): Uint8Array[] {
    const chunks = this.#chunks.splice(0).map((chunk) =>
      chunk.bytes.subarray(0, chunk.length)
    );
    this.#byteLength = 0;
    return chunks;
  }

  clear(): void {
    this.#chunks.length = 0;
    this.#byteLength = 0;
  }
}

export interface TerminalReconnectPresentation {
  message: string;
  visible: boolean;
}

export function terminalReconnectPresentation(
  hasReachedReady: boolean,
  delayMilliseconds: number,
): TerminalReconnectPresentation {
  if (hasReachedReady) return { message: "Reattaching…", visible: true };
  return {
    message: `Disconnected · retrying in ${
      Math.round(delayMilliseconds / 100) / 10
    }s`,
    visible: true,
  };
}

export function terminalAttachmentStorageKey(locationHref: string): string {
  const base = "hyper-term.terminal-attachment.v1";
  const tab = terminalSessionId(locationHref);
  return tab === null ? base : `${base}.tab-${tab}`;
}

export function terminalSessionId(locationHref: string): number | null {
  const tab = new URL(locationHref).searchParams.get("tab");
  if (!tab || !/^[1-9][0-9]{0,2}$/.test(tab)) return null;
  const value = Number(tab);
  return value <= 999 ? value : null;
}

export function terminalInitialCwd(locationHref: string): string | null {
  const cwd = new URL(locationHref).searchParams.get("cwd");
  if (
    cwd === null ||
    cwd.length === 0 ||
    cwd.length > 512 ||
    !cwd.startsWith("/") ||
    [...cwd].some((character) => {
      const codePoint = character.codePointAt(0) ?? 0;
      return codePoint < 0x20 || codePoint === 0x7f;
    })
  ) return null;
  return cwd;
}

export function terminalInheritedSessionId(
  locationHref: string,
): number | null {
  const inherited = new URL(locationHref).searchParams.get("inherit_session");
  if (!inherited || !/^[1-9][0-9]{0,2}$/.test(inherited)) return null;
  const value = Number(inherited);
  const session = terminalSessionId(locationHref);
  return value <= 999 && value !== session ? value : null;
}
