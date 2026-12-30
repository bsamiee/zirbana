use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::future;
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::Deserialize;
use zirbana_accounts::incus::{Client, Project};
use zirbana_accounts::{ProviderError, Refusal};

use super::{Availability, BootVolume, Catalog, HostResources, Location, LocationKind, Offer, notes};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::incus::PROVIDER;
use crate::quotas::MachineOrder;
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

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    async fn offers(&self, size: Option<&Size>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let Some(size) = size else { return Ok(Vec::new()) };
        let (Self { client, member, .. }, (cpus, memory_bytes)) = (self, size.limits(PROVIDER)?);
        let member = member.as_deref().map(|member| ("target", member));
        let (host, usage, architectures) = future::join3(client.read::<Resources>(&["resources"], member.as_slice()), usage(client), architectures(client, member)).await;
        let is_closed = matches!(usage, Ok(None)) || architectures.as_ref().is_ok_and(Vec::is_empty);
        let availability = if is_closed { Availability::Unavailable } else { Availability::Unknown };
        let notes = notes([host.as_ref().err(), usage.as_ref().err(), architectures.as_ref().err()]);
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
            hardware: Hardware { vcpus: cpus.map(NonZero::get), memory_bytes: memory_bytes.map(NonZero::get), architectures: architectures.unwrap_or_default(), ..Hardware::default() },
            host_resources,
            storage: None,
            locations: [Location { kind: LocationKind::Project, id: client.project().to_owned(), availability }].into(),
            notes,
            ..
        }])
    }

    async fn boot_disk(&self, machine: &MachineOrder<'_>) -> Result<Option<BootVolume>, ProviderError> {
        const UNSIZED: Refusal = Refusal::Unsupported("the project limits disk space. Give the disk a size to compare it with that limit");
        let is_limited = async || {
            let resources = usage(&self.client).await?.unwrap_or_default();
            Ok::<_, ProviderError>(resources.iter().any(|(name, resource)| name.split('.').next() == Some("disk") && resource.is_limited()))
        };
        match machine.boot.bytes {
            Some(bytes) => Ok(Some(BootVolume { bytes, kind: None })),
            None if is_limited().await? => Err(PROVIDER.refuse("the root disk", UNSIZED)),
            None => Ok(None),
        }
    }
}

async fn architectures(client: &Client, member: Option<(&str, &str)>) -> Result<Vec<Arch>, ProviderError> {
    let Environment { kernel_architecture, server_clustered } = client.read::<Server>(&[], member.as_slice()).await?.environment;
    let names = if server_clustered && member.is_none() {
        let members = client.read::<Vec<Member>>(&["cluster", "members"], &[("recursion", "1")]).await?;
        let is_open = |node: &Member| node.status == "Online" && node.config.iter().flatten().all(|(key, rule)| key != "scheduler.instance" || rule == "all");
        members.into_iter().filter(is_open).map(|node| node.architecture).collect()
    } else {
        vec![kernel_architecture]
    };
    Ok(names.iter().unique().map(|name| architecture(name)).collect())
}
