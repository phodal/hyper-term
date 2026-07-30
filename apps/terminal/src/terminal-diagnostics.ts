export interface TerminalDiagnosticsSnapshot {
  outputBytes: number;
  outputFrames: number;
  renderEvents: number;
  resizeEvents: number;
  lastSequence: number;
  lastOutputAt: number;
  parsedOutputBytes: number;
  parsedOutputFrames: number;
  lastParsedSequence: number;
  lastParsedAt: number;
  queuedOutputBytes: number;
  maxQueuedOutputBytes: number;
  outputBackpressureEvents: number;
}

/** Bounded counters for release probes; terminal content is never exposed. */
export class TerminalDiagnostics {
  #outputBytes = 0;
  #outputFrames = 0;
  #renderEvents = 0;
  #resizeEvents = 0;
  #lastSequence = 0;
  #lastOutputAt = 0;
  #parsedOutputBytes = 0;
  #parsedOutputFrames = 0;
  #lastParsedSequence = 0;
  #lastParsedAt = 0;
  #queuedOutputBytes = 0;
  #maxQueuedOutputBytes = 0;
  #outputBackpressureEvents = 0;

  recordOutput(
    byteLength: number,
    sequence: bigint,
    now: number,
    queuedBytes = 0,
  ): void {
    this.#outputBytes += Math.max(0, byteLength);
    this.#outputFrames += 1;
    this.#lastSequence = safeSequence(sequence);
    this.#lastOutputAt = now;
    this.#queuedOutputBytes = Math.max(0, queuedBytes);
    this.#maxQueuedOutputBytes = Math.max(
      this.#maxQueuedOutputBytes,
      this.#queuedOutputBytes,
    );
  }

  recordParsedOutput(
    byteLength: number,
    sequence: bigint,
    now: number,
    queuedBytes: number,
  ): void {
    this.#parsedOutputBytes += Math.max(0, byteLength);
    this.#parsedOutputFrames += 1;
    this.#lastParsedSequence = safeSequence(sequence);
    this.#lastParsedAt = now;
    this.#queuedOutputBytes = Math.max(0, queuedBytes);
  }

  recordOutputBackpressure(): void {
    this.#outputBackpressureEvents += 1;
  }

  recordRender(): void {
    this.#renderEvents += 1;
  }

  recordResize(): void {
    this.#resizeEvents += 1;
  }

  snapshot(): TerminalDiagnosticsSnapshot {
    return {
      outputBytes: this.#outputBytes,
      outputFrames: this.#outputFrames,
      renderEvents: this.#renderEvents,
      resizeEvents: this.#resizeEvents,
      lastSequence: this.#lastSequence,
      lastOutputAt: this.#lastOutputAt,
      parsedOutputBytes: this.#parsedOutputBytes,
      parsedOutputFrames: this.#parsedOutputFrames,
      lastParsedSequence: this.#lastParsedSequence,
      lastParsedAt: this.#lastParsedAt,
      queuedOutputBytes: this.#queuedOutputBytes,
      maxQueuedOutputBytes: this.#maxQueuedOutputBytes,
      outputBackpressureEvents: this.#outputBackpressureEvents,
    };
  }
}

function safeSequence(sequence: bigint): number {
  return Number(
    sequence > BigInt(Number.MAX_SAFE_INTEGER) ? 0n : sequence,
  );
}
