use core::{future::ready, iter, num::NonZero};
use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future;
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::Deserialize;
use zirbana_accounts::incus::{Member, MemberStatus, PROVIDER, Project};
use zirbana_accounts::quotas::{Quota, QuotaScope, ServiceLimit, ServiceLimits};
use zirbana_accounts::{Location, ProviderError, Refusal, Scope};
use zirbana_costs::{Gap, Partial, quotes::Quote};

use super::{Availability, Catalog, HostResources, Offer, Order, Place};
use crate::hardware::{Hardware, architecture};
use crate::machines::MachineOrder;

// --- [VALUES] --------------------------------------------------------------------------

const UNPRICED: Refusal = Refusal::Unsupported("Incus states no price for it");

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
    total: u32,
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
    async fn offers(&self, machine: Option<&MachineOrder>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let Some(machine) = machine else { return Ok(Vec::new()) };
        let (Self { client, member, .. }, (cpus, memory_bytes)) = (self, machine.size.limits(PROVIDER)?);
        let member = member.as_deref().map(|member| ("target", member));
        let (host, usage, architectures) = future::join3(client.get::<Resources>(["resources"], member.as_slice()), usage(self), architectures(self, member)).await;
        let is_closed = matches!(usage, Ok(None)) || architectures.as_ref().is_ok_and(Vec::is_empty);
        let availability = if is_closed { Availability::Unavailable } else { Availability::Unknown };
        let gaps = [host.as_ref().err(), usage.as_ref().err(), architectures.as_ref().err()].into_iter().flatten().map(Gap::from).collect();
        let host_resources = host.ok().map(|Resources { cpu, memory, gpu }| HostResources {
            hardware: Hardware { vcpus: Some(cpu.total), memory_bytes: Some(memory.total), gpus: gpu.map(|gpu| gpu.total), architectures: vec![architecture(&cpu.architecture)], .. },
            used_memory_bytes: memory.used,
            observed: at,
        });
        Ok(vec![Offer {
            provider: PROVIDER,
            name: self.name().into_owned(),
            hardware: Hardware { vcpus: cpus.map(NonZero::get), memory_bytes: memory_bytes.map(NonZero::get), architectures: architectures.unwrap_or_default(), .. },
            host_resources,
            storage: None,
            locations: [Place { location: Location::default(), availability, .. }].into(),
            estimate: Gap::from(PROVIDER.refuse(self.name(), UNPRICED)).into(),
            gaps,
            ..
        }])
    }

    async fn quotas(&self, machine: &MachineOrder, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
        let (cpus, memory_bytes) = machine.size.limits(PROVIDER)?;
        let own = [("instances", Some(1)), ("virtual-machines", Some(1)), ("cpu", cpus.map(|count| count.get().into())), ("memory", memory_bytes.map(NonZero::get))];
        limited(self, own, machine.boot.bytes.map(NonZero::get), at).await
    }

    async fn quote<'order>(&'order self, order: &'order Order<'_>, at: Timestamp) -> Result<Quote<'order>, ProviderError> {
        let unpriced = ready(Gap::from(PROVIDER.refuse(order, UNPRICED)));
        Ok(match order {
            Order::Disk(disk) => Quote::new(unpriced, limited(self, [], Some(disk.added_bytes()), at)),
            Order::Snapshot | Order::Image | Order::PublicAddress | Order::Address(_) => Quote::new(unpriced, ready(None::<Quota>)),
        })
    }
}

async fn limited(project: &Project, own: impl IntoIterator<Item = (&'static str, Option<u64>)>, disk_bytes: Option<u64>, observed: Timestamp) -> Result<Partial<Quota>, ProviderError> {
    let name = project.name();
    let limits = usage(project).await?.ok_or_else(|| PROVIDER.refuse(&name, Refusal::Absent))?;
    let limits = limits.into_iter().filter(|(_, resource)| resource.is_limited());
    let limits = limits.map(|(name, ProjectResource { limit, usage })| (name, ServiceLimit { value: limit.try_into().ok(), used: Some(usage) })).collect();
    let account = project.account().await?.ok_or_else(|| ProviderError::incomplete(PROVIDER, name))?;
    let limits = ServiceLimits { scope: QuotaScope { provider: PROVIDER, account, region: None }, limits: Arc::new(limits), observed };
    let pool = project.pool.as_ref().map(|pool| format!("disk.{pool}"));
    let disks = iter::once("disk").chain(pool.as_deref()).map(|name| (name, disk_bytes));
    let counted = |(name, required): (&str, Option<u64>)| limits.find(name, required);
    Ok(own.into_iter().filter_map(counted).chain(disks.filter_map(counted)).collect())
}

async fn usage(project: &Project) -> Result<Option<BTreeMap<String, ProjectResource>>, ProviderError> {
    #[derive(Deserialize)]
    struct State {
        resources: BTreeMap<String, ProjectResource>,
    }
    project.client.find::<State>(["projects", &project.name(), "state"]).await.map(|state| state.map(|state| state.resources))
}

async fn architectures(project: &Project, member: Option<(&str, &str)>) -> Result<Vec<Arch>, ProviderError> {
    let Environment { kernel_architecture, server_clustered } = project.client.get::<Server>([], member.as_slice()).await?.environment;
    let names = if server_clustered && member.is_none() {
        let is_open = |node: &Member| node.status == MemberStatus::Online && node.config.iter().flatten().all(|(key, rule)| key != "scheduler.instance" || rule == "all");
        project.members().await?.into_iter().filter(is_open).map(|node| node.architecture).collect()
    } else {
        vec![kernel_architecture]
    };
    Ok(names.iter().unique().map(|name| architecture(name)).collect())
}
