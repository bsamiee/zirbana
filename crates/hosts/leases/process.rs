use std::os::unix::process::parent_id;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::LeaseError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Process {
    pub pid: u32,
    pub started_at: u64,
    pub group: u32,
    pub pid_namespace: Option<u64>,
}

impl Process {
    pub fn current() -> Result<Self, LeaseError> { Self::identify(&mut System::new().map_err(|source| unlisted(std::process::id(), Some(source)))?, Pid::from_u32(std::process::id())) }

    pub fn caller() -> Result<Self, LeaseError> {
        let parent = Pid::from_u32(parent_id());
        let mut system = System::new().map_err(|source| unlisted(parent.as_u32(), Some(source)))?;
        let above = |processes: &mut System| {
            processes.refresh_processes_specifics(ProcessesToUpdate::Some(&[parent]), true, ProcessRefreshKind::nothing());
            processes.process(parent).and_then(sysinfo::Process::parent).ok_or_else(|| unlisted(parent.as_u32(), None))
        };
        let caller = above(&mut system)?;
        let process = Self::identify(&mut system, caller)?;
        (above(&mut system)? == caller).then_some(process).ok_or_else(|| unlisted(parent.as_u32(), None))
    }

    fn identify(system: &mut System, pid: Pid) -> Result<Self, LeaseError> {
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing());
        let started_at = system.process(pid).map(sysinfo::Process::start_time).filter(|&start| start > 0).ok_or_else(|| unlisted(pid.as_u32(), None))?;
        let pid_namespace = cfg_select! {
            target_os = "linux" => Some(fs_err::metadata(format!("/proc/{pid}/ns/pid")).map(|held| std::os::unix::fs::MetadataExt::ino(&held))?),
            _ => None,
        };
        Ok(Self { pid: pid.as_u32(), started_at, group: rustix::process::getpgrp().as_raw_pid().cast_unsigned(), pid_namespace })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn unlisted(pid: u32, source: Option<sysinfo::Error>) -> LeaseError { LeaseError::Process { pid, source } }
