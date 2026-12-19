mod emit;
mod exec;
mod plan;
mod session;
mod tend;
mod unlock;

use core::time::Duration;
use std::fs::File;
use std::io::{self, ErrorKind, Seek};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Output};
use std::thread;

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::time::Instant;

// --- [PROCESSES] -----------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(20);

struct Group(Pid);

impl Drop for Group {
    fn drop(&mut self) { kill_process_group(self.0, Signal::KILL).unwrap_or_default(); }
}

struct Process {
    child: Child,
    group: Option<Group>,
    stdout: Option<File>,
    stderr: File,
}

impl Process {
    fn start(command: &mut Command, stdout: Option<File>) -> io::Result<Self> { Self::spawn(command, stdout, true) }

    fn session(command: &mut Command) -> io::Result<Self> { Self::spawn(command, None, false) }

    fn spawn(command: &mut Command, stdout: Option<File>, grouped: bool) -> io::Result<Self> {
        let stderr = tempfile::tempfile()?;
        if let Some(file) = &stdout {
            command.stdout(file.try_clone()?);
        }
        if grouped {
            command.process_group(0);
        }
        let child = command.stderr(stderr.try_clone()?).spawn()?;
        let group = grouped.then(|| Group(Pid::from_child(&child)));
        Ok(Self { child, group, stdout, stderr })
    }

    fn wait(&mut self) -> io::Result<ExitStatus> { until(|| self.child.try_wait(), "command to exit") }

    fn output(&mut self) -> io::Result<Output> {
        let status = self.wait()?;
        let read = |file: &mut File| -> io::Result<Vec<u8>> {
            file.rewind()?;
            let mut bytes = Vec::new();
            io::copy(file, &mut bytes)?;
            Ok(bytes)
        };
        let stdout = self.stdout.as_mut().map(read).transpose()?.unwrap_or_default();
        Ok(Output { status, stdout, stderr: read(&mut self.stderr)? })
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        match self.group.take() {
            Some(group) => drop(group),
            None => drop(self.child.kill()),
        }
        drop(self.child.wait());
    }
}

// --- [SOCKETS] -------------------------------------------------------------------------

fn bounded(connection: UnixStream) -> io::Result<UnixStream> {
    connection.set_nonblocking(false)?;
    connection.set_read_timeout(Some(DEADLINE))?;
    connection.set_write_timeout(Some(DEADLINE))?;
    Ok(connection)
}

fn accepted(listener: &UnixListener) -> io::Result<UnixStream> {
    let next = || match listener.accept() {
        Ok((connection, _)) => bounded(connection).map(Some),
        Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error),
    };
    until(next, "a connection")
}

fn until<T>(mut observe: impl FnMut() -> io::Result<Option<T>>, awaited: &str) -> io::Result<T> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        match observe()? {
            Some(seen) => return Ok(seen),
            None if Instant::now() >= deadline => return Err(io::Error::new(ErrorKind::TimedOut, format!("waiting for {awaited}"))),
            None => thread::sleep(Duration::from_millis(5)),
        }
    }
}
