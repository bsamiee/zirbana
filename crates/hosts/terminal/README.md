# [TERMINAL]

`zirbana-terminal` runs programs and remote shells on Linux and macOS and shows what a command line tool is doing. Choose how a program receives input, output and signals and when to stop it.

Use the nightly Rust in [`rust-toolchain.toml`](../../../rust-toolchain.toml) and a Tokio runtime with I/O and time enabled.

```toml
[dependencies]
tokio = { version = "1", features = ["process", "time"] }
zirbana-terminal = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

## [01]-[CHOOSE]

| [INDEX] | [CALL]                          | [PROGRAM_GETS]                                | [WHEN_STOPPED]                                |
| :-----: | :------------------------------ | :-------------------------------------------- | :-------------------------------------------- |
|  [01]   | `process::run` without console  | Streams of the caller or of the command       | `TERM` to all processes, `KILL` after `grace` |
|  [02]   | `process::run` with a `Console` | Pipes, copied from and to the console         | `TERM` to all processes, `KILL` after `grace` |
|  [03]   | `process::Process`              | Pipes, which the caller reads and writes      | `KILL` to its process group at once           |
|  [04]   | `Console::interact`             | Channel of a transport, joined to the console | Decided by the transport                      |

`run` takes a Tokio `Command`. Without a console, the program has your own streams, or those the command states. `Console` holds an input and both outputs of your choice. Local programs, SSH sessions, containers and pods take the same one. A stop future that is ready beforehand ends `run` before it looks for the program.

With a console, `run` gives the program a process group of its own, writes your input and copies both outputs. Without an input, the program reads `/dev/null`. If either writer fails, `run` kills the program and returns the error. After a stop, it copies output until the program has ended or `grace` is over.

### [01.1]-[PROCESSES_BELOW_A_PROGRAM]

Stop a program, and `run` ends every process below it, whatever the program did to detach them.

| [INDEX] | [EVENT]                                     | [PROCESSES_BELOW_THE_PROGRAM]                                  |
| :-----: | :------------------------------------------ | :------------------------------------------------------------- |
|  [01]   | Stop future finishes                        | `TERM`, `KILL` after `grace`. `run` returns once they are gone |
|  [02]   | Future of `run` is dropped, also in `grace` | `KILL` at once. Nobody waits for them                          |
|  [03]   | Your own process is killed                  | `TERM`, `KILL` after `grace`                                   |
|  [04]   | Output of the console fails                 | `KILL` at once. `run` returns the error once they are gone     |
|  [05]   | Program ends by itself                      | They keep running, as after a command in a shell               |

Row 05 lets a command start a daemon on purpose, such as a build server or a database. For a program whose workers must go with it, keep it in the foreground and stop it.

`run` and `Process` start the program below a [supervisor](process/supervisor.rs), a second process of your own program. It lives as long as the program and ends it when you stop, drop it or are killed yourself.

- `Process` ends its process group alone, at once in each of these events. What leaves the group with `setsid` keeps running
- Processes of another user get their signals through `sudo -n`. If that needs a password, they keep running
- Programs that a service manager or container engine starts on request, as with `systemd-run`, are not below yours. End them there

On Linux, the kernel makes the supervisor the parent of each process that loses its own, so daemons stay in reach. The program dies with the supervisor. This needs `/proc` and the system call `close_range` of Linux 5.9. Where a container refuses that call, no program starts and you get an error.

On macOS, the supervisor finds the program, what is below it, and what still has a socket that all of them inherit. Processes that close this socket and lose their parent keep running.

## [02]-[RUN_ON_A_TERMINAL]

This function runs the tests of a workspace as if the user had started them, and stops them after ten minutes.

```rust
use core::time::Duration;

use tokio::process::Command;
use tokio::time::sleep;
use zirbana_terminal::process::{ExitStatus, run};

async fn test() -> Result<ExitStatus, Box<dyn std::error::Error>> {
    let mut command = Command::new("cargo");
    command.args(["test", "--workspace"]);
    match run(command, None, Duration::from_secs(10), sleep(Duration::from_mins(10))).await? {
        Ok(status) => Ok(status),
        Err(()) => Err("the tests took longer than ten minutes".into()),
    }
}
```

`run` returns the program's exit status or the value of the stop future if it finishes first. `ExitStatus` distinguishes a program that exits with code 130 from one that dies from `SIGINT`. Both convert to shell status 130.

Without a console, the program shares your process group. The controlling terminal sends Ctrl+C and Ctrl+\\ to the foreground group. While you and the program share that foreground group, `run` skips forwarding `INT` and `QUIT` to avoid duplicate delivery. Send either signal directly to the program or the group if you need to interrupt it there. With no controlling terminal, `run` forwards both signals to the program.

- `run` forwards `TERM` to the program. It preserves an inherited choice to ignore `HUP` and avoids repeating a terminal hangup
- Registered signals no longer end your own process after `run`. Await `signals::Signals` for the next one, as often as you need

## [03]-[RUN_WITH_PIPES]

```rust
use std::io;

