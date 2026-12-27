# Termstead

A native terminal for Linux, written in Rust. A background daemon owns the
terminal sessions, so closing a pane, a tab or the window leaves your shells
running, and you can attach to them again later.

> **Status:** early development (0.1.0). There are no packaged releases yet, so
> build it from source.

## Features

- Tabs and recursive split panes
- Sessions that keep running after you close the window, for as long as the
  daemon is running
- A session switcher to find, attach to and end running sessions
- `termctl`, a command-line tool for listing, creating and controlling sessions
- A GPU-rendered window built with GPUI

Sessions do not survive a daemon crash, a reboot or a power loss.

## Build and run

You need Linux with a Wayland desktop and a working Vulkan driver, plus Rust
1.88 or newer.

```bash
git clone https://github.com/gimesha-adikari/termstead.git
cd termstead
cargo build --release --locked -p terminal-app -p terminal-daemon -p terminal-cli
./target/release/termstead
```

Termstead starts the daemon (`terminald`) for you if it isn't already running.
Keep both programs in the same folder so it can be found. Closing the window
doesn't stop the daemon.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl+Shift+T` | New terminal tab |
| `Ctrl+Shift+E` | Split right |
| `Ctrl+Shift+O` | Split down |
| `Ctrl+Shift+W` | Close pane (the session keeps running) |
| `Ctrl+PageDown` / `Ctrl+PageUp` | Next / previous tab |
| `Ctrl+Shift+]` / `Ctrl+Shift+[` | Next / previous pane |
| `Ctrl+Shift+Space` | Open the session switcher |
| `Ctrl+Shift+V` | Paste |

## Command line

`termctl` is built into `target/release/` too, and talks to the running daemon:

```bash
termctl list                              # list sessions
termctl new --cwd ~/projects              # start a session
termctl snapshot <session>                # print a session's screen
termctl send <session> "text"             # send text to a session
termctl resize <session> <columns> <rows>
```

All three programs accept `--socket PATH`. The default is
`$XDG_RUNTIME_DIR/termstead/daemon.sock`.

## How it works

```text
termstead (window, tabs, panes)      termctl
              \                        /
               Unix socket: snapshots and changes
                          |
        terminald (shells, terminal state, sessions)
```

The daemon owns each shell and its terminal state. The window owns only layout,
focus and commands. It receives a full snapshot first, then numbered changes, so
it can tell when it has missed one and catch up.

| Crate | Purpose |
| --- | --- |
| `terminal-app` | The `termstead` window: tabs, panes, commands, session switcher |
| `terminal-render` | Draws the terminal grid with GPUI |
| `terminal-daemon` | The `terminald` session daemon |
| `terminal-engine` | Terminal emulation, based on `alacritty_terminal` |
| `terminal-ipc` | Socket messages and client connection |
| `terminal-input` | Keyboard and mouse input encoding |
| `terminal-cli` | The `termctl` tool |
| `terminal-core` | Shared protocol and state types |

## Tests

```bash
cargo test --workspace --locked
```

Design notes, acceptance records and performance measurements are in
[`docs/`](docs).

## Third-party code

`third_party/gpui-0.2.2-termstead` is a patched copy of GPUI by Zed Industries,
under the Apache License 2.0. See its
[`TERMSTEAD_PATCH.md`](third_party/gpui-0.2.2-termstead/TERMSTEAD_PATCH.md) for
the changes.
