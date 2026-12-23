use core::num::NonZero;

use jiff::Timestamp;
use reqwest::Method;
use serde::Deserialize;
use zirbana_accounts::{Provider, ProviderError};

use super::{Availability, HostResources, Location, LocationKind, Offer};
use crate::hardware::{Hardware, architecture};
use crate::machines::incus::Machines;
use crate::quotas;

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

pub(super) async fn read(machines: &Machines, at: Timestamp) -> Result<Offer, ProviderError> {
    let Machines { client, limits } = machines;
    let (resources, project) = match futures::join!(client.read::<Resources>(client.request(Method::GET, &["resources"])?), quotas::incus::usage(client)) {
        (Err(host_error), Err(project_error)) => {
            return Err(ProviderError::Sdk {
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
        (Ok(_), Ok(None)) => Availability::Unavailable,
        _ => Availability::Unknown,
    };
    let missing_project = (resources.is_err() && matches!(project, Ok(None))).then(|| format!("project {} state was not found", client.project()));
    let (quotas, pending_quotas) = project.as_ref().ok().and_then(Option::as_ref).map_or_default(|usage| quotas::incus::read(client.project(), usage, *limits));
    let warnings = resources.as_ref().err().into_iter().chain(project.as_ref().err()).map(ToString::to_string).chain(missing_project).chain(pending_quotas).collect();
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
            vcpus: limits.cpus.map(NonZero::get),
            memory_bytes: limits.memory_bytes.map(NonZero::get),
            architectures: host_resources.as_ref().map(|host| host.architecture.trim()).filter(|arch| !arch.is_empty()).map(architecture).into_iter().collect(),
            ..Hardware::default()
        },
        quotas,
        host_resources,
        locations: [Location { kind: LocationKind::Project, id: client.project().to_owned(), availability }].into(),
        warnings,
        ..Offer::new(Provider::Incus, client.project().to_owned())
    })
}