use tokio::process::Command;
use zirbana_terminal::process::Process;

async fn revision() -> io::Result<Vec<u8>> {
    let mut command = Command::new("git");
    command.args(["rev-parse", "HEAD"]);
    Process::spawn(command)?.success(tokio::io::empty()).await
}
```

`success` requires exit status 0, and its error holds a `CommandError` with what the program wrote to standard error. `CommandError::kind` knows the statuses 126 and 127, by which a shell reports a program it may not run or cannot find. `output` returns any status. The error type is yours, if it takes an `io::Error` and a `CommandError`. [`zirbana-ssh`](../ssh/README.md) returns the same `Process` for a command on another host.

To talk to a program while it runs, read and write the `Process` as a stream. It ends in an error unless the program exits with status 0. Read its field `stdout` for the output alone, and ask `output` for the status afterwards.

- Ctrl+C does not reach these programs, as each has a process group of its own. Drop the `Process` to stop one
- Standard error keeps its first and last 512 KiB. Standard output is held whole in memory
- Messages name a program by its whole command line. Give one whose words hold a script or a secret another name with `named`
- `Process::new` makes one for a transport of your own, from the writer of its input and a closure that writes its output

## [04]-[INTERACTIVE_SESSIONS]

`Console::stdio` takes the terminal of the user, and `Client::attach` of `zirbana-ssh` joins it to a remote shell. `Console::interact` does the same for a transport of your own. `Console::relay` writes each frame, an `OutputStream` with its bytes, to that output and stops once a reader has left. On a terminal, it reads on to the end. State `tokio::io::sink()` for an output that nobody needs.

While a session runs, the terminal is in raw mode. The console restores its settings when the session ends, fails, panics or is dropped. A successful session returns any error restoring the settings. A failed session keeps its original error. After `SIGKILL` the terminal stays in raw mode, and `reset` in the shell repairs it. `raw_mode::Terminal::raw` sets raw mode without a console. The terminal stays raw until its last guard ends.

## [05]-[STREAMS]

`standard_streams::Reader` and `Writer` make standard streams cancellable: a dropped read of a terminal, pipe or socket takes no input. Reads of a file run to their end, and on macOS so do those of a named pipe or of `/dev/tty`.

Other programs that share a stream keep its blocking mode. If one of them takes the bytes of a shared pipe between the check and the read, that read blocks its thread until more arrive.

## [06]-[STATUS_LINES]

Feature `status-lines` keeps a changing set of lines at the bottom of the terminal while output scrolls above them.

```toml
[dependencies]
bytesize = "2"
jiff = "1"
zirbana-terminal = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["status-lines"] }
```

```rust
use std::io::{self, Write};
use std::os::fd::AsFd;

use bytesize::ByteSize;
use jiff::Timestamp;
use zirbana_terminal::status_lines::{Status, StatusLines};

fn download() -> Result<(), Box<dyn std::error::Error>> {
    let lines = StatusLines::open(io::stderr().as_fd())?;
    let mut log = lines.writer(io::stderr().as_fd(), "mirror | ")?;
    let since = Timestamp::now();
    for done in [0, 4 << 20, 8 << 20] {
        let amount = Some(format!("{}/8 MiB", ByteSize(done)));
        lines.show([Status { subject: "archive", step: "downloads", amount, since }]);
        writeln!(log, "received {done} bytes")?;
    }
    Ok(())
}
```

`show` replaces the whole set, so derive it from your own state after each change. Subjects, steps and amounts are any types with `Display`. A line has the time since its step began and is cut to the width of the terminal. When the terminal has too few rows, the last line counts the ones left out. Changes appear within 100 ms, a new size of the terminal within a second.

`writer` returns a stream for one program or log. It takes standard or Tokio writes, holds an incomplete line until its end arrives and puts your prefix before each line. Clone it to give `program::log` a writer per event. A program's colors stay with its own lines, and `NO_COLOR` removes them. Cursor movement is dropped and a progress bar shows its last state.

Only the thread of the status lines writes to the terminal, so no program waits when it stands still. Of the output that piles up, the first and last 512 KiB remain.

Without a terminal, `show` prints nothing and writers pass each line on as the program printed it. No program waits for the reader of a pipe: lines stay in memory until they are read, and dropping `StatusLines` waits for that. Each terminal, pipe and file has a thread of its own, so one that stands still delays no other. Write what must reach a log file through a writer. `TERM=dumb` stands for a terminal without status lines and colors.

- Hold the guard of `pause` while a child or a prompt has the terminal. Later output follows once you drop the guard
- Guards of `pause` can outlive their status lines
- Ctrl+Z clears the lines before the program stops, and they return once it runs in the foreground again. A panic message prints in their place
- Dropping `StatusLines` prints what is left and clears the lines. Writers keep working
- Drop the status lines before you open others, as each process has one set. Text a user types shows over the first line until the next change

## [07]-[LOGS]

Feature `logs` reads the output of a program that something else keeps, such as a container engine. `Selection` states the first and the last time, the number of last lines, and whether to follow. Its method `read` gives each `Line` once, whole and with its ending, however often the connection breaks. [`zirbana-docker`](../../containers/docker/README.md#06-progress_and_logs) and [`zirbana-kubernetes`](../../containers/kubernetes/README.md#08-sessions) read theirs this way.

```toml
[dependencies]
futures = "0.3"
jiff = "1"
tokio = { version = "1", features = ["fs"] }
zirbana-terminal = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["logs"] }
```

Implement `Log` for the place your output is in. This one is a file with the time in seconds before each line:

```rust
#![feature(default_field_values)]

