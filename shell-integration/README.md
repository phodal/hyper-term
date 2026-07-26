# Human shell ledger integration

Source the matching snippet from the interactive shell startup file:

```sh
# ~/.zshrc
source /absolute/path/to/hyper-term/shell-integration/hyper-term.zsh
```

```sh
# ~/.bashrc
source /absolute/path/to/hyper-term/shell-integration/hyper-term.bash
```

The snippets are inert in ordinary terminals. A recorded Hyper Term shell gets
a random, one-session credential from Rust; the snippet immediately removes it
from the exported environment and retains it as a shell-local readonly value.
Only HMAC-authenticated `633;HT` command-boundary frames can create human-authored
ledger entries. The session credential is never written to the PTY output.
Standard OSC 133/633 output and frames with a wrong signature
remain untrusted terminal presentation data.

Recording is opt-in through `OpenRecordedUserShell`. `OpenUserShell` remains
byte-for-byte unchanged and creates no command ledger entries.
