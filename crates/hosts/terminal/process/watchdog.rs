use core::{fmt::NumBuffer, mem::DropGuard, pin::Pin, time::Duration};
use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::{path::Path, process::Stdio, sync::Arc};

use rustix::io::{Errno, dup2, fcntl_dupfd_cloexec, retry_on_intr, write};
use rustix::process::{Pid, getpid};
use tokio::process::{Child, Command};
use tokio::task::spawn_blocking;

use super::{foreground::TREE_SCRIPT, group::GROUP_SCRIPT, spawn_child};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) enum Scope {
    Tree,
    Group,
}

impl Scope {
    pub(super) async fn launch<Reason>(
        self,
        program: &OsStr,
        configure: impl FnOnce(&mut Command),
        grace: Duration,
        stopped: Pin<&mut impl Future<Output = Reason>>,
    ) -> io::Result<Result<(Watchdog, Child), Reason>> {
        let (registrations, writer) = io::pipe()?;
        let (requests, control) = io::pipe()?;
        let mut supervisor = Command::new("sh");
        let seconds = format!("{}.{:09}", grace.as_secs(), grace.subsec_nanos());
        supervisor.current_dir("/").process_group(0).stdin(registrations).stdout(requests);
        let (control, mut marker) = match self {
            Self::Tree => {
                let file = tempfile::tempfile()?;
                let control = fcntl_dupfd_cloexec(control, 10)?;
                supervisor.args(["-c", TREE_SCRIPT, "sh", &seconds]).arg(control.as_raw_fd().to_string()).arg(getpid().to_string()).stderr(file.try_clone()?);
                #[cfg(target_os = "macos")]
                {
                    let stat = rustix::fs::fstat(&file)?;
                    supervisor.arg(format!("0x{:x}", stat.st_dev)).arg(stat.st_ino.to_string());
                }
                (control, Some(OwnedFd::from(file)))
            }
            Self::Group => {
                supervisor.args(["-c", GROUP_SCRIPT, "sh", &seconds]).stderr(Stdio::null());
                (control.into(), None)
            }
        };
        let mut command = Command::new(program);
        let endpoint = Arc::new(control);
        let parent = Arc::downgrade(&endpoint);
        let mut registration = (parent.clone(), Some((endpoint, writer)));
        let register = move || {
            let (_, endpoints) = &mut registration;
            let (inherited, mut pipe) = endpoints.take().ok_or(Errno::PIPE)?;
            let mut descriptor = Arc::into_inner(inherited).ok_or(Errno::PIPE)?;
            if let Some(file) = &mut marker {
                dup2(&*file, &mut descriptor)?;
                *file = descriptor;
            }
            pipe.write_all(getpid().as_raw_pid().format_into(&mut NumBuffer::new()).as_bytes())?;
            pipe.write_all(b"\n")
        };
        #[expect(unsafe_code, reason = "The child uses atomics, stack storage, dup2, getpid, write and close. The weak reference prevents deallocation.")]
        unsafe {
            command.pre_exec(register)
        };
        configure(&mut command);
        (parent.strong_count() > 0).ok_or(Errno::INVAL)?;
        let is_elevated = elevated(&command);
        let mut process = spawn_child(supervisor.args(is_elevated.then_some(["sudo", "-n"]).into_iter().flatten()))?;
        drop(supervisor);
        let leader = process.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or(Errno::PIPE)?;
        if matches!(self, Self::Group) {
            command.process_group(leader.as_raw_pid());
        }
        let mut launching = spawn_blocking(move || (spawn_child(command.kill_on_drop(true)), command));
        let aborting = DropGuard::new(launching.abort_handle(), |task| {
            if let Some(request) = parent.upgrade() {
                cancel(&request);
            }
            task.abort();
        });
        let (launched, configured) = tokio::select! {
            biased;
            result = &mut launching => result?,
            reason = stopped => {
                drop(aborting);
                if let Ok((Ok(mut child), _)) = launching.await {
                    drop(child.kill().await);
                }
                drop(process.wait().await);
                return Ok(Err(reason));
            }
        };
        drop(DropGuard::dismiss(aborting));
        let watchdog = Watchdog { process, control: parent.upgrade().ok_or(Errno::PIPE)?, leader, is_elevated };
        drop(configured);
        match launched {
            Ok(child) => Ok(Ok((watchdog, child))),
            Err(error) => {
                drop(watchdog.stop().await);
                Err(error)
            }
        }
    }
}

pub(super) struct Watchdog {
    process: Child,
    control: Arc<OwnedFd>,
    pub(super) leader: Pid,
    pub(super) is_elevated: bool,
}

impl Watchdog {
    pub(super) async fn stop(mut self) -> io::Result<()> {
        cancel(&self.control);
        self.process.wait().await.map(drop)
    }

    pub(super) async fn close(mut self) -> io::Result<()> { self.process.kill().await }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        if self.process.id().is_some() {
            cancel(&self.control);
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn cancel(control: &OwnedFd) { _ = retry_on_intr(|| write(control, b"\n")); }

pub(super) fn elevated(command: &Command) -> bool { Path::new(command.as_std().get_program()).ends_with("sudo") }
