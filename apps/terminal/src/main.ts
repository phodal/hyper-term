import { FitAddon } from "@xterm/addon-fit";
import { SearchAddon } from "@xterm/addon-search";
import { WebglAddon } from "@xterm/addon-webgl";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import {
  decodeTerminalBinary,
  encodeTerminalInput,
  safeTerminalSnapshotTail,
  TERMINAL_WEB_PROTOCOL_VERSION,
  terminalInputChunks,
  TerminalWebBinaryKind,
  type TerminalWebClientControl,
  type TerminalWebServerControl,
} from "./protocol.ts";
import {
  terminalAttachmentStorageKey,
  TerminalConnectionState,
  terminalInheritedSessionId,
  terminalInitialCwd,
  TerminalPendingInputBuffer,
  terminalReconnectPresentation,
  terminalSessionId,
} from "./connection-state.ts";
import {
  nextTerminalFontSize,
  parseTerminalFontSize,
  parseTerminalScreenReaderMode,
  TERMINAL_FONT_SIZE_STORAGE_KEY,
  TERMINAL_SCREEN_READER_STORAGE_KEY,
  terminalPreferenceChange,
  type TerminalShortcut,
  terminalShortcut,
} from "./terminal-preferences.ts";
import { TerminalInputFocusLease } from "./input-focus.ts";
import { installGpuRenderer } from "./terminal-renderer.ts";
import {
  TerminalDiagnostics,
  type TerminalDiagnosticsSnapshot,
} from "./terminal-diagnostics.ts";
import {
  parseTerminalCwdOsc,
  type TerminalMetadataSnapshot,
  TerminalMetadataState,
} from "./terminal-metadata.ts";
import { terminalColorScheme, terminalTheme } from "./terminal-theme.ts";
import { terminalLayoutCanFit } from "./terminal-layout.ts";
import { TerminalOutputFlow } from "./terminal-output-flow.ts";
import "./styles.css";

const attachmentStorageKey = terminalAttachmentStorageKey(
  globalThis.location.href,
);
const sessionId = terminalSessionId(globalThis.location.href);
const initialCwd = terminalInitialCwd(globalThis.location.href);
const inheritedSessionId = terminalInheritedSessionId(globalThis.location.href);
const terminalElement = requiredElement("#terminal");
const screenReaderToggle = requiredElement<HTMLButtonElement>(
  "#terminal-screen-reader-toggle",
);
const statusElement = requiredElement("#connection-status");
const searchForm = requiredElement<HTMLFormElement>("#terminal-search");
const searchInput = requiredElement<HTMLInputElement>("#terminal-search-input");
const searchResults = requiredElement<HTMLOutputElement>(
  "#terminal-search-results",
);
const searchPrevious = requiredElement<HTMLButtonElement>(
  "#terminal-search-previous",
);
const searchClose = requiredElement<HTMLButtonElement>(
  "#terminal-search-close",
);
const diagnostics = terminalDiagnostics(globalThis.location.href);
const appearanceQuery = globalThis.matchMedia("(prefers-color-scheme: light)");
const initialColorScheme = terminalColorScheme(appearanceQuery.matches);
document.documentElement.dataset.theme = initialColorScheme;

const terminal = new Terminal({
  allowProposedApi: false,
  allowTransparency: false,
  cursorBlink: true,
  cursorStyle: "block",
  convertEol: false,
  disableStdin: false,
  drawBoldTextInBrightColors: true,
  fontFamily:
    "SFMono-Regular, ui-monospace, Menlo, Monaco, Consolas, monospace",
  fontSize: readFontSize(),
  fontWeight: "400",
  fontWeightBold: "600",
  letterSpacing: 0,
  lineHeight: 1.2,
  macOptionIsMeta: true,
  minimumContrastRatio: 4.5,
  rightClickSelectsWord: true,
  screenReaderMode: readScreenReaderMode(),
  scrollback: 20_000,
  smoothScrollDuration: 0,
  theme: terminalTheme(initialColorScheme),
});
const fit = new FitAddon();
const search = new SearchAddon();
terminal.loadAddon(fit);
terminal.loadAddon(search);
terminal.open(terminalElement);
const inputFocus = new TerminalInputFocusLease(() => terminal.focus());
terminal.onRender(() => diagnostics?.recordRender());
installGpuRenderer(
  terminal,
  new WebglAddon(),
  (backend) => terminalElement.dataset.renderer = backend,
);
fitTerminal();
inputFocus.claimTerminal();
updateScreenReaderToggle(terminal.options.screenReaderMode ?? false);

