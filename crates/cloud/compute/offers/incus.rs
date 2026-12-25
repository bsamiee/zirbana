use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::future;
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::Deserialize;
use zirbana_accounts::ProviderError;
use zirbana_accounts::incus::{Client, Project};

use super::{Availability, Catalog, HostResources, Location, LocationKind, Offer};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::incus::PROVIDER;
use crate::quotas::incus::usage;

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

#[derive(Deserialize)]
struct Server {
    environment: Environment,
}

#[derive(Deserialize)]
struct Environment {
    kernel_architecture: String,
    server_clustered: bool,
}

#[derive(Deserialize)]
struct Member {
    architecture: String,
    status: String,
    config: Option<BTreeMap<String, String>>,
}

impl Member {
    fn is_candidate(&self) -> bool { self.status == "Online" && self.config.as_ref().and_then(|config| config.get("scheduler.instance")).is_none_or(|rule| rule == "all") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    async fn offers(&self, size: Option<&Size>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        match size.map(|size| size.limits(PROVIDER)).transpose()? {
            None => Ok(Vec::new()),
            Some((cpus, memory_bytes)) => {
                let sized = Hardware { vcpus: cpus.map(NonZero::get), memory_bytes: memory_bytes.map(NonZero::get), ..Hardware::default() };
                Ok(vec![offered(&self.client, sized, at).await])
            }
        }
    }
}

async fn offered(client: &Client, sized: Hardware, at: Timestamp) -> Offer {
    let (host, project, architectures) = future::join3(client.read::<Resources>(&["resources"], &[]), usage(client), architectures(client)).await;
    let is_closed = matches!(project, Ok(None)) || architectures.as_ref().is_ok_and(Vec::is_empty);
    let availability = if is_closed { Availability::Unavailable } else { Availability::Unknown };
    let warnings = [host.as_ref().err(), project.as_ref().err(), architectures.as_ref().err()].into_iter().flatten().map(ToString::to_string).collect();
    let host_resources = host.ok().map(|host| HostResources {
        architecture: host.cpu.architecture,
        cpu_threads: host.cpu.total,
        gpus: host.gpu.map(|gpu| gpu.total),
        memory_bytes: host.memory.total,
        used_memory_bytes: host.memory.used,
        observed: at,
    });
    Offer {
        provider: PROVIDER,
        name: client.project().to_owned(),
        hardware: Hardware { architectures: architectures.unwrap_or_default(), ..sized },
        host_resources,
        storage: None,
        locations: [Location { kind: LocationKind::Project, id: client.project().to_owned(), availability }].into(),
        warnings,
        ..
    }
}

async fn architectures(client: &Client) -> Result<Vec<Arch>, ProviderError> {
    let Environment { kernel_architecture, server_clustered } = client.read::<Server>(&[], &[]).await?.environment;
    let names = if server_clustered {
        let members = client.read::<Vec<Member>>(&["cluster", "members"], &[("recursion", "1")]).await?;
        members.into_iter().filter(Member::is_candidate).map(|member| member.architecture).collect()
    } else {
        vec![kernel_architecture]
    };
    Ok(names.iter().unique().map(|name| architecture(name)).collect())
}
