# [TERMINAL]

`zirbana-terminal` runs programs and remote shells on Linux and macOS and shows what a command line tool is doing. Choose how a program receives input, output and signals and when to stop it.

Use the nightly Rust in [`rust-toolchain.toml`](../../../rust-toolchain.toml) and a Tokio runtime with I/O and time enabled.

```toml
[dependencies]
tokio = { version = "1", features = ["process", "time"] }
zirbana-terminal = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

## [01]-[CHOOSE]

| [INDEX] | [CALL]                               | [PROGRAM_GETS]                           | [WHEN_STOPPED]                                    |
| :-----: | :----------------------------------- | :--------------------------------------- | :------------------------------------------------ |
|  [01]   | `process::run`, `Streams::Inherited` | Streams of the caller or of the command  | Killed at once with all processes below it        |
|  [02]   | `process::run`, `Streams::Copied`    | Pipes, copied to writers of the caller   | `TERM` to its process group, `KILL` after `grace` |
|  [03]   | `process::Process`                   | Pipes, which the caller reads and writes | Killed at once with its process group             |
|  [04]   | `console::Console`                   | User's terminal, for a remote program    | Decided by the transport                          |

`run` takes a Tokio `Command`, and `Streams` says who has its input and output. Give pipes to `Streams::Copied` or `Process`, as `Streams::Inherited` reads none. A stop future that is ready beforehand ends `run` before it looks for the program.

Use `Streams::Copied` for a program that needs time to clean up. It sets the process group and the standard streams of the command, writes your input and copies both outputs. On interruption, it drains output until the program exits or `grace` expires and kills any remaining group members. If either writer fails, `run` stops the group and returns the error. When a program ends by itself, its descendants can keep running.

Dropping the future kills the program as a stop does, without waiting for it. If the caller dies, a watchdog sends `TERM` and, after `grace`, `KILL`. It needs `sh` and `sleep`.

- With `Streams::Copied`, the watchdog leads the process group of the program. Processes that leave the group escape its signals
- With `Streams::Inherited`, the program shares your process group, so the [watchdog](process/tree.sh) follows the process tree. It finds processes that changed parents by an unlinked file they all inherit, on Linux in `/proc`, on macOS with `lsof`, `awk` and `ps`
- `Process` has no watchdog

## [02]-[RUN_ON_A_TERMINAL]

This function runs the tests of a workspace as if the user had started them, and stops them after ten minutes.

```rust
use core::time::Duration;

use tokio::process::Command;
use tokio::time::sleep;
use zirbana_terminal::process::{ExitStatus, Streams, run};

async fn test() -> Result<ExitStatus, Box<dyn std::error::Error>> {
    let mut command = Command::new("cargo");
    command.args(["test", "--workspace"]);
    match run(command, Streams::Inherited, Duration::from_secs(10), sleep(Duration::from_mins(10))).await? {
        Ok(status) => Ok(status),
        Err(()) => Err("the tests took longer than ten minutes".into()),
    }
}
```

`run` returns the program's exit status or the value of the stop future if it finishes first. `ExitStatus` distinguishes a program that exits with code 130 from one that dies from `SIGINT`. Both convert to shell status 130.

With inherited streams, the program shares your process group. The controlling terminal sends Ctrl+C and Ctrl+\\ to the foreground group. While you and the program share that foreground group, `run` skips forwarding `INT` and `QUIT` to avoid duplicate delivery. Send either signal directly to the program or the group if you need to interrupt it there. With no controlling terminal, `run` forwards both signals to the program.

- `run` forwards `TERM` to the program. It preserves an inherited choice to ignore `HUP` and avoids repeating a terminal hangup
- Registered signals no longer end your own process after `run`. Wait for them with `signals::wait_for_signal`
- Processes can survive cleanup if they close the descriptor and lose their link to a tracked parent, or run as another user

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

## [06]-[STATUS_LINES]

Feature `status-lines` keeps a changing set of lines at the bottom of the terminal while output scrolls above them.

```toml
[dependencies]
jiff = "1"
zirbana-terminal = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["status-lines"] }
```

```rust
use std::io::{self, Write};
use std::os::fd::AsFd;

use jiff::Timestamp;
use zirbana_terminal::status_lines::{Amount, Status, StatusLines, Unit};

fn download() -> Result<(), Box<dyn std::error::Error>> {
    let lines = StatusLines::open(io::stderr().as_fd())?;
    let mut log = lines.writer(io::stderr().as_fd(), "mirror | ")?;
    let since = Timestamp::now();
    for done in [0, 4 << 20, 8 << 20] {
        let amount = Some(Amount { done, total: Some(8 << 20), unit: Unit::Bytes });
        lines.show([Status { subject: "archive", step: "downloads", amount, since }]);
        writeln!(log, "received {done} bytes")?;
    }
    Ok(())
}
```

`show` replaces the whole set, so derive it from your own state after each change. Subjects and steps are any types with `Display`. A line has the time since its step began and is cut to the width of the terminal. When the terminal has too few rows, the last line counts the ones left out. Changes appear within 100 ms, a new size of the terminal within a second.

`writer` returns a stream for one program or log. It takes standard or Tokio writes, holds an incomplete line until its end arrives and puts your prefix before each line. Clone it to give `program::log` a writer per event. A program's colors stay with its own lines, and `NO_COLOR` removes them. Cursor movement is dropped and a progress bar shows its last state.

Only the thread of the status lines writes to the terminal, so no program waits when it stands still. Of the output that piles up, the first and last 512 KiB remain.

Without a terminal, `show` prints nothing and writers pass each line on as the program printed it. No program waits for the reader of a pipe: lines stay in memory until they are read, and dropping `StatusLines` waits for that. Write what must reach a log file through a writer. `TERM=dumb` stands for a terminal without status lines and colors.

- Hold the guard of `pause` while a child or a prompt has the terminal. Later output follows once you drop the guard, which can outlive its status lines
- Ctrl+Z clears the lines before the program stops, and they return once it runs in the foreground again. A panic message prints in their place
- Dropping `StatusLines` prints what is left and clears the lines. Writers keep working
- Drop the status lines before you open others, as each process has one set. Text a user types shows over the first line until the next change

## [07]-[TOOLS]

Feature `program` adds `program::run`, the `main` of a command line tool. It parses arguments with `clap`, prints an error with its causes and the next command, and returns an exit status of `sysexits`.
