use std::os::unix::process::parent_id;
use std::sync::Arc;

use hmac_sha256::Hash;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::{LeaseError, LeaseKey};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl LeaseKey {
    pub fn of_this_process() -> Result<Self, LeaseError> {
        let pid = std::process::id();
        Self::identify(&mut System::new().map_err(|source| unlisted(pid, Some(source)))?, Pid::from_u32(pid))
    }

    pub fn of_caller() -> Result<Self, LeaseError> {
        let parent = Pid::from_u32(parent_id());
        let mut system = System::new().map_err(|source| unlisted(parent.as_u32(), Some(source)))?;
        let above = |processes: &mut System| {
            processes.refresh_processes_specifics(ProcessesToUpdate::Some(&[parent]), true, ProcessRefreshKind::nothing());
            processes.process(parent).and_then(sysinfo::Process::parent).ok_or_else(|| unlisted(parent.as_u32(), None))
        };
        let caller = above(&mut system)?;
        let key = Self::identify(&mut system, caller)?;
        (above(&mut system)? == caller).then_some(key).ok_or_else(|| unlisted(parent.as_u32(), None))
    }

    fn identify(system: &mut System, pid: Pid) -> Result<Self, LeaseError> {
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing());
        let started_at = system.process(pid).map(sysinfo::Process::start_time).filter(|&start| start > 0).ok_or_else(|| unlisted(pid.as_u32(), None))?;
        let namespace = cfg_select! {
            target_os = "linux" => format!(":{}", fs_err::metadata(format!("/proc/{pid}/ns/pid")).map(|held| std::os::unix::fs::MetadataExt::ino(&held))?),
            _ => String::new(),
        };
        let group = rustix::process::getpgrp().as_raw_pid();
        Ok(Self(Arc::from(hex::encode(Hash::hash(format!("{pid}:{started_at}:{group}{namespace}").as_bytes())))))
    }
}

const fn unlisted(pid: u32, source: Option<sysinfo::Error>) -> LeaseError { LeaseError::Process { pid, source } }