appearanceQuery.addEventListener("change", (event) => {
  const scheme = terminalColorScheme(event.matches);
  document.documentElement.dataset.theme = scheme;
  terminal.options.theme = terminalTheme(scheme);
});

let socket: WebSocket | null = null;
let reconnectTimer: number | null = null;
let reconnectAttempt = 0;
let afterSequence = 0n;
let attachmentId = readAttachmentId();
let transientStatusTimer: number | null = null;
let pendingInputStatusFrame: number | null = null;
const connectionState = new TerminalConnectionState();
const pendingInput = new TerminalPendingInputBuffer();
const outputFlow = new TerminalOutputFlow();
let hasReachedReady = false;
const terminalMetadata = new TerminalMetadataState();

searchInput.addEventListener("input", () => findNext(true));
searchInput.addEventListener("focus", () => inputFocus.claimSearch());
terminal.textarea?.addEventListener(
  "focus",
  () => inputFocus.observeTerminalFocus(),
);
screenReaderToggle.addEventListener(
  "focus",
  () => inputFocus.claimAuxiliary(),
);
screenReaderToggle.addEventListener("click", toggleScreenReaderMode);
terminalElement.addEventListener("pointerdown", restoreTerminalFocus, {
  capture: true,
});
searchForm.addEventListener("submit", (event) => {
  event.preventDefault();
  findNext(false);
});
searchPrevious.addEventListener("click", () => findPrevious());
searchClose.addEventListener("click", closeSearch);
searchInput.addEventListener("keydown", (event) => {
  if (event.key === "Escape") {
    event.preventDefault();
    closeSearch();
  } else if (event.key === "Enter" && event.shiftKey) {
    event.preventDefault();
    findPrevious();
  }
});
document.addEventListener("keydown", handleApplicationShortcut, {
  capture: true,
});

terminal.onData((data) => sendInput(new TextEncoder().encode(data)));
terminal.onBinary((data) => {
  const bytes = Uint8Array.from(data, (character) => character.charCodeAt(0));
  sendInput(bytes);
});
terminal.onTitleChange((title) =>
  publishMetadata(terminalMetadata.setTitle(title))
);
terminal.parser.registerOscHandler(7, (value) => {
  const cwd = parseTerminalCwdOsc(value);
  if (cwd !== null) publishMetadata(terminalMetadata.setCwd(cwd));
  return true;
});

let resizeFrame: number | null = null;
let lastReportedSize = "";
const resizeObserver = new ResizeObserver(() => {
  diagnostics?.recordResize();
  if (resizeFrame !== null) return;
  resizeFrame = globalThis.requestAnimationFrame(() => {
    resizeFrame = null;
    if (
      !terminalLayoutCanFit(
        terminalElement.clientWidth,
        terminalElement.clientHeight,
      )
    ) return;
    fitTerminal();
    sendResizeIfChanged();
  });
});
resizeObserver.observe(terminalElement);
globalThis.addEventListener("focus", () => inputFocus.restore());
globalThis.addEventListener("online", connect);
globalThis.addEventListener("storage", (event) => {
  applyTerminalPreferenceChange(event.key, event.newValue);
});
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) inputFocus.restore();
});

connect();

