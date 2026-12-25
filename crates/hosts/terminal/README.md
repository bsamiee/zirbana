# [TERMINAL]

`zirbana-terminal` gives interactive command line tools cancellable standard streams, raw mode, pseudoterminals and process groups on Linux and macOS. It needs a nightly Rust toolchain and a Tokio runtime with I/O enabled.

```rust
use std::process::Stdio;

use tokio::process::Command;
use zirbana_terminal::TerminalError;
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::pty::run;

async fn list() -> Result<ExitStatus, TerminalError> {
    let mut command = Command::new("ls");
    command.arg("--color=auto").stdin(Stdio::null());
    match run(command, core::future::pending::<core::convert::Infallible>()).await? {
        Ok(status) => Ok(status),
        Err(never) => match never {},
    }
}
```

## [01]-[STREAMS]

`standard_streams::Reader` and `standard_streams::Writer` wrap standard streams or borrowed file descriptors. Pipes, sockets and pollable terminals use Tokio readiness. Regular files and unpollable devices use Tokio file I/O, where a blocked operation can finish after cancellation. Adapters reopen eligible terminals on macOS and Linux and eligible pipes on Linux, so other processes keep their blocking status. Shared descriptors return to their original status when the last adapter drops.

`capture::Capture` is a writer that keeps the start and the end of long output within a limit, 512 KiB by default.

## [02]-[INTERACTIVE_SESSIONS]

`console::Console` joins local streams to a remote program. `Console::interact` sends local input, shuts the input down at its end, and keeps returning output until the transport completes. A broken pipe closes its own destination alone. The resize callback receives the dimensions at the start, after each window change and when the process resumes.

`Console` restores the terminal when the relay returns or drops. Outside a console, hold the guard of `raw_mode::Terminal::raw` and call `RawGuard::restore` to receive a restoration error. A background process leaves terminal settings alone and cannot enter raw mode. Killing the process can leave shared settings changed.

## [03]-[PSEUDOTERMINALS]

`pty::run` runs a command with its output on pseudoterminals sized like the caller's, forwards interrupts and stops it when a caller's future completes. `pty::Pty::open` returns the controller and peer for sessions driven by hand, and `Pty::relay` copies output until the foreground child exits, following window changes.

Queued bytes are drained at exit, even when a descendant holds the peer open. A child that starts its own process group arranges its own resize notification.

## [04]-[PROCESSES]

`process::Process` is one running command with an input, an output and an exit. `Process::spawn` starts it on this computer, and `zirbana-ssh` returns the same type for a remote command. Write its input and read its output as streams, or call `output` for stdout, stderr and status and `success` for the stdout of a command that must exit with zero. `fail_on_exit_status` reports a failed exit to the reader of a stream. A failure is a `CommandError` holding the command, its status and its stderr. Dropping the process kills it with every process of its group, through `sudo` when it was started so. What a finished command left behind keeps running.

`process::Group` runs a command in its own process group, captures its output and, when interrupted, stops the group: a descendant that still holds the output after the grace period is killed with it. `process::detach` and `process::raise_file_limit` prepare a daemon, and `process::wait_for_signal` completes on the first of the signals it is given.

## [05]-[PROGRAMS]

Feature `program` adds the entry point of a command line tool: `program::run` parses arguments, prints a failure with its source chain and next command, and returns its exit status. `program::log` writes events to standard error, and `program::Runtime` runs asynchronous work and bounds its shutdown.
