use core::num::NonZero;
use std::collections::BTreeMap;
use std::{io, thread};

use oci_spec::image::{Arch, Os};
use sysctl::{Ctl, Sysctl};
use sysinfo::{LoadAvg, MemoryRefreshKind, RefreshKind, System};

use super::{Distribution, Host, Memory, decode, unreadable};
use crate::errors::MachineError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn local(host: &str, (operating_system, kernel, architecture): (Os, String, Arch)) -> Host {
    Host {
        architecture,
        operating_system,
        kernel,
        distribution: System::os_version()
            .and_then(|version| Ok(Distribution { id: Some(System::distribution_id()), version: Some(version), name: Some(System::long_os_version()?) }))
            .map_err(unreadable(host, "distribution"))
            .into(),
        boot_id: decode(host, "boot identity", Ctl::new("kern.bootsessionuuid").and_then(|control| control.value_string()).map_err(unreadable(host, "boot identity")), |text| Some(text.into())),
        cpus: thread::available_parallelism().and_then(|count| NonZero::try_from(count).map_err(io::Error::other)).map_err(unreadable(host, "online CPU count")).into(),
        memory: System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()))
            .map_err(unreadable(host, "memory"))
            .and_then(|system| {
                NonZero::new(system.total_memory())
                    .map(|total| Memory { total, available: Some(system.available_memory()).filter(|&available| available > 0) })
                    .ok_or_else(|| MachineError::Malformed { host: host.to_owned(), subject: "memory".to_owned(), source: None })
            })
            .into(),
        load: System::load_average().map(|LoadAvg { one, five, fifteen }| [one, five, fifteen]).map_err(unreadable(host, "load average")).into(),
        pressure: BTreeMap::new(),
    }
}
