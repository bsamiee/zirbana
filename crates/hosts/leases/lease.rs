use core::{num::NonZero, str::FromStr};
use std::{collections::BTreeMap, os::unix::process::parent_id, process, sync::Arc};

use rustix::process::getpgrp;
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::LeaseError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [KEYS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::AsRef, derive_more::Display, serde_with::DeserializeFromStr, serde_with::SerializeDisplay)]
#[as_ref(str)]
pub struct LeaseKey(Arc<str>);

impl LeaseKey {
    pub fn try_new(text: impl AsRef<str>) -> Result<Self, LeaseError> {
        let value = text.as_ref();
        (!value.is_empty() && !value.chars().any(char::is_control)).then(|| Self(Arc::from(value))).ok_or_else(|| LeaseError::InvalidKey { value: value.to_owned() })
    }

    pub fn of_this_process() -> Result<Self, LeaseError> { Self::try_new(process_identity(Pid::from_u32(process::id()))?.0) }

    pub fn of_caller() -> Result<Self, LeaseError> {
        let (parent, caller_pid) = process_identity(Pid::from_u32(parent_id()))?;
        let caller = caller_pid.map_or(Ok(parent), |pid| process_identity(pid).map(|(caller, _)| caller))?;
        Self::try_new(format!("{caller}-{}", getpgrp().as_raw_nonzero()))
    }
}

impl FromStr for LeaseKey {
    type Err = LeaseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> { Self::try_new(text) }
}

// --- [SHARED_LEASES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Status {
    pub connections: usize,
    pub leases: BTreeMap<LeaseKey, LeaseState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LeaseState {
    Held { holders: usize, expires_in_ms: Option<u64> },
    Grace { expires_in_ms: Option<u64> },
    Queued { waiters: usize },
    Cleaning { waiters: usize },
    Failed { attempts: u32, reason: String },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseMode {
    #[default]
    Grace,
    Immediate,
    Timed,
}

// --- [EXCLUSIVE_LEASES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display)]
pub struct Handle(pub(crate) NonZero<u64>);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    #[default]
    Shared,
    #[serde(rename = "own")]
    Exclusive,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseRequest<R> {
    pub request: R,
    #[serde(default)]
    pub instance: Isolation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Lease<V> {
    pub handle: Handle,
    pub values: V,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn process_identity(pid: Pid) -> Result<(String, Option<Pid>), LeaseError> {
    let read = || -> Result<_, Option<sysinfo::Error>> {
        let mut system = System::new()?;
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing());
        let process = system.process(pid).filter(|process| process.start_time() > 0).ok_or(None::<sysinfo::Error>)?;
        let start = cfg_select! {
            target_os = "linux" =>
                format!("{}-{}", process.start_time().saturating_sub(System::boot_time()?), std::os::unix::fs::MetadataExt::ino(&fs_err::metadata("/proc/self/ns/pid").map_err(sysinfo::Error::from)?)),
            _ => process.start_time().to_string(),
        };
        Ok((format!("{pid}-{start}"), process.parent()))
    };
    read().map_err(|source| LeaseError::Process { pid: pid.as_u32(), source })
}
