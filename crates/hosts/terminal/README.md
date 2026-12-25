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

`standard_streams::Reader` and `standard_streams::Writer` wrap standard streams or borrowed file descriptors. Pipes, sockets and terminals use Tokio readiness, so a read or write can be cancelled. Regular files, unpollable devices and named pipes on macOS read on the blocking pool, where a started read finishes after cancellation, and files take a write directly. Adapters reopen terminals, and pipes on Linux, so other processes keep their blocking status. Other shared descriptors return to it when the last adapter of the same file drops, or when a panic aborts the process. `SIGKILL` can leave them changed.

`capture::Capture` is a writer that keeps the first and the last 512 KiB of long output, or another limit for each end.

## [02]-[INTERACTIVE_SESSIONS]

`console::Console` joins local streams to a remote program. `Console::interact` sends local input, shuts the input down at its end, and keeps returning output until the transport completes. A broken pipe closes its own destination alone. The resize callback receives the dimensions at the start, after each window change and when the process resumes.

`Console` gives the terminal back when the relay returns, fails or is dropped. A session that broke also leaves the alternate screen, mouse reports, a hidden cursor and keyboard modes of its remote program switched on, so a failed or dropped relay ends them. Outside a console, hold the guard of `raw_mode::Terminal::raw`. `RawGuard::restore` puts the settings back and returns an error, and dropping the guard also ends those modes. A panic gives the terminal back before its message prints, also in a program built with `panic = "abort"`. A background process leaves terminal settings alone and cannot enter raw mode. Killing the process can leave shared settings changed.

## [03]-[PSEUDOTERMINALS]

`pty::run` runs a command with its output on pseudoterminals sized like the caller's and forwards `INT`, `TERM`, `HUP` and `QUIT` that reach this process alone. When a caller's future completes, or `run` is dropped, the command ends at once with every process below it. A process whose parent has already ended is no longer found. After a command that a signal ended, the terminal gets its settings back. `pty::Pty::open` returns the controller and peer for sessions driven by hand, and `Pty::relay` copies output until its future `exited` completes or every process has closed the terminal, following window changes.

Queued bytes are drained at exit, even when a descendant holds the peer open. A child that starts its own process group arranges its own resize notification.

## [04]-[PROCESSES]

`process::Process` is one running command with an input, an output and an exit. `Process::spawn` starts it on this computer, and `zirbana-ssh` returns the same type for a remote command. Write its input and read its output as streams, also from separate tasks through `tokio::io::split`: each half hears its own events and the end of the program. Or call `output` for stdout, stderr and status and `success` for the stdout of a command that must exit with zero. `fail_on_exit_status` reports a failed exit to the reader of a stream. A failure is a `CommandError` holding the command, its status and its stderr. Dropping the process kills it with every process of its group, through `sudo` when it was started so. What a finished command left behind keeps running, and its output is read for one more second. A program that cannot start is named in the error. Input that a program did not read is no failure, as its exit status decides.

`process::line` quotes the words of a command for a message, and `process::is_closed` tells whether an error only means that the other side has gone.

`process::Group` runs a command in its own process group, captures its output and, when interrupted, stops the group: a descendant that still holds the output after the grace period is killed with it. `process::detach` and `process::raise_file_limit` prepare a daemon, and `process::wait_for_signal` completes on the first of the signals it is given.

## [05]-[PROGRAMS]

Feature `program` adds the entry point of a command line tool: `program::run` parses arguments, prints a failure with its source chain and next command, and returns its exit status, also when nobody reads the message. `program::log` writes events to standard error, and `program::Runtime` runs asynchronous work and bounds its shutdown.
