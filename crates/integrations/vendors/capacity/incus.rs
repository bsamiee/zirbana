use core::num::NonZero;

use itertools::Itertools;
use zirbana_document::provider::incus::Machine;

use super::{Availability, Hardware, HostResources, Location, Offering, Place, Quota, QuotaScope, architecture};
use crate::account::Provider;
use crate::compute::incus::Client;
use crate::error::VendorsError;

pub(super) async fn observe(machine: &Machine, client: &Client, observed: jiff::Timestamp) -> Result<Offering, VendorsError> {
    let (resources, project) = match futures::join!(client.resources(None), client.project_resources()) {
        (Err(host_error), Err(project_error)) => {
            return Err(VendorsError::Sdk {
                provider: Provider::Incus,
                operation: "observe Incus capacity",
                status: host_error.status().or_else(|| project_error.status()),
                code: None,
                source: format!("{host_error}; {project_error}").into(),
            });
        }
        pair => pair,
    };
    let availability = match (&resources, &project) {
        (_, Ok(Some(_))) => Availability::Listed,
        (Ok(_), Ok(None)) => Availability::Unavailable,
        _ => Availability::Unconfirmed,
    };
    let missing_project = (resources.is_err() && matches!(project, Ok(None))).then(|| format!("project {} state was not found", machine.project));
    let scope = QuotaScope { account: machine.project.clone(), region: None };
    let quantities = [
        ("instances", Some(1)),
        ("virtual-machines", Some(1)),
        ("cpu", machine.cpus.map(NonZero::<u64>::from).map(NonZero::get)),
        ("memory", machine.memory_bytes.map(NonZero::get)),
    ];
    let (quotas, pending_quotas): (Vec<_>, Vec<_>) = match project.as_ref().ok().and_then(Option::as_ref) {
        Some(limits) => quantities
            .into_iter()
            .filter_map(|(name, required)| {
                let resource = limits.get(name)?;
                let limit = u64::try_from(resource.limit).ok()?;
                Some(match required {
                    Some(amount) => Ok(Quota { scope: scope.clone(), name: name.to_owned(), used: resource.usage, limit, required: amount }),
                    None => Err(format!("project {name} limit is {}/{limit}, but the machine omits its {name} request", resource.usage)),
                })
            })
            .partition_result(),
        None => (Vec::new(), Vec::new()),
    };
    let unresolved = resources
        .as_ref()
        .err()
        .into_iter()
        .chain(project.as_ref().err())
        .map(ToString::to_string)
        .chain(missing_project)
        .chain(pending_quotas)
        .collect();
    let host_resources = resources.ok().map(|host| HostResources {
        architecture: host.cpu.architecture,
        cpu_threads: host.cpu.total,
        gpus: host.gpu.map(|gpu| gpu.total),
        memory_bytes: host.memory.total,
        used_memory_bytes: host.memory.used,
        observed,
    });
    Ok(Offering {
        hardware: Hardware {
            vcpus: machine.cpus.map(NonZero::get),
            memory_bytes: machine.memory_bytes.map(NonZero::get),
            architectures: host_resources.as_ref().map(|host| host.architecture.trim()).filter(|arch| !arch.is_empty()).map(architecture).into_iter().collect(),
            ..Hardware::default()
        },
        quotas,
        host_resources,
        unresolved,
        places: [Place { location: Location::Project, id: machine.project.clone(), availability }].into(),
        ..Offering::new(Provider::Incus, machine.project.clone())
    })
}