function connect(): void {
  if (!connectionState.shouldReconnect()) return;
  if (sessionId === null) {
    setStatus("Invalid terminal session", true);
    return;
  }
  if (
    socket?.readyState === WebSocket.OPEN ||
    socket?.readyState === WebSocket.CONNECTING
  ) return;
  if (outputFlow.queuedBytes > 0) {
    setStatus(
      `Renderer catching up · ${outputFlow.queuedBytes} bytes queued`,
      true,
    );
    reconnectTimer = globalThis.setTimeout(() => {
      reconnectTimer = null;
      connect();
    }, 16);
    return;
  }
  if (reconnectTimer !== null) {
    globalThis.clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
  connectionState.beginConnection();
  setStatus(reconnectAttempt === 0 ? "Connecting…" : "Reconnecting…", true);
  const url = new URL("/terminal", globalThis.location.href);
  url.protocol = globalThis.location.protocol === "https:" ? "wss:" : "ws:";
  const token = new URL(globalThis.location.href).searchParams.get("token");
  if (token) url.searchParams.set("token", token);

  const nextSocket = new WebSocket(url);
  socket = nextSocket;
  nextSocket.binaryType = "arraybuffer";
  nextSocket.addEventListener("open", () => {
    if (socket !== nextSocket) return;
    reconnectAttempt = 0;
    fitTerminal();
    const size = terminalSize();
    lastReportedSize = terminalSizeFingerprint(size);
    sendControl({
      type: "hello",
      protocol_version: TERMINAL_WEB_PROTOCOL_VERSION,
      session_id: sessionId,
      attachment_id: attachmentId,
      after_sequence: safeNumber(afterSequence),
      size,
      cwd: initialCwd,
      inherit_session_id: inheritedSessionId,
    });
  });
  nextSocket.addEventListener("message", (event) => {
    if (socket === nextSocket) receive(event.data);
  });
  nextSocket.addEventListener("close", () => {
    if (socket !== nextSocket) return;
    connectionState.disconnect();
    socket = null;
    if (connectionState.shouldReconnect()) scheduleReconnect();
  });
  nextSocket.addEventListener("error", () => nextSocket.close());
}

function receive(data: string | ArrayBuffer | Blob): void {
  if (typeof data === "string") {
    receiveControl(JSON.parse(data) as TerminalWebServerControl);
    return;
  }
  if (data instanceof Blob) {
    void data.arrayBuffer().then(receiveBinary).catch(showProtocolError);
    return;
  }
  receiveBinary(data);
}

function receiveControl(message: TerminalWebServerControl): void {
  switch (message.type) {
    case "ready":
      if (message.protocol_version !== TERMINAL_WEB_PROTOCOL_VERSION) {
        showProtocolError(
          new Error(
            `server protocol ${message.protocol_version} is unsupported`,
          ),
        );
        socket?.close();
        return;
      }
      attachmentId = message.attachment_id;
      writeAttachmentId(attachmentId);
      connectionState.acceptReady(
        message.next_input_sequence,
        message.resize_generation,
      );
      hasReachedReady = true;
      terminal.options.disableStdin = false;
      terminalMetadata.rebase(message.metadata_revision);
      publishMetadata(terminalMetadata.current());
      setStatus("Connected", false);
      flushPendingInput();
      sendResizeIfChanged();
      inputFocus.restore();
      break;
    case "exited":
      connectionState.markExited();
      pendingInput.clear();
      cancelPendingInputStatus();
      terminal.options.disableStdin = true;
      setStatus(
        message.signal
          ? `Shell exited (${message.signal})`
          : `Shell exited (${message.exit_code ?? "unknown"})`,
        true,
      );
      break;
    case "error":
      setStatus(message.message, true);
      if (message.code === "unauthorized" || message.code === "protocol") {
        connectionState.markExited();
        pendingInput.clear();
        cancelPendingInputStatus();
        terminal.options.disableStdin = true;
        socket?.close(1008, message.code);
      }
      break;
  }
}

function receiveBinary(encoded: ArrayBuffer): void {
  try {
    const frame = decodeTerminalBinary(encoded);
    if (frame.kind === TerminalWebBinaryKind.Input) {
      throw new Error("server sent a terminal input frame");
    }
    if (frame.kind === TerminalWebBinaryKind.Output) {
      if (frame.sequence <= afterSequence) return;
      enqueueTerminalOutput(frame.bytes, frame.sequence, frame.sequence);
      return;
    }
    terminal.reset();
    terminal.writeln(
      "\x1b[0m[Earlier output omitted · safe transcript tail follows]",
    );
    const parsedSequence = frame.nextSequence > 0n
      ? frame.nextSequence - 1n
      : 0n;
    enqueueTerminalOutput(
      safeTerminalSnapshotTail(frame.bytes),
      parsedSequence,
      parsedSequence,
    );
  } catch (error) {
    showProtocolError(error);
    socket?.close(1002, "invalid terminal frame");
  }
}

function enqueueTerminalOutput(
  bytes: Uint8Array,
  diagnosticSequence: bigint,
  parsedSequence: bigint,
): void {
  const wasBackpressured = outputFlow.backpressured;
  if (!outputFlow.enqueue(bytes.byteLength)) {
    if (!wasBackpressured) {
      diagnostics?.recordOutputBackpressure();
      setStatus("Renderer catching up · reconnecting for ordered replay", true);
      socket?.close(4001, "terminal renderer backpressure");
    }
    return;
  }
  diagnostics?.recordOutput(
    bytes.byteLength,
    diagnosticSequence,
    performance.now(),
    outputFlow.queuedBytes,
  );
  try {
    terminal.write(bytes, () => {
      outputFlow.complete(bytes.byteLength);
      afterSequence = parsedSequence;
      diagnostics?.recordParsedOutput(
        bytes.byteLength,
        diagnosticSequence,
        performance.now(),
        outputFlow.queuedBytes,
      );
      if (outputFlow.queuedBytes === 0 && socket === null) connect();
    });
  } catch (error) {
    outputFlow.complete(bytes.byteLength);
    throw error;
  }
}

function terminalDiagnostics(url: string): TerminalDiagnostics | null {
  if (new URL(url).searchParams.get("diagnostics") !== "1") return null;
  const value = new TerminalDiagnostics();
  Object.defineProperty(
    globalThis as typeof globalThis & {
      __hyperTermDiagnostics?: () => TerminalDiagnosticsSnapshot;
    },
    "__hyperTermDiagnostics",
    {
      configurable: false,
      enumerable: false,
      value: () => value.snapshot(),
      writable: false,
    },
  );
  return value;
}

function sendInput(bytes: Uint8Array): void {
  if (!connectionState.canAcceptInput()) return;
  if (!connectionState.canSend(socket?.readyState === WebSocket.OPEN)) {
    if (pendingInput.push(bytes)) {
      schedulePendingInputStatus();
    } else {
      cancelPendingInputStatus();
      setStatus("Input buffer full · wait for the terminal to reconnect", true);
    }
    return;
  }
  transmitInput(bytes);
}

function transmitInput(bytes: Uint8Array): void {
  for (const chunk of terminalInputChunks(bytes)) {
    socket?.send(
      encodeTerminalInput(
        connectionState.takeInputSequence(),
        chunk,
      ),
    );
  }
}

function flushPendingInput(): void {
  if (!connectionState.canSend(socket?.readyState === WebSocket.OPEN)) return;
  cancelPendingInputStatus();
  for (const bytes of pendingInput.takeAll()) transmitInput(bytes);
}

function sendControl(message: TerminalWebClientControl): void {
  socket?.send(JSON.stringify(message));
}

function publishMetadata(snapshot: TerminalMetadataSnapshot | null): void {
  if (
    snapshot === null ||
    !connectionState.canSend(socket?.readyState === WebSocket.OPEN)
  ) return;
  sendControl({ type: "metadata", ...snapshot });
}

function terminalSize() {
  const bounds = terminalElement.getBoundingClientRect();
  return {
    cols: Math.max(1, Math.min(1_000, terminal.cols)),
    rows: Math.max(1, Math.min(1_000, terminal.rows)),
    pixel_width: Math.min(65_535, Math.round(bounds.width)),
    pixel_height: Math.min(65_535, Math.round(bounds.height)),
  };
}

function sendResizeIfChanged(force = false): void {
  if (!connectionState.canSend(socket?.readyState === WebSocket.OPEN)) return;
  if (
    !terminalLayoutCanFit(
      terminalElement.clientWidth,
      terminalElement.clientHeight,
    )
  ) return;
  const size = terminalSize();
  const fingerprint = terminalSizeFingerprint(size);
  if (!force && fingerprint === lastReportedSize) return;
  lastReportedSize = fingerprint;
  sendControl({
    type: "resize",
    generation: connectionState.takeResizeGeneration(),
    size,
  });
}

function scheduleReconnect(): void {
  if (reconnectTimer !== null) return;
  reconnectAttempt += 1;
  const delay = Math.min(4_000, 150 * 2 ** Math.min(reconnectAttempt, 5));
  const presentation = terminalReconnectPresentation(hasReachedReady, delay);
  setStatus(presentation.message, presentation.visible);
  reconnectTimer = globalThis.setTimeout(() => {
    reconnectTimer = null;
    connect();
  }, delay);
}

function setStatus(message: string, visible: boolean): void {
  statusElement.textContent = message;
  statusElement.toggleAttribute("data-visible", visible);
}

function handleApplicationShortcut(event: KeyboardEvent): void {
  const shortcut = terminalShortcut(event);
  if (!shortcut) return;
  event.preventDefault();
  event.stopPropagation();
  if (shortcut === "find") {
    openSearch();
  } else {
    applyZoom(shortcut);
  }
}

function openSearch(): void {
  inputFocus.claimSearch();
  searchForm.hidden = false;
  const selection = terminal.getSelection().replaceAll("\n", " ").trim();
  if (selection.length > 0 && selection.length <= 512) {
    searchInput.value = selection;
    findNext(true);
  }
  searchInput.focus();
  searchInput.select();
}

function closeSearch(): void {
  searchForm.hidden = true;
  search.clearDecorations();
  searchResults.value = "";
  inputFocus.claimTerminal();
}

function findNext(incremental: boolean): void {
  const query = searchInput.value;
  if (query.length === 0) {
    search.clearDecorations();
    searchResults.value = "";
    return;
  }
  const found = search.findNext(query, {
    caseSensitive: false,
    incremental,
  });
  searchResults.value = found ? "Match" : "No results";
}

function findPrevious(): void {
  if (searchInput.value.length === 0) return;
  const found = search.findPrevious(searchInput.value, {
    caseSensitive: false,
  });
  searchResults.value = found ? "Match" : "No results";
}

function applyZoom(
  shortcut: Extract<TerminalShortcut, "zoom_in" | "zoom_out" | "zoom_reset">,
): void {
  const fontSize = nextTerminalFontSize(
    terminal.options.fontSize ?? readFontSize(),
    shortcut,
  );
  terminal.options.fontSize = fontSize;
  writeFontSize(fontSize);
  globalThis.requestAnimationFrame(() => {
    fitTerminal();
    sendResizeIfChanged();
  });
  showTransientStatus(`Font ${fontSize} px`);
}

function toggleScreenReaderMode(): void {
  const enabled = !(terminal.options.screenReaderMode ?? false);
  terminal.options.screenReaderMode = enabled;
  writeScreenReaderMode(enabled);
  updateScreenReaderToggle(enabled);
  showTransientStatus(
    `Screen reader mode ${enabled ? "enabled" : "disabled"}`,
  );
  globalThis.requestAnimationFrame(() => inputFocus.claimTerminal());
}

function applyTerminalPreferenceChange(
  key: string | null,
  value: string | null,
): void {
  const change = terminalPreferenceChange(key, value);
  if (change === null) return;
  if (change.kind === "screen_reader") {
    if ((terminal.options.screenReaderMode ?? false) === change.value) return;
    terminal.options.screenReaderMode = change.value;
    updateScreenReaderToggle(change.value);
    return;
  }
  if ((terminal.options.fontSize ?? readFontSize()) === change.value) return;
  terminal.options.fontSize = change.value;
  globalThis.requestAnimationFrame(() => {
    fitTerminal();
    sendResizeIfChanged();
  });
}

function restoreTerminalFocus(): void {
  if (!searchForm.hidden) return;
  inputFocus.claimTerminal();
  // WebKit can transfer first responder after dispatching the pointer event.
  // Re-assert DOM focus on the next frame so the hidden xterm textarea wins.
  globalThis.requestAnimationFrame(() => inputFocus.restore());
}

function updateScreenReaderToggle(enabled: boolean): void {
  screenReaderToggle.setAttribute("aria-pressed", String(enabled));
  screenReaderToggle.textContent = enabled
    ? "Disable screen reader mode"
    : "Enable screen reader mode";
}

function showTransientStatus(message: string): void {
  if (transientStatusTimer !== null) {
    globalThis.clearTimeout(transientStatusTimer);
  }
  setStatus(message, true);
  transientStatusTimer = globalThis.setTimeout(() => {
    transientStatusTimer = null;
    if (connectionState.canSend(socket?.readyState === WebSocket.OPEN)) {
      setStatus("Connected", false);
    }
  }, 1_200);
}

function fitTerminal(): boolean {
  if (
    !terminalLayoutCanFit(
      terminalElement.clientWidth,
      terminalElement.clientHeight,
    )
  ) return false;
  try {
    fit.fit();
    return true;
  } catch {
    setStatus("Waiting for terminal layout…", true);
    return false;
  }
}

function terminalSizeFingerprint(
  size: ReturnType<typeof terminalSize>,
): string {
  return `${size.cols}:${size.rows}:${size.pixel_width}:${size.pixel_height}`;
}

function schedulePendingInputStatus(): void {
  if (pendingInputStatusFrame !== null) return;
  pendingInputStatusFrame = globalThis.requestAnimationFrame(() => {
    pendingInputStatusFrame = null;
    if (!connectionState.canSend(socket?.readyState === WebSocket.OPEN)) {
      setStatus(`Input queued · ${pendingInput.byteLength} bytes`, true);
    }
  });
}

function cancelPendingInputStatus(): void {
  if (pendingInputStatusFrame === null) return;
  globalThis.cancelAnimationFrame(pendingInputStatusFrame);
  pendingInputStatusFrame = null;
}

function showProtocolError(error: unknown): void {
  setStatus(error instanceof Error ? error.message : String(error), true);
}

function readAttachmentId(): string | null {
  try {
    return globalThis.localStorage.getItem(attachmentStorageKey);
  } catch {
    return null;
  }
}

function writeAttachmentId(value: string): void {
  try {
    globalThis.localStorage.setItem(attachmentStorageKey, value);
  } catch {
    // Reconnect remains available for the lifetime of this document.
  }
}

function readFontSize(): number {
  try {
    return parseTerminalFontSize(
      globalThis.localStorage.getItem(TERMINAL_FONT_SIZE_STORAGE_KEY),
    );
  } catch {
    return parseTerminalFontSize(null);
  }
}

function writeFontSize(value: number): void {
  try {
    globalThis.localStorage.setItem(
      TERMINAL_FONT_SIZE_STORAGE_KEY,
      String(value),
    );
  } catch {
    // Zoom remains active for the lifetime of this terminal renderer.
  }
}

function readScreenReaderMode(): boolean {
  try {
    return parseTerminalScreenReaderMode(
      globalThis.localStorage.getItem(TERMINAL_SCREEN_READER_STORAGE_KEY),
    );
  } catch {
    return false;
  }
}

function writeScreenReaderMode(enabled: boolean): void {
  try {
    globalThis.localStorage.setItem(
      TERMINAL_SCREEN_READER_STORAGE_KEY,
      enabled ? "enabled" : "disabled",
    );
  } catch {
    // The accessibility mode remains active for the current document.
  }
}

function safeNumber(value: bigint): number {
  return Number(value > BigInt(Number.MAX_SAFE_INTEGER) ? 0n : value);
}

function requiredElement<Element extends HTMLElement = HTMLElement>(
  selector: string,
): Element {
  const element = document.querySelector<Element>(selector);
  if (!element) throw new Error(`terminal document is missing ${selector}`);
  return element;
}
