use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::future;
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::Deserialize;
use zirbana_accounts::incus::{Client, Member, MemberStatus, Project};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{Location, ProviderError, Refusal, Scope};

use super::{Availability, Catalog, DiskOrder, HostResources, MachineOrder, Offer, Order, Place, notes};
use crate::hardware::{Hardware, architecture};
use crate::machines::incus::PROVIDER;
use crate::quotas::{Limit, Usage};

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
struct ProjectResource {
    limit: i64,
    usage: u64,
}

impl ProjectResource {
    const fn is_limited(&self) -> bool { self.limit >= 0 }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    async fn offers(&self, machine: Option<&MachineOrder<'_>>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let Some(machine) = machine else { return Ok(Vec::new()) };
        let (Self { client, member, .. }, (cpus, memory_bytes)) = (self, machine.size.limits(PROVIDER)?);
        let member = member.as_deref().map(|member| ("target", member));
        let (host, usage, architectures) = future::join3(client.get::<Resources>(["resources"], member.as_slice()), usage(client), architectures(client, member)).await;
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
            locations: [Place { location: Location::default(), availability, .. }].into(),
            notes,
            ..
        }])
    }

    async fn launch_orders(&self, machine: &MachineOrder<'_>) -> Vec<Result<Order<'static>, ProviderError>> {
        const UNSIZED: Refusal = Refusal::Unsupported("the project limits disk space. Give the disk a size to compare it with that limit");
        let Some(bytes) = machine.boot.bytes else {
            let is_disk = |name: &str| name.split('.').next() == Some("disk");
            return match usage(&self.client).await {
                Err(error) => vec![Err(error)],
                Ok(limits) if limits.iter().flatten().any(|(name, resource)| is_disk(name) && resource.is_limited()) => vec![Err(PROVIDER.refuse("the root disk", UNSIZED))],
                Ok(_) => Vec::new(),
            };
        };
        vec![Ok(Order::Disk(DiskOrder { bytes, .. }))]
    }

    async fn quotas(&self, order: &Order<'_>, observed: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let pool = self.pool.as_ref().map(|pool| format!("disk.{pool}"));
        let counts = match order {
            Order::Server(machine) => {
                let (cpus, memory_bytes) = machine.size.limits(PROVIDER)?;
                vec![("instances", Some(1)), ("virtual-machines", Some(1)), ("cpu", cpus.map(|count| count.get().into())), ("memory", memory_bytes.map(NonZero::get))]
            }
            Order::Disk(disk) => iter::once("disk").chain(pool.as_deref()).map(|name| (name, Some(disk.added_bytes()))).collect(),
            Order::Snapshot | Order::Image | Order::PublicAddress | Order::Address(_) => return Ok(Vec::new()),
        };
        let project = self.client.project();
        let limits = usage(&self.client).await?.ok_or_else(|| PROVIDER.refuse(project, Refusal::Absent))?;
        let limits = limits.into_iter().filter(|(_, resource)| resource.is_limited()).map(|(name, resource)| Limit { name, used: Some(resource.usage), most: resource.limit.try_into().ok() });
        let account = self.account().await?.ok_or_else(|| ProviderError::incomplete(PROVIDER, project))?;
        let usage = Usage { scope: QuotaScope { provider: PROVIDER, account, region: None }, limits: limits.collect(), observed };
        Ok(counts.into_iter().filter_map(|(name, required)| usage.find(name, required)).collect())
    }
}

async fn usage(client: &Client) -> Result<Option<BTreeMap<String, ProjectResource>>, ProviderError> {
    #[derive(Deserialize)]
    struct State {
        resources: BTreeMap<String, ProjectResource>,
    }
    client.find::<State>(["projects", client.project(), "state"]).await.map(|state| state.map(|state| state.resources))
}

async fn architectures(client: &Client, member: Option<(&str, &str)>) -> Result<Vec<Arch>, ProviderError> {
    let Environment { kernel_architecture, server_clustered } = client.get::<Server>([], member.as_slice()).await?.environment;
    let names = if server_clustered && member.is_none() {
        let is_open = |node: &Member| node.status == MemberStatus::Online && node.config.iter().flatten().all(|(key, rule)| key != "scheduler.instance" || rule == "all");
        client.members().await?.into_iter().filter(is_open).map(|node| node.architecture).collect()
    } else {
        vec![kernel_architecture]
    };
    Ok(names.iter().unique().map(|name| architecture(name)).collect())
}
