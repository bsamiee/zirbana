# [TERMINAL]

`zirbana-terminal` runs programs and remote shells from a command line tool, on Linux and macOS. Programs get a terminal and the signals of the user, end when you stop them, and leave the terminal of the user as it was.

Programs that use it need nightly Rust and a Tokio runtime with I/O and time enabled.

## [01]-[CHOOSE]

| [INDEX] | [CALL]                    | [PROGRAM_GETS]                           | [WHEN_STOPPED]                                    |
| :-----: | :------------------------ | :--------------------------------------- | :------------------------------------------------ |
|  [01]   | `pty::run`                | Caller's streams, terminals as terminals | Killed at once with all processes below it        |
|  [02]   | `process::Process`        | Pipes, which the caller reads and writes | Killed at once with its process group             |
|  [03]   | `process::Group::capture` | Pipes, copied to writers of the caller   | `TERM` to its process group, `KILL` after `grace` |
|  [04]   | `console::Console`        | User's terminal, for a remote program    | Decided by the transport                          |

Use `Group::capture` for a program that needs time to clean up. When a program ends by itself, the processes it left behind run on. If your own process is killed with `SIGKILL`, nothing stops the program.

## [02]-[RUN_ON_A_TERMINAL]

This function runs the tests of a workspace as if the user had started them, and stops them after ten minutes.

```rust
use core::time::Duration;

use tokio::process::Command;
use tokio::time::sleep;
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::pty::run;

async fn test() -> Result<ExitStatus, Box<dyn std::error::Error>> {
    let mut command = Command::new("cargo");
    command.args(["test", "--workspace"]);
    match run(command, sleep(Duration::from_mins(10))).await? {
        Ok(status) => Ok(status),
        Err(()) => Err("the tests took longer than ten minutes".into()),
    }
}
```

`run` returns the status of the program, or the value of the future if that completes first. Each output that is a terminal becomes a pseudoterminal of its own, and a file or a pipe gets its bytes unchanged. `run` replaces what the `Command` says about both outputs.

- Ctrl+C reaches the program and its children. `TERM` and `HUP` sent to your process reach the program alone
- After the first `run`, these signals no longer end your own process. Wait for them with `process::wait_for_signal`
- Processes whose parent ended survive the kill, and so do those of another user, such as what `sudo` starts

`pty::Pty::open` returns both ends of a pseudoterminal for a session you drive yourself.

## [03]-[RUN_WITH_PIPES]

```rust
use std::io;

use tokio::process::Command;
use zirbana_terminal::process::Process;

async fn revision() -> io::Result<Vec<u8>> {
    let process = Process::spawn(Command::new("git").args(["rev-parse", "HEAD"]))?;
    process.success(tokio::io::empty()).await
}
```

`success` requires exit status 0, and its error holds a `CommandError` with what the program wrote to standard error. `output` returns any status. To talk to a program while it runs, read and write the `Process` as a stream. [`zirbana-ssh`](../ssh/README.md) returns the same `Process` for a command on another host.

- Ctrl+C does not reach these programs, as each has a process group of its own. Drop the `Process` to stop one
- Commands that start with `sudo` are killed through `sudo -n`. If that needs a password, they run on
- Standard error keeps its first and last 512 KiB. Standard output is held whole in memory

## [04]-[INTERACTIVE_SESSIONS]

`Console::stdio` takes the terminal of the user, and `Client::attach` of `zirbana-ssh` joins it to a remote shell. `Console::interact` does the same for a transport of your own.

While a session runs, the terminal is in raw mode. It gets its settings back when the session ends, fails, panics or is dropped. After `SIGKILL` it stays in raw mode, and `reset` in the shell repairs it. `raw_mode::Terminal::raw` sets raw mode without a console.

## [05]-[STREAMS]

`standard_streams::Reader` and `Writer` make standard streams cancellable: a dropped read of a terminal, pipe or socket takes no input. Reads of a file run to their end, and on macOS so do those of a named pipe.

On macOS, other programs that share a pipe, or a socket you write, find it non-blocking until the last adapter drops. `SIGKILL` leaves it so.

## [06]-[TOOLS_AND_DAEMONS]

Feature `program` adds `program::run`, the `main` of a command line tool. It parses arguments with `clap`, prints an error with its causes and the next command, and returns an exit status of `sysexits`.

`process::detach` starts a new session, so a daemon outlives its terminal. Call it in a child process, because it fails in a program that a shell started.
