use core::num::NonZero;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, stream};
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

#[derive(Debug, Clone, Deserialize)]
struct Resources {
    cpu: CpuResources,
    memory: MemoryResources,
    gpu: Option<GpuResources>,
}

#[derive(Debug, Clone, Deserialize)]
struct CpuResources {
    architecture: String,
    total: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct GpuResources {
    total: u32,
}

#[derive(Debug, Clone, Deserialize)]
struct MemoryResources {
    total: u64,
    used: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    fn offers(&self, _: Timestamp) -> BoxStream<'_, Result<Offer, ProviderError>> { stream::empty().boxed() }

    async fn quotas(&self, size: &Size, _: Timestamp) -> Result<(Vec<Quota>, Vec<String>), ProviderError> {
        let usage = quotas::incus::usage(&self.client).await?;
        Ok(usage.map_or_default(|usage| quotas::incus::read(self.client.project(), &usage, size)))
    }

    async fn offer(&self, size: &Size, at: Timestamp) -> Result<Offer, ProviderError> {
        let client = &self.client;
        let (cpus, memory_bytes) = match size {
            Size::Limits { cpus, memory_bytes } => (*cpus, *memory_bytes),
            Size::Named(name) => return Err(PROVIDER.refuse(name, Refusal::Unsupported("Incus sizes an instance by its limits"))),
        };
        let (resources, project) = match futures::join!(client.read::<Resources>(&["resources"], &[]), quotas::incus::usage(client)) {
            (Err(host_error), Err(project_error)) => {
                return Err(ProviderError::Sdk {
                    provider: PROVIDER,
                    operation: "observe Incus capacity",
                    status: host_error.status().or_else(|| project_error.status()),
                    after: None,
                    code: None,
                    source: format!("{host_error}; {project_error}").into(),
                });
            }
            pair => pair,
        };
        let availability = match (&resources, &project) {
            (Ok(_), Ok(None)) => Availability::Unavailable,
            _ => Availability::Unknown,
        };
        let missing_project = (resources.is_err() && matches!(project, Ok(None))).then(|| format!("project {} state was not found", client.project()));
        let warnings = resources.as_ref().err().into_iter().chain(project.as_ref().err()).map(ToString::to_string).chain(missing_project).collect();
        let host_resources = resources.ok().map(|host| HostResources {
            architecture: host.cpu.architecture,
            cpu_threads: host.cpu.total,
            gpus: host.gpu.map(|gpu| gpu.total),
            memory_bytes: host.memory.total,
            used_memory_bytes: host.memory.used,
            observed: at,
        });
        Ok(Offer {
            hardware: Hardware {
                vcpus: cpus.map(NonZero::get),
                memory_bytes: memory_bytes.map(NonZero::get),
                architectures: host_resources.as_ref().map(|host| host.architecture.trim()).filter(|arch| !arch.is_empty()).map(architecture).into_iter().collect(),
                ..Hardware::default()
            },
            host_resources,
            locations: [Location { kind: LocationKind::Project, id: client.project().to_owned(), availability }].into(),
            warnings,
            ..Offer::new(PROVIDER, client.project().to_owned())
        })
    }
}
