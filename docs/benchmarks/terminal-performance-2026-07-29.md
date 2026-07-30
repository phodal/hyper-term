# Terminal performance optimization evidence — 2026-07-29

This is same-machine regression evidence for the in-progress multi-Terminal
renderer work. It does not claim macOS system-WebView present latency,
competitor parity, or cross-machine results.

## Changes under measurement

- Reconnect input now coalesces small writes into bounded 16 KiB chunks instead
  of retaining one `Uint8Array` per input event.
- Browser input slicing and output decoding use zero-copy views; the final
  protocol/WebSocket buffer still owns its required copy.
- Rust encodes retained `Arc<[u8]>` PTY chunks directly into the WebSocket
  frame, removing an intermediate `Vec` allocation and copy.
- xterm output sequence progress advances only after the parser callback. The
  renderer queue accepts at most 512 KiB and reattaches from the last parsed
  sequence if accepting the next frame would exceed that watermark.
- Stable Native Terminal WebView projections cache frame/layer state and do not
  call the platform when nothing changed.
- Snapshot replay is trimmed to the 256 KiB Web transport limit before encoding,
  so slow-consumer recovery cannot panic on the 512 KiB core tail.
- Gateway operations are serialized per desktop session rather than under one
  global attachment lock. Shell spawn, PTY input/flush, resize, reconnect, and
  close for one tab no longer hold the attachment map against every other tab.
- Closing a desktop tab now ends its reconnect contract and releases the
  supervisor-owned PTY/replay handle. A filled default session can otherwise
  retain roughly 4 MiB of ordered replay plus a 512 KiB transcript tail.
- Close and interrupt checks read the replay exit flag directly instead of
  cloning as much as 512 KiB of transcript tail into a throwaway snapshot.

## Reconnect input allocation probe

The probe pushed one million single-byte writes into the 1 MiB reconnect buffer
in a warm Deno 2.9.3 process. Five before and after samples produced:

| Measurement            |         Before |        After |
| ---------------------- | -------------: | -----------: |
| Push duration range    | 139.5–242.4 ms | 32.5–36.0 ms |
| Push duration median   |       171.0 ms |      34.7 ms |
| Retained chunks        |      1,000,000 |           62 |
| Logical buffered bytes |      1,000,000 |    1,000,000 |

This is a 4.9x median reduction in buffer insertion time and reduces retained
objects by more than four orders of magnitude. The unit gate also verifies the
16 KiB and final partial-chunk boundaries. The 62 backing arrays reserve
1,015,808 payload bytes; the table reports occupied bytes, not backing capacity.

## Browser PTY-to-parser gate

The built Terminal, real zsh PTY, authenticated loopback WebSocket, and xterm
parser were exercised seven times with the 8 MiB burst. The renderer initialized
as WebGL before each workload. Unlike the older gate, completion now waits for
xterm write callbacks and a zero parser queue rather than the last WebSocket
message arrival.

| Measurement                            |              Observed range |
| -------------------------------------- | --------------------------: |
| Parsed output bytes                    | At least 8 MiB in every run |
| Parsed output frames                   |                         631 |
| Pre-input marker to parser drain       |              555.6–594.6 ms |
| Page-lifetime peak queued parser bytes |             147,456–212,992 |
| Renderer high-water events             |                           0 |
| Browser page errors                    |                           0 |

| Run | Source state         | Parsed bytes | Frames | Duration | Page peak | Renders | High-water events |
| --: | -------------------- | -----------: | -----: | -------: | --------: | ------: | ----------------: |
|   1 | parser-flow change   |   ≥8,388,608 |    631 | 586.2 ms |   147,456 |      21 |                 0 |
|   2 | parser-flow change   |   ≥8,388,608 |    631 | 578.9 ms |   212,992 |      21 |                 0 |
|   3 | parser-flow change   |   ≥8,388,608 |    631 | 594.5 ms |   180,224 |      21 |                 0 |
|   4 | parser-flow change   |   ≥8,388,608 |    631 | 592.2 ms |   180,224 |      24 |                 0 |
|   5 | session-lock cleanup |    8,643,880 |    631 | 555.6 ms |   163,840 |      20 |                 0 |
|   6 | final split source   |    8,645,084 |    631 | 594.6 ms |   163,840 |      20 |                 0 |
|   7 | review edge fixes    |    8,643,880 |    631 | 575.2 ms |   147,456 |      19 |                 0 |

The duration starts immediately before browser automation types the command. The
parsed byte count includes terminal transformations such as `ONLCR`, shell echo,
the completion marker, and prompts; it is not a unique-payload count. The queue
maximum is page-lifetime because diagnostics intentionally expose a monotonic
high-water mark. It remained below 512 KiB in every run. The event counter
records rejected renderer frames, not completed reconnects or server-side
`output_lagged` recovery. The high-water branch remains covered by a
deterministic state-machine test.

Reproduce after building the debug daemon and exact browser assets:

```bash
deno task build:terminal
cargo build -p hyper-term-daemon --bin hyperd
deno task verify:terminal-browser
```

## Rust PTY regression probe

Three warm release runs before the optimization produced 90.09–94.26 MiB/s and
512–513 ordered chunks. Three runs after it produced 92.58–96.82 MiB/s and
512–513 chunks. Echo p95 remained 0.034–0.045 ms in the after runs. The PTY
reader/coalescer itself did not change, so these values prove no observed
regression rather than an attributable core throughput gain.

```bash
cargo run --release -p hyper-term-core --bin terminal-probe -- --assert-budget
```

## Native projection gate

The Native test harness projects a real retained Canvas layout into the
per-session WebView controller. After the initial projection it drives 120
unchanged lifecycle frames and requires the platform update count to remain
unchanged. This prevents the previous one-`updateView`-per-session-per-frame
behavior; each avoided WebView update also avoids separate platform frame and
layer calls.

## Lifecycle and concurrency gates

The Rust lifecycle suite now proves that forgetting supervisor ownership does
not break an existing subscription observing final PTY bytes and the `Exited`
barrier. The real gateway test additionally disconnects without closing the tab,
reattaches with the same attachment and terminal IDs, preserves the input
sequence, and then proves that a successful explicit tab close makes later
subscription fail with `NotFound`.

The per-session lock change is a structural concurrency optimization rather than
a timing claim: global attachment-map guards are released before shell spawn,
input write/flush, resize, and child termination. Same-tab operations retain a
single ordering boundary, while different session IDs use distinct locks.

## macOS accessibility host boundary

A first real Computer Use accessibility walk of the packaged app reports three
AppKit `Invalid view geometry` width/height pairs. The same walk reports the
same three pairs with the Terminal WKWebView completely absent, with a standard
titlebar, and in Finder. A chromeless Native SDK control build reports none.
The three pairs therefore follow AppKit's close, minimize, and zoom traffic-light
elements rather than Terminal DOM or Canvas geometry. Hyper Term retains the
working system window controls instead of hiding them to suppress host noise.

The app-owned semantic tree has a separate deterministic gate: the initial
Terminal layout must publish no zero-area accessibility node. Layout-only
titlebar insets remain visually present but are excluded from semantic output.

## Remaining measurements

The browser duration ends at xterm parser completion, not compositor present.
System-WKWebView p50/p95 key-to-present, 1/4/8-tab CPU and RSS, background
renderer activity, 100 MiB sustained output, and competitor comparisons still
require the packaged macOS application and host-level instrumentation. Natural
process exit intentionally keeps replay available for late subscribers; a
separate bounded eviction policy is still required for long-lived operation
history that has no explicit desktop-tab close.
