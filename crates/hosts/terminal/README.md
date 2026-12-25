# [TERMINAL]

`zirbana-terminal` runs programs and remote shells from a command line tool, on Linux and macOS. Programs get a terminal and the signals of the user, end with everything they started when you stop them, and leave the terminal of the user as it was.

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

`run` returns the status of the program, or the value of the future if that completes first and stops the program. The package needs nightly Rust and a Tokio runtime with I/O and time enabled.

## [01]-[CHOOSE]

| [INDEX] | [CALL]                    | [PROGRAM_GETS]                           | [WHEN_STOPPED]                                    |
| :-----: | :------------------------ | :--------------------------------------- | :------------------------------------------------ |
|  [01]   | `pty::run`                | Caller's streams, terminals as terminals | Killed at once with all processes below it        |
|  [02]   | `process::Process`        | Pipes, which the caller reads and writes | Killed at once with its process group             |
|  [03]   | `process::Group::capture` | Pipes, copied to writers of the caller   | `TERM` to its process group, `KILL` after `grace` |
|  [04]   | `console::Console`        | User's terminal, for a remote program    | Decided by the transport                          |

When a program ends by itself, the processes it left behind run on. If your own process is killed with `SIGKILL`, nothing stops the program.

## [02]-[RUN_ON_A_TERMINAL]

`pty::run` hands your standard streams to the program. An output that is a terminal becomes a pseudoterminal of its own, which follows the size of the user's window. A file or a pipe is handed on and gets its bytes unchanged. Settings of the `Command` for both outputs are replaced. Children with a process group of their own are not told of a new size.

| [INDEX] | [EVENT]                                    | [PROGRAM]                                                                      |
| :-----: | :----------------------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Ctrl+C or Ctrl+\ in the terminal           | Gets it from the terminal, as do its children. `run` does not repeat it        |
|  [02]   | `TERM` or `HUP` sent to your process       | Gets it, its children do not                                                   |
|  [03]   | `INT` or `QUIT` sent to your process       | Gets it unless it is in the foreground of a terminal, which is taken for a key |
|  [04]   | Terminal is closed                         | Gets `HUP`. If it handles `HUP` and stays, `run` waits for it                  |
|  [05]   | Terminal is closed, started with `nohup`   | Runs on, as it still ignores `HUP`                                             |
|  [06]   | Your future completes, or `run` is dropped | Killed with every process below it, without a chance to clean up               |

Processes whose parent ended are no longer found and survive the kill. So do processes of another user, such as those `sudo` starts, and an error is logged for them. If the program needs time to end, use `Group::capture`.

After the first `run`, these signals no longer end your own process, as Tokio keeps its handlers. Wait for them with `process::wait_for_signal`, which starts to listen when it is called.

Output that was written before the end is delivered, also when a process left behind still holds the terminal. If a signal ended the program, the user's terminal gets its settings back.

`pty::Pty::open` returns both ends of a pseudoterminal for a session you drive yourself, and `Pty::relay` copies its output.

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

`success` requires exit status 0. Its error holds a `CommandError` with the command, its status and what it wrote to standard error, or to standard output if that was empty. `io::Error::downcast` takes it out, and `Process::map_err` changes to an error type of yours. `output` returns any status. [`zirbana-ssh`](../ssh/README.md) returns the same `Process` for a command on another host.

To talk to a program while it runs, read and write the `Process` as a stream, also from separate tasks through `tokio::io::split`. After `fail_on_exit_status`, the reader gets a failed exit as an error in place of the end of the stream. Standard error is kept with its first and last 512 KiB.

- Programs get a process group of their own, so Ctrl+C does not reach them. Drop the `Process` to stop one
- Commands that start with `sudo` are killed through `sudo -n`, which cannot ask for a password
- Input that the program did not read is no error, as its exit status decides
- When your own input cannot be read to its end, the call fails and the program is killed
- What a process left behind writes after the program ended is not read

`Group::capture` hands standard output and standard error to writers of yours, such as `capture::Capture`, which keeps the beginning and the end of a long output. Like `pty::run`, it returns the status or the reason of the interruption. If that reason is there before the start, the program is not started.

## [04]-[INTERACTIVE_SESSIONS]

`Console::stdio` takes the terminal of the user, and `Client::attach` of `zirbana-ssh` joins it to a remote shell. `Console::interact` does the same for a transport of your own: it sends the input, reports the window size at the start and after each change, and returns when your receiving function does.

While a session runs, the terminal is in raw mode. It gets its settings back when the session ends, fails or is dropped. A panic gives them back too: before its message with `panic = "abort"`, after it otherwise. After a failure, mouse reports, the alternate screen, a hidden cursor and keyboard modes of the remote program are switched off too. `SIGKILL` leaves the terminal in raw mode, and `reset` in the shell repairs it.

`raw_mode::Terminal::raw` does this without a console. It is refused in a background process. Its guard gives the terminal back when dropped, and `RawGuard::restore` also returns an error.

## [05]-[STREAMS]

`standard_streams::Reader` and `Writer` make standard streams cancellable: a dropped read of a terminal, pipe or socket takes no input. A started read of a file runs to its end on the blocking pool, and on macOS so does one of a named pipe.

Other programs that share a terminal, a socket you read or, on Linux, any pipe or socket keep their blocking mode. On macOS, a shared pipe or a socket you write is non-blocking for all of them until the last adapter drops, and `SIGKILL` leaves it so.

## [06]-[TOOLS_AND_DAEMONS]

Feature `program` adds `program::run`, the `main` of a command line tool. It parses arguments with `clap`, prints an error with its causes and the next command, and returns an exit status of `sysexits`: 64 for wrong usage, and for a failure what its type implements in `Failure`. `program::Runtime` bounds how long the end of the process waits for blocking work, such as a started read of standard input.

`process::detach` starts a new session, so a daemon outlives its terminal. It fails in the leader of a process group, which a program started from a shell is. Call it in a child process. `process::raise_file_limit` raises the limit of open files as far as the system allows.
