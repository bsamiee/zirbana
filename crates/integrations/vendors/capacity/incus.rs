use core::num::NonZero;

use zirbana_document::provider::incus::Machine;

use super::{Availability, Hardware, HostResources, Location, Offering, Place};
use crate::account::Provider;
use crate::compute::incus::IncusClient;
use crate::error::VendorsError;

pub async fn observe(machine: &Machine, client: &IncusClient) -> Result<Offering, VendorsError> {
    let resources = client.resources(None).await;
    let unresolved = resources.as_ref().err().into_iter().map(ToString::to_string).collect();
    let host_resources = resources.ok().map(|resources| HostResources {
        architecture: resources.cpu.architecture,
        cpu_threads: resources.cpu.total,
        memory_bytes: resources.memory.total,
        used_memory_bytes: resources.memory.used,
        observed: jiff::Timestamp::now(),
    });
    Ok(Offering {
        hardware: Hardware { vcpus: machine.cpus.map(NonZero::get), memory_bytes: machine.memory_bytes.map(NonZero::get), ..Hardware::default() },
        host_resources,
        unresolved,
        places: [Place { id: machine.project.clone(), location: Location::Project, availability: Availability::Listed }].into(),
        ..Offering::new(Provider::Incus, machine.project.clone())
    })
}