use std::io::{self, ErrorKind};
use std::path::PathBuf;

use futures::stream::{self, BoxStream, StreamExt};
use jiff::Timestamp;
use zirbana_terminal::console::OutputStream;
use zirbana_terminal::logs::{Line, Log, Opening, Selection};

struct Journal(PathBuf);

impl Log for Journal {
    type Error = io::Error;

    async fn open(&mut self, opening: Opening, unread: Selection) -> io::Result<Option<BoxStream<'static, io::Result<Line>>>> {
        if opening == Opening::Ended && !unread.follow {
            return Ok(None);
        }
        let written = tokio::fs::read_to_string(&self.0).await?;
        let lines = written.split_inclusive('\n').map(|line| -> io::Result<Line> {
            let (second, text) = line.split_once(' ').ok_or(ErrorKind::InvalidData)?;
            let at = second.parse().ok().and_then(|second| Timestamp::from_second(second).ok()).ok_or(ErrorKind::InvalidData)?;
            Ok(Line { at, stream: OutputStream::Stdout, bytes: text.as_bytes().to_vec() })
        });
        Ok(Some(stream::iter(lines.collect::<Vec<_>>()).boxed()))
    }

    fn is_lost(&self, failure: &io::Error) -> bool { failure.kind() == ErrorKind::Interrupted }
}

fn last_lines(path: PathBuf) -> impl futures::Stream<Item = io::Result<Line>> { Selection { tail: Some(10), .. }.read(Journal(path)) }
```

`read` calls `open` for the first records and again whenever they end, and `Opening` says why:

| [INDEX] | [OPENING] | [BEFORE]                                       | [ANSWER]                                                    |
| :-----: | :-------- | :--------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | `First`   | Nothing was opened                             | Records of the selection                                    |
|  [02]   | `Ended`   | Stream ended by itself, so all it had was read | `None` once the program can print no more, or what is newer |
|  [03]   | `Lost`    | Failure that `is_lost` returned `true` for     | What was open before, also of a program that has ended      |

- `unread` is the selection without what was read. Its `since` is the time of the latest record, and `tail` is there until the first record came
- Give all records from `since` on, those of that very time included, in the order they were written. Earlier records do no harm
- `read` counts the records of that time that it had, and leaves them out
- Records without a line end are parts of a line, and all have the time of the first part
- `read` joins the parts of each stream. Once the stream ends, it gives a last part as it is
- `follow` is `false` in `unread` when nobody follows, or when the time in `until` is over
- Logs end when `open` returns `None`, at the first record after `until` that interrupts no line, and a second after `until` when nothing more comes
- Errors for which `is_lost` returns `false` end the log and are its last item
- Return `false` from `is_lost` until your source answered once, unless a log that was never reached is worth waiting for
- Openings that give nothing new are 10 ms apart at first and a second apart in the end

`Selection::left` is the time until `until` for a log that is followed, and without end for any other.

## [08]-[TOOLS]

Each failure of the library is a `TerminalError` with the operation and its cause. `TerminalError::kind` says what it asks of the caller, in the words of `std::io::ErrorKind`.

Feature `program` adds `program::run`, the `main` of a command line tool. It parses arguments with `clap`, prints an error with its causes and the next command, and returns the exit status your `Failure` names, such as one of `sysexits`. `program::Runtime` starts Tokio on one thread or a pool, and `program::log` sends the events of `tracing` to a writer.

`process::line` quotes the words of a command for a message or a shell. `process::with_group` builds the command that runs yours again in a group the user joined after login, through `sg`.
