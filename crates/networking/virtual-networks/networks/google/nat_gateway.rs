use core::future::ready;
use core::num::NonZero;

use async_trait::async_trait;
use futures::future::join_all;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use google_cloud_compute_v1::model::router_nat::{NatIpAllocateOption, SourceSubnetworkIpRangesToNat};
use google_cloud_compute_v1::model::router_nat_subnetwork_to_nat::SourceIpRangesToNat;
use google_cloud_compute_v1::model::routers::PatchRequest;
use google_cloud_compute_v1::model::{self, Router, RouterNat, RouterNatSubnetworkToNat, Subnetwork};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Native, current, last};
use zirbana_accounts::google::{Mutation, Project};
use zirbana_accounts::{Kind, Lookup, Observation, Operation, ProviderError, Refusal, Submission};

use super::{PROVIDER, is_contended, linked, regional};
use crate::networks::{NAME, named, uncontended};
use crate::resources::{NatGateway, Placement, State, TimeoutSeconds, Translation};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for NatGateway {
    type Native = Router;

    const ENDPOINT: &'static str = NAME;
    const MARKS: bool = false;

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Router, ProviderError>> {
        Router::list(project, None).try_filter(|native| ready(!native.nats.is_empty())).boxed()
    }

    fn id(project: &Project, wanted: &Translation<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(regional::<Router>(project, region(project, wanted)?, owner))) }

    async fn observe(project: &Project, native: Router) -> Result<Observation<Self>, ProviderError> {
        let network = linked(native.network.as_deref());
        let place = |subnet: Option<String>| Placement { network: network.clone(), subnet, default_gateway: true };
        let placements = native.nats.iter().flat_map(|nat| match nat.subnetworks.as_slice() {
            [] => vec![place(None)],
            served => served.iter().map(|subnet| place(Some(linked(subnet.name.as_deref())))).collect(),
        });
        let addresses = join_all(native.nats.iter().flat_map(|nat| &nat.nat_ips).map(async |link| {
            let reserved = model::Address::read(project, model::Address::path(project, &project.location, link)?).await?;
            reserved.and_then(|reserved| reserved.address?.parse().ok()).ok_or_else(|| ProviderError::incomplete(PROVIDER, link))
        }));
        let addresses = addresses.await.into_iter().collect::<Result<_, _>>()?;
        let gateway = Self { state: State::Active, size: None, placements: placements.collect(), addresses, timeouts: native.nats.first().map_or_default(timeouts) };
        native.observation(true, gateway)
    }

    async fn create(project: &Project, wanted: Translation<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let served = RouterNatSubnetworkToNat::new().set_name(wanted.subnet).set_source_ip_ranges_to_nat([SourceIpRangesToNat::AllIpRanges]);
        let nat = RouterNat::new().set_name(named(owner)).set_nat_ip_allocate_option(NatIpAllocateOption::AutoOnly);
        let nat = nat.set_source_subnetwork_ip_ranges_to_nat(SourceSubnetworkIpRangesToNat::ListOfSubnetworks).set_subnetworks([served]);
        let nat = translating(nat, &wanted, &reserved(project, &wanted).await?);
        project.insert(regional::<Router>(project, region(project, &wanted)?, owner), Router::new().set_description(owner).set_network(wanted.network).set_nats([nat])).await
    }

    async fn apply(project: &Project, found: &Observation<Self>, wanted: &Translation<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let addresses = reserved(project, wanted).await?;
        let serves = |nat: &RouterNat| nat.subnetworks.is_empty() || nat.subnetworks.iter().any(|subnet| linked(subnet.name.as_deref()) == wanted.subnet);
        let send = async || {
            let (path, native) = current::<Router, _>(project, found).await?;
            let nats = native.nats.into_iter().map(|nat| if serves(&nat) { translating(nat, wanted, &addresses) } else { nat });
            PatchRequest::new().set_region(path.place.name()).set_router(path.name).set_body(Router::new().set_nats(nats)).submit(project).await
        };
        uncontended(is_contended, send).await.map(Some)
    }
}

fn region<'input>(project: &'input Project, wanted: &Translation<'input>) -> Result<&'input str, ProviderError> { Ok(Subnetwork::path(project, &project.location, wanted.subnet)?.place.name()) }

async fn reserved(project: &Project, wanted: &Translation<'_>) -> Result<Vec<String>, ProviderError> {
    let region = region(project, wanted)?;
    let links = wanted.addresses.iter().map(async |ip| {
        let is_held = |native: &model::Address| native.address == Some(ip.to_string()) && last(native.region.as_deref()).as_deref() == Some(region);
        let held = model::Address::list(project, Some(format!("address = \"{ip}\""))).try_filter(|native| ready(is_held(native))).try_next().await?;
        held.and_then(|native| native.self_link).ok_or_else(|| PROVIDER.refuse(ip, Refusal::State("no address of the project in the region of the subnet has it reserved")))
    });
    join_all(links).await.into_iter().collect()
}

fn translating(nat: RouterNat, wanted: &Translation<'_>, addresses: &[String]) -> RouterNat {
    let seconds = |timeout: Option<NonZero<u32>>| timeout.map(|seconds| i32::try_from(seconds.get()).unwrap_or(i32::MAX));
    let TimeoutSeconds { tcp, udp, icmp } = wanted.timeouts.or(timeouts(&nat));
    let nat = nat.set_or_clear_tcp_established_idle_timeout_sec(seconds(tcp)).set_or_clear_udp_idle_timeout_sec(seconds(udp)).set_or_clear_icmp_idle_timeout_sec(seconds(icmp));
    if addresses.is_empty() { nat } else { nat.set_nat_ip_allocate_option(NatIpAllocateOption::ManualOnly).set_nat_ips(addresses) }
}

fn timeouts(nat: &RouterNat) -> TimeoutSeconds {
    let seconds = |timeout: Option<i32>| timeout.and_then(|seconds| NonZero::new(u32::try_from(seconds).ok()?));
    TimeoutSeconds { tcp: seconds(nat.tcp_established_idle_timeout_sec), udp: seconds(nat.udp_idle_timeout_sec), icmp: seconds(nat.icmp_idle_timeout_sec) }
}
