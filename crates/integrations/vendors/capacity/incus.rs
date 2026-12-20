use core::num::NonZero;

use zirbana_document::provider::incus::Machine;

use super::{Availability, Hardware, HostResources, Location, Offering, Place, Quota, QuotaScope, architecture};
use crate::account::Provider;
use crate::compute::incus::Client;
use crate::error::VendorsError;

pub(super) async fn observe(machine: &Machine, client: &Client, observed: jiff::Timestamp) -> Result<Offering, VendorsError> {
    let (resources, project) = futures::join!(client.resources(None), client.project_resources());
    let unresolved = resources.as_ref().err().into_iter().chain(project.as_ref().err()).map(ToString::to_string).collect();
    let scope = QuotaScope { account: machine.project.clone(), region: None };
    let quantities = [("virtual-machines", Some(1)), ("cpu", machine.cpus.map(NonZero::<u64>::from).map(NonZero::get)), ("memory", machine.memory_bytes.map(NonZero::get))];
    let quotas = project
        .ok()
        .flatten()
        .into_iter()
        .flat_map(|limits| {
            quantities
                .into_iter()
                .filter_map(|(name, required)| {
                    let resource = limits.get(name)?;
                    Some(Quota { scope: scope.clone(), name: name.to_owned(), used: resource.usage, limit: u64::try_from(resource.limit).ok()?, required: required? })
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let host_resources = resources.ok().map(|resources| HostResources {
        architecture: resources.cpu.architecture,
        cpu_threads: resources.cpu.total,
        gpus: resources.gpu.map(|gpu| gpu.total),
        memory_bytes: resources.memory.total,
        used_memory_bytes: resources.memory.used,
        observed,
    });
    Ok(Offering {
        hardware: Hardware {
            vcpus: machine.cpus.map(NonZero::get),
            memory_bytes: machine.memory_bytes.map(NonZero::get),
            architectures: host_resources.as_ref().map(|host| architecture(&host.architecture)).into_iter().collect(),
            ..Hardware::default()
        },
        quotas,
        host_resources,
        unresolved,
        places: [Place { location: Location::Project, id: machine.project.clone(), availability: Availability::Listed }].into(),
        ..Offering::new(Provider::Incus, machine.project.clone())
    })
}
