use core::num::NonZero;
use std::os::unix::process::parent_id;

use rustix::process::getpgrp;
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::{LeaseError, LeaseKey};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl LeaseKey {
    pub fn of_this_process() -> Result<Self, LeaseError> { Self::try_new(identity(Pid::from_u32(std::process::id()))?) }

    pub fn of_caller() -> Result<Self, LeaseError> {
        let above = || read(Pid::from_u32(parent_id()), |parent| parent.parent().or(Some(parent.pid())));
        let caller = above()?;
        let key = Self::try_new(format!("{}-{}", identity(caller)?, getpgrp().as_raw_nonzero()))?;
        (above()? == caller).then_some(key).ok_or_else(|| unread(caller, None))
    }
}

fn identity(pid: Pid) -> Result<String, LeaseError> {
    let started = read(pid, |process| NonZero::new(process.start_time()))?;
    let start = cfg_select! {
        target_os = "linux" => format!(
            "{}-{}",
            started.get().saturating_sub(System::boot_time().map_err(|source| unread(pid, Some(source)))?),
            std::os::unix::fs::MetadataExt::ino(&fs_err::metadata("/proc/self/ns/pid").map_err(|source| unread(pid, Some(source.into())))?)
        ),
        _ => started.to_string(),
    };
    Ok(format!("{pid}-{start}"))
}

fn read<T>(pid: Pid, fact: impl FnOnce(&Process) -> Option<T>) -> Result<T, LeaseError> {
    let mut system = System::new().map_err(|source| unread(pid, Some(source)))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing());
    system.process(pid).and_then(fact).ok_or_else(|| unread(pid, None))
}

fn unread(pid: Pid, source: Option<sysinfo::Error>) -> LeaseError { LeaseError::Process { pid: pid.as_u32(), source } }
