# [TERMINAL]

`zirbana-terminal` runs programs and remote shells on Linux and macOS. Choose how a program receives input, output and signals and when to stop it.

Use the nightly Rust in [`rust-toolchain.toml`](../../../rust-toolchain.toml) and a Tokio runtime with I/O and time enabled.

```toml
[dependencies]
tokio = { version = "1", features = ["process", "time"] }
zirbana-terminal = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

## [01]-[CHOOSE]

| [INDEX] | [CALL]                    | [PROGRAM_GETS]                           | [WHEN_STOPPED]                                    |
| :-----: | :------------------------ | :--------------------------------------- | :------------------------------------------------ |
|  [01]   | `process::run`            | Caller's streams                         | Killed at once with all processes below it        |
|  [02]   | `process::Process`        | Pipes, which the caller reads and writes | Killed at once with its process group             |
|  [03]   | `process::Group::capture` | Pipes, copied to writers of the caller   | `TERM` to its process group, `KILL` after `grace` |
|  [04]   | `console::Console`        | User's terminal, for a remote program    | Decided by the transport                          |

For `run` and `Group::capture`, pass the program name and a closure that configures the supplied Tokio `Command` in place. Leave spawning to the library. Replacing the command discards its watchdog registration. When the stop future is already ready, both operations return its value before installing signal handlers, configuring the command or starting either process.

Both operations configure the command on the calling task and run `Command::spawn` on a blocking worker. They poll the same stop future throughout launch and execution. A stop during launch kills the registered child and waits for it and its watchdog before returning the stop value. Dropping the future requests the same cleanup without waiting.

Use `Group::capture` for a program that needs time to clean up. It sets the process group and standard streams after your closure runs. It copies both output streams while supplying input. On interruption, it drains output until the program exits or `grace` expires and kills any remaining group members. If either writer fails, capture stops the group and returns the error. Dropping the future kills the group immediately. When a program ends by itself, its descendants can keep running.

If the caller dies, a watchdog sends `TERM` to the processes it tracks and `KILL` after `grace`. Both watchdogs use `sh` and `sleep`.

Both operations register the child’s PID and close its copy of the control pipe before your first `pre_exec` callback. The watchdog reads registration and cancellation from separate pipes.

Foreground commands inherit a descriptor for an unlinked file. The watchdog finds processes holding that file at the same descriptor number and follows their children. It repeats the search after `grace` so it can find a process that changed parents and exclude a reused PID. Linux uses `/proc` and the command’s start time in clock ticks. macOS uses `lsof`, `awk` and `pgrep`.

- `Group::capture` starts the command in the watchdog's process group. Processes that leave the group escape group signals
- `Process` and `Group::spawn` have no watchdog

## [02]-[RUN_ON_A_TERMINAL]

This function runs the tests of a workspace as if the user had started them, and stops them after ten minutes.

```rust
use core::time::Duration;

use tokio::process::Command;
use tokio::time::sleep;
use zirbana_terminal::process::{ExitStatus, run};

async fn test() -> Result<ExitStatus, Box<dyn std::error::Error>> {
    let configure = |command: &mut Command| {
        command.args(["test", "--workspace"]);
    };
    match run("cargo", configure, Duration::from_secs(10), sleep(Duration::from_mins(10))).await? {
        Ok(status) => Ok(status),
        Err(()) => Err("the tests took longer than ten minutes".into()),
    }
}
```

`run` returns the program's exit status or the value of the stop future if it finishes first. `ExitStatus` distinguishes a program that exits with code 130 from one that dies from `SIGINT`. Both convert to shell status 130. Completing the stop future or dropping `run` kills the program and its visible descendants immediately.

Programs inherit your standard streams unless you redirect them to files or pipes. For streams you set to `Stdio::piped()`, `run` closes the input pipe and discards output from both pipes until the program exits. Use `Process` to read or write those pipes yourself.

By default the program shares your process group. The controlling terminal sends Ctrl+C and Ctrl+\\ to the foreground group. While you and the program share that foreground group, `run` skips forwarding `INT` and `QUIT` to avoid duplicate delivery. Send either signal directly to the program or the group if you need to interrupt it there. With no controlling terminal, `run` forwards both signals to the program.

- `run` forwards `TERM` to the program. It preserves an inherited choice to ignore `HUP` and avoids repeating a terminal hangup
- Registered signals no longer end your own process after `run`. Wait for them with `process::wait_for_signal`
- Processes can survive cleanup if they close the descriptor and lose their link to a tracked parent, or run as another user

`pty::Pty::open` returns both ends of a pseudoterminal for a session you drive yourself. Write its input through `standard_streams::Writer::from_fd`.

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

While a session runs, the terminal is in raw mode. The console restores its settings when the session ends, fails, panics or is dropped. A successful session returns any error restoring the settings. A failed session keeps its original error. After `SIGKILL` the terminal stays in raw mode, and `reset` in the shell repairs it. `raw_mode::Terminal::raw` sets raw mode without a console. End its guards in reverse order.

## [05]-[STREAMS]

`standard_streams::Reader` and `Writer` make standard streams cancellable: a dropped read of a terminal, pipe or socket takes no input. Reads of a file run to their end, and on macOS so do those of a named pipe or of `/dev/tty`.

Other programs that share a stream keep its blocking mode. If one of them takes the bytes of a shared pipe between the check and the read, that read blocks its thread until more arrive.

## [06]-[TOOLS_AND_DAEMONS]

Feature `program` adds `program::run`, the `main` of a command line tool. It parses arguments with `clap`, prints an error with its causes and the next command, and returns an exit status of `sysexits`.

`process::detach` starts a session without a controlling terminal. Call it in a child before it becomes a process group leader.
