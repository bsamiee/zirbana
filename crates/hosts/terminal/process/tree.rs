use core::time::Duration;
use std::io;
use std::os::fd::AsRawFd;

use rustix::io::{FdFlags, fcntl_dupfd_cloexec, fcntl_setfd, retry_on_intr, write};
use rustix::process::Pid;
use tokio::process::{Child, Command};

use super::{ExitStatus, pid, spawn, watchdog};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Tree {
    root: Child,
    watchdog: Child,
}

impl Tree {
    pub(super) fn spawn(mut command: Command, grace: Duration) -> io::Result<Self> {
        let file = tempfile::tempfile()?;
        let marker = fcntl_dupfd_cloexec(&file, 10)?;
        let mut supervisor = watchdog(include_str!("tree.sh"), &command, grace);
        supervisor.arg(marker.as_raw_fd().to_string());
        #[cfg(target_os = "macos")]
        {
            let stat = rustix::fs::fstat(&file)?;
            supervisor.arg(format!("0x{:x}", stat.st_dev)).arg(stat.st_ino.to_string())
        };
        let watchdog = spawn(supervisor.stderr(file))?;
        #[expect(unsafe_code, reason = "The child calls fcntl alone, which is safe between fork and exec")]
        unsafe {
            command.pre_exec(move || Ok(fcntl_setfd(&marker, FdFlags::empty())?))
        };
        let root = spawn(&mut command);
        drop(command);
        let tree = Self { root: root?, watchdog };
        tree.root().into_iter().for_each(|id| tree.request(&format!("{id}\n")));
        Ok(tree)
    }

    pub(super) fn root(&self) -> Option<Pid> { pid(&self.root) }

    pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.root.wait().await?;
        self.watchdog.kill().await?;
        Ok(status.into())
    }

    pub(super) async fn kill(mut self) {
        self.request("\n");
        drop(self.watchdog.wait().await);
        drop(self.root.kill().await);
    }

    fn request(&self, line: &str) { self.watchdog.stdin.iter().for_each(|control| _ = retry_on_intr(|| write(control, line.as_bytes()))); }
}

impl Drop for Tree {
    fn drop(&mut self) { self.request("\n"); }
}
