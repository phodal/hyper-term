export const MAX_TERMINAL_RENDERER_QUEUE_BYTES = 512 * 1024;

/**
 * Bounds bytes accepted by xterm but not yet parsed. When the high watermark
 * is reached, the WebSocket is reattached from the last parsed sequence after
 * the existing queue drains.
 */
export class TerminalOutputFlow {
  readonly #limit: number;
  #queuedBytes = 0;
  #backpressured = false;

  constructor(limit = MAX_TERMINAL_RENDERER_QUEUE_BYTES) {
    if (!Number.isSafeInteger(limit) || limit <= 0) {
      throw new Error("terminal output queue limit must be positive");
    }
    this.#limit = limit;
  }

  get queuedBytes(): number {
    return this.#queuedBytes;
  }

  get backpressured(): boolean {
    return this.#backpressured;
  }

  enqueue(byteLength: number): boolean {
    if (
      this.#backpressured ||
      !Number.isSafeInteger(byteLength) ||
      byteLength < 0 ||
      byteLength > this.#limit - this.#queuedBytes
    ) {
      this.#backpressured = true;
      return false;
    }
    this.#queuedBytes += byteLength;
    return true;
  }

  complete(byteLength: number): void {
    if (
      !Number.isSafeInteger(byteLength) ||
      byteLength < 0 ||
      byteLength > this.#queuedBytes
    ) {
      throw new Error("terminal output completion exceeds queued bytes");
    }
    this.#queuedBytes -= byteLength;
    if (this.#queuedBytes === 0) this.#backpressured = false;
  }
}
