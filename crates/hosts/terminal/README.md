# Terminal input and output

`zirbana-terminal` provides Unix stream adapters, scoped raw mode, and pseudoterminals on Linux and macOS. Use the nightly Rust toolchain selected in the repository and a Tokio runtime with I/O enabled for asynchronous operations.

## Streams

Use `streams::Reader` and `streams::Writer` with standard streams or borrowed file descriptors. Pipes, sockets, and pollable terminal devices use Tokio readiness. Regular files and unpollable character devices use Tokio file I/O, where a pending blocking operation can finish after cancellation. Adapters reopen eligible terminals on macOS and Linux and eligible pipes on Linux. Independent descriptors keep their nonblocking status when a shell resumes a job. Shared descriptors regain their original blocking status when the last adapter drops.

## Interactive sessions

Use `console::Console::stdio()` for inherited streams or `Console::new(stdin, stdout, stderr, terminal)` for streams supplied by the caller. `tty::Terminal::open` probes input and output descriptors synchronously. Its settings and window dimensions use native `Termios` and `Winsize` values.

Call `Console::interact` after the transport accepts attachment. It sends local input and shuts down the input writer at EOF while the transport continues to return output and completion. Its receive callback writes through `console::Outputs`, which tracks stdout and stderr independently and closes a destination on write failure. A broken pipe closes only the affected destination. The resize callback receives the current dimensions when the relay starts, after each window change and when the process resumes.

The console restores the terminal when the relay returns or drops and logs restoration failures without replacing the result. Outside a console, hold the guard from `Terminal::raw`, await `RawGuard::resized` for window changes and resumption, and call `RawGuard::restore` to receive a restoration error. The last guard for a device restores its previous settings. A background process leaves terminal settings alone and cannot enter raw mode. Abrupt process termination can leave shared terminal settings changed.

## Pseudoterminals

`pty::Pty::open` accepts a function that configures the peer's `Termios` and an optional descriptor for the terminal whose size it should follow. Pass `Termios::make_raw` for raw output. Give the returned peer to `Stdio::from` and use the controller's `input` and `output` methods to drive the session yourself.

For output forwarding, `Pty::relay` takes ownership of the controller. Give it an asynchronous writer and a future that completes when the foreground child exits. The relay tracks window changes and refreshes the size when the process resumes. After changing the size it signals the current process group. A child that starts its own process group must arrange its own notification.

Both output paths drain queued bytes at foreground exit, even when a descendant still holds a peer open. A closed destination causes the relay to discard subsequent output while the child runs. A producer that runs forever still needs a stop signal.
