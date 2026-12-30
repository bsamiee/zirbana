use core::time::Duration;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::Stdio;

use rustix::fs::fstat;
use rustix::io::{FdFlags, fcntl_dupfd_cloexec, fcntl_setfd, retry_on_intr, write};
use rustix::net::sockopt::set_socket_nosigpipe;
use rustix::path::DecInt;
use rustix::process::{Pid, Signal, getpid, kill_process};
use tokio::process::{Child, Command};

use super::{Sender, pid, spawn};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Supervisor {
    requests: UnixStream,
    watchdog: Child,
    program: Option<Pid>,
}

impl Supervisor {
    pub(super) fn spawn(mut command: Command, grace: Duration) -> io::Result<(Child, Self)> {
        const LOWEST: i32 = 10;
        const STEP: Duration = Duration::from_millis(100);
        let file = tempfile::tempfile()?;
        let (marker, identity) = (fcntl_dupfd_cloexec(&file, LOWEST)?, fstat(&file)?);
        let (requests, incoming) = UnixStream::pair()?;
        set_socket_nosigpipe(&requests, true)?;
        let announcement = fcntl_dupfd_cloexec(&requests, LOWEST)?;
        let mut watchdog = Command::new("sh");
        watchdog.args(["-c", include_str!("watchdog.sh"), "sh", &grace.as_millis().div_ceil(STEP.as_millis()).to_string(), &STEP.as_secs_f64().to_string()]);
        watchdog.args([marker.as_raw_fd().to_string(), format!("0x{:x}", identity.st_dev), identity.st_ino.to_string()]);
        let watchdog = spawn(watchdog.current_dir("/").process_group(0).stdin(OwnedFd::from(incoming)).stdout(Stdio::null()).stderr(file))?;
        #[expect(unsafe_code, reason = "The child makes system calls alone between fork and exec")]
        unsafe {
            command.kill_on_drop(false).pre_exec(move || {
                fcntl_setfd(&marker, FdFlags::empty())?;
                write(&announcement, DecInt::new(getpid().as_raw_pid()).as_bytes())?;
                Ok(write(&announcement, b"\n").map(drop)?)
            })
        };
        let mut supervisor = Self { requests, watchdog, program: None };
        let program = spawn(&mut command)?;
        supervisor.program = pid(&program);
        Ok((program, supervisor))
    }

    fn request(&self, line: &str) { _ = retry_on_intr(|| write(&self.requests, line.as_bytes())); }

    pub(super) fn forward(&self, signal: Signal, sender: Sender) {
        let target = self.program.filter(|&program| !sender.has_reached(program));
        target.map_or(Ok(()), |program| kill_process(program, signal)).unwrap_or_else(|error| tracing::error!(%error, "could not forward a signal to the command"));
    }

    pub(super) fn terminate(&self) { self.request("terminate\n"); }

    pub(super) fn kill(&self) { self.request("kill\n"); }

    pub(super) async fn finish(mut self, mut program: Child) -> io::Result<()> {
        self.request("done\n");
        self.watchdog.wait().await?;
        drop(program.kill().await);
        Ok(())
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) { self.kill(); }
}
