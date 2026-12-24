use core::num::NonZero;

use async_trait::async_trait;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::incus::Project;
use zirbana_accounts::{ProviderError, Refusal};

use super::{Availability, Catalog, HostResources, Location, LocationKind, Offer};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::incus::PROVIDER;
use crate::quotas;
use crate::quotas::Quota;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Resources {
    cpu: CpuResources,
    memory: MemoryResources,
    gpu: Option<GpuResources>,
}

#[derive(Deserialize)]
struct CpuResources {
    architecture: String,
    total: u64,
}

#[derive(Deserialize)]
struct GpuResources {
    total: u32,
}

#[derive(Deserialize)]
struct MemoryResources {
    total: u64,
    used: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    async fn quotas(&self, size: &Size, _: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        Ok(quotas::incus::usage(&self.client).await?.map_or_default(|usage| quotas::incus::read(self.client.project(), &usage, size)))
    }

    async fn offers(&self, size: Option<&Size>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let client = &self.client;
        let (cpus, memory_bytes) = match size {
            None => return Ok(Vec::new()),
            Some(Size::Limits { cpus, memory_bytes }) => (*cpus, *memory_bytes),
            Some(Size::Named(name)) => return Err(PROVIDER.refuse(name, Refusal::Unsupported("Incus sizes an instance by its limits"))),
        };
        let (host, project) = futures::join!(client.read::<Resources>(&["resources"], &[]), quotas::incus::usage(client));
        let availability = if matches!(project, Ok(None)) { Availability::Unavailable } else { Availability::Unknown };
        let warnings = host.as_ref().err().into_iter().chain(project.as_ref().err()).map(ToString::to_string).collect();
        let host_resources = host.ok().map(|host| HostResources {
            architecture: host.cpu.architecture,
            cpu_threads: host.cpu.total,
            gpus: host.gpu.map(|gpu| gpu.total),
            memory_bytes: host.memory.total,
            used_memory_bytes: host.memory.used,
            observed: at,
        });
        Ok(vec![Offer {
            provider: PROVIDER,
            name: client.project().to_owned(),
            hardware: Hardware {
                vcpus: cpus.map(NonZero::get),
                memory_bytes: memory_bytes.map(NonZero::get),
                architectures: host_resources.iter().map(|observed| architecture(&observed.architecture)).collect(),
                ..Hardware::default()
            },
            host_resources,
            storage: None,
            locations: [Location { kind: LocationKind::Project, id: client.project().to_owned(), availability }].into(),
            warnings,
            ..
        }])
    }
}
