use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use tokio::net::lookup_host;
use zirbana::cluster::{Cluster, Distribution};
use zirbana::environment::Environment;
use zirbana::hosting::HostedService;
use zirbana::machine::{Capacity, Machine};
use zirbana::provider;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Origin, Segment};
use zirbana_managed_databases::admission::public_address;
use zirbana_managed_databases::servers::{Capabilities, Source};
use zirbana_placement::dependencies::Relation;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::services::{Hosting, Instance, Share};

use crate::DeploymentError;
use crate::errors::{both, refused};
use crate::machines::connections::Connections;
use crate::machines::hosts::{self, Facts};
use crate::network::Topology;
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::hosts::{Reported, gateways};
use crate::services::postgres::queues::exchange::messaging;
use crate::state::availability::Availability;
use crate::state::release::{Contents, Running};
use crate::state::work::Resource;
use crate::state::work::servers::{AdmittedMachine, HostedServer};
use crate::state::{Identities, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Firewall {
    pub sources: BTreeSet<Source>,
    #[serde(skip)]
    pub machines: BTreeMap<Id<{ Kind::Machine }>, AdmittedMachine> = BTreeMap::new(),
    pub awaited: BTreeSet<Id<{ Kind::Machine }>> = BTreeSet::new(),
}

impl Firewall {
    pub(super) fn settled(&self) -> Option<&BTreeSet<Source>> { self.awaited.is_empty().then_some(&self.sources) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONSUMERS]

pub(super) fn consumers((placement, candidates): (&Placement, &Intent), instance: &Instance<Hosting>, environment: &Environment, state: &Snapshot) -> BTreeSet<ComputeTarget> {
    let shares = instance.shares.iter().flat_map(Share::sources).collect::<BTreeSet<_>>();
    let users = placement.dependencies.connections().filter_map(|(program, source)| shares.contains(source).then_some(program)).collect::<BTreeSet<_>>();
    let consumes = |program: &Address| users.contains(program) || program.parent().is_some_and(|app| users.contains(&app));
    let running = candidates.processes.iter().filter(|run| consumes(&Address::from(&run.process)));
    let processes = running.flat_map(|run| run.on.machines().cloned().map(ComputeTarget::from).chain(run.on.cluster().cloned().map(ComputeTarget::from)));
    let containers = placement.resources.containers.iter().filter(|container| consumes(&Address::from(&container.id))).map(|container| container.on.clone().into());
    let daemons = placement.resources.daemons.iter().filter(|daemon| consumes(&Address::from(&daemon.id))).map(|daemon| daemon.on.clone().into());
    let relayed = placement.dependencies.links().iter().filter(|link| link.relation == Relation::Uses && shares.contains(&link.to)).map(|link| &link.from);
    let relays = shares.iter().copied().chain(relayed).filter_map(|database| placement.relays.get(database)).flatten().cloned().map(ComputeTarget::from);
    let former = state.hosted_server(&instance.address().child(Segment::Runtime)).map_or_default(|server| server.consumers.clone());
    let owing = messaging(&state.services).flat_map(|database| state.services.members(&database.instance)).filter_map(|member| member.machine.cloned()).map(ComputeTarget::from);
    let owing = owing.filter(|machine| former.contains(machine)).collect::<BTreeSet<_>>();
    let returnable = state.released().filter_map(|(_, request)| Some((Contents::work(&request.work)?, Running::read(request)?)));
    let returnable = returnable.filter(|(contents, _)| contents.app.processes().any(|(name, _)| consumes(&Address::from(&contents.app.id).child(Segment::Process(name.clone())))));
    let returnable = returnable.flat_map(|(_, running)| running.images.keys().cloned());
    let present = state.copies().filter(|(owner, ..)| consumes(owner)).map(|(_, on, _)| on.clone()).chain(returnable);
    let is_declared = |target: &ComputeTarget| match target {
        ComputeTarget::Machine(id) => environment.machines.iter().any(|machine| machine.id == *id),
        ComputeTarget::Cluster(id) => environment.clusters.iter().any(|cluster| cluster.id == *id),
    };
    processes.chain(containers).chain(daemons).chain(present).chain(relays).chain(owing).filter(is_declared).collect()
}

impl Snapshot {
    #[must_use]
    pub fn admits(&self, environment: &Environment, server: &Address, host: &Address) -> bool {
        let is_consumer = |configuration: &HostedServer| configuration.lists_machines() && configuration.machines(environment).any(|machine| Address::from(&machine.id) == *host);
        let admitted = || self.outputs::<HostedServer>(server)?.details.machines.iter().find_map(|(machine, admitted)| (Address::from(machine) == *host).then_some(admitted));
        !self.hosted_server(server).is_some_and(is_consumer) || admitted().is_some_and(|admitted| admitted.server.as_ref() == self.object(host).map(|object| &object.identity))
    }
}

impl HostedServer {
    pub(crate) fn address(&self) -> Address { Address::from(Segment::Instance(self.instance.0.clone())).child(Segment::Runtime) }

    fn clusters<'env>(&self, environment: &'env Environment) -> impl Iterator<Item = &'env Cluster> {
        environment.clusters.iter().filter(|cluster| self.consumers.contains(&cluster.id.clone().into()))
    }

    pub(crate) fn machines<'env>(&self, environment: &'env Environment) -> impl Iterator<Item = &'env Machine> {
        let members = self.clusters(environment).flat_map(Cluster::members).collect::<BTreeSet<_>>();
        environment.machines.iter().filter(move |machine| members.contains(&machine.id) || self.consumers.contains(&machine.id.clone().into()))
    }

    // --- [ADMISSION]

    pub(super) fn ranges(&self) -> impl Iterator<Item = &IpNet> {
        self.provider.terms().admits.into_iter().flatten().filter_map(|admit| match admit {
            provider::Admission::Range(range) => Some(range),
            provider::Admission::Runner => None,
        })
    }

    pub(super) fn lists_machines(&self) -> bool {
        let is_shut = self.provider.terms().admits.is_some() && !self.ranges().any(|range| Source::Network(*range) == Source::EVERYONE);
        is_shut && !matches!((&self.origin, &self.provider), (Origin::Existing(_), _) | (_, HostedService::AwsRds(_)))
    }

    pub(super) fn shared_sources(&self, environment: &Environment, state: &Snapshot) -> Result<BTreeSet<Source>, DeploymentError> {
        let (granted, clusters) = (state.sources(self.name()), DeploymentError::collected(self.clusters(environment).map(|cluster| self.cluster_ranges(cluster)))?);
        Ok(self.ranges().copied().map(Source::Network).chain(public(&granted)).chain(clusters.into_iter().flatten()).collect())
    }

    pub(super) async fn firewall(
        &self,
        capabilities: Capabilities,
        environment: &Environment,
        identities: Identities<'_>,
        egress: impl AsyncFn(&Machine) -> Result<Option<BTreeSet<IpNet>>, DeploymentError>,
    ) -> Result<Option<Firewall>, DeploymentError> {
        match (&self.origin, &self.provider) {
            _ if self.branch.is_some() => Ok(None),
            (Origin::Existing(_), _) => Ok(None),
            (Origin::Create | Origin::Adopt(_), HostedService::AwsRds(server)) => {
                let groups = server.security_groups.iter().map(|group| Source::SecurityGroup(group.to_string())).collect::<BTreeSet<_>>();
                Ok((!groups.is_empty()).then_some(Firewall { sources: groups, .. }))
            }
            (Origin::Create | Origin::Adopt(_), _) if !self.lists_machines() => Ok(Some(Firewall { sources: [Source::EVERYONE].into(), .. })),
            (Origin::Create | Origin::Adopt(_), _) => {
                let (state, address) = (identities.state, self.address());
                let (serving, away): (Vec<_>, Vec<_>) = self.machines(environment).partition(|machine| state.availability(machine).retains_work());
                let reading = serving.into_iter().map(async |machine| {
                    let admitted = self.admission(machine, identities, &egress).await?;
                    Ok::<_, DeploymentError>(admitted.map(|admitted| (machine.id.clone(), admitted)).ok_or_else(|| machine.id.clone()))
                });
                let (answers, shared) = both(DeploymentError::collected(join_all(reading).await), self.shared_sources(environment, state))?;
                let (present, awaited): (Vec<_>, BTreeSet<_>) = answers.into_iter().partition_result();
                let expected = away.into_iter().filter(|machine| state.availability(machine) != Availability::Absent);
                let expected = expected.filter_map(|machine| Some((machine.id.clone(), state.outputs::<Self>(&address)?.details.machines.get(&machine.id)?.clone())));
                let machines = present.into_iter().chain(expected).collect::<BTreeMap<_, _>>();
                let sources = machines.values().flat_map(|admitted| admitted.sources.iter().cloned()).chain(shared).collect::<BTreeSet<_>>();
                let is_open = awaited.is_empty() && capabilities.admits_everyone(&sources);
                let has_runner = self.provider.terms().admits.is_some_and(|admits| admits.contains(&provider::Admission::Runner));
                let own = OptionFuture::from((is_open || has_runner).then(public_address)).await.transpose()?;
                Ok(Some(Firewall { sources: sources.into_iter().chain(own.map(Source::Network)).collect(), machines, awaited }))
            }
        }
    }

    pub(super) async fn admission(
        &self,
        machine: &Machine,
        identities: Identities<'_>,
        egress: &impl AsyncFn(&Machine) -> Result<Option<BTreeSet<IpNet>>, DeploymentError>,
    ) -> Result<Option<AdmittedMachine>, DeploymentError> {
        let address = Address::from(&machine.id);
        let server = identities.object(&address).map(|object| object.identity.clone());
        let sources = match (&machine.capacity, &self.provider) {
            (Capacity::Digitalocean(droplet), HostedService::DigitaloceanPostgres(hosted)) if droplet.credential == hosted.credential =>
                server.as_ref().map(|server| BTreeSet::from([Source::Machine(server.id.clone())])),
            _ => egress(machine).await?.map(|addresses| public(&addresses).collect()),
        };
        let is_named = sources.as_ref().is_none_or(|sources| !sources.is_empty()) || self.ranges().next().is_some();
        is_named.ok_or_else(|| self.unnamed(&address, "has no public IPv4 address"))?;
        Ok(sources.map(|sources| AdmittedMachine { server, sources }))
    }

    fn cluster_ranges(&self, cluster: &Cluster) -> Result<Vec<Source>, DeploymentError> {
        match &cluster.distribution {
            Distribution::K3s(_) => Ok(Vec::new()),
            Distribution::Kubernetes(kubernetes) if kubernetes.egress.is_empty() && self.ranges().next().is_none() => Err(self.unnamed(&(&cluster.id).into(), "declares no `egress`")),
            Distribution::Kubernetes(kubernetes) => Ok(kubernetes.egress.iter().filter(|range| matches!(range, IpNet::V4(_))).copied().map(Source::Network).collect()),
        }
    }

    fn unnamed(&self, consumer: &Address, reason: &str) -> DeploymentError {
        refused(consumer, format!("{reason}, by which `{}` could admit it. State the address it connects from in `admits` of the server", self.instance))
    }
}

// --- [ADDRESSES]

fn public(ranges: &BTreeSet<IpNet>) -> impl Iterator<Item = Source> { ranges.iter().filter(|range| range.addr().is_ipv4() && range.addr().is_global()).copied().map(Source::Network) }

pub(super) async fn egress(connections: &Connections<'_>, connectivity: Option<&Connectivity<'_>>, machine: &Machine, identities: Identities<'_>) -> Result<Option<BTreeSet<IpNet>>, DeploymentError> {
    let address = Address::from(&machine.id);
    let known = connectivity.filter(|_| identities.object(&address) == identities.state.object(&address)).and_then(|connectivity| connectivity.egress(&machine.id));
    match (known, &machine.capacity) {
        (Some(known), _) => Ok(Some(known.clone())),
        (None, Capacity::Ssh(login)) => {
            let resolved = lookup_host((login.host.to_string(), 0)).await.map_err(|error| refused(&address, format!("has a host name that leads to no address ({error})")))?;
            Ok(Some(resolved.map(|address| IpNet::from(address.ip().to_canonical())).collect()))
        }
        (None, _) => supplied_egress(connections, machine, None, identities).await,
    }
}

pub(super) async fn observed_egress(connections: &Connections<'_>, machine: &Machine, state: &Snapshot) -> Result<Option<BTreeSet<IpNet>>, DeploymentError> {
    let connection = connections.open(machine, state.into()).await?;
    let (facts, _) = Box::pin(hosts::observe(&connection, None, NonZero::<usize>::MIN)).await?;
    supplied_egress(connections, machine, Some(&facts), state.into()).await
}

async fn supplied_egress(connections: &Connections<'_>, machine: &Machine, facts: Option<&Facts>, identities: Identities<'_>) -> Result<Option<BTreeSet<IpNet>>, DeploymentError> {
    let Connections { operator, environment, .. } = *connections;
    let server = connections.server(machine, identities).await?;
    let reported = Reported { facts, server: server.as_ref() };
    let translating = gateways(environment, machine, reported.public(machine).as_ref()).map(|(key, _)| key).collect_vec();
    let is_private = translating.is_empty() && reported.is_located();
    let observed = OptionFuture::from((!translating.is_empty()).then(async || {
        let topology = Topology::new(operator.document, environment, operator.supplier_accounts().await?, None);
        Ok::<_, DeploymentError>(topology.open(identities).await?.observe(translating).await?)
    }));
    let observed = observed.await.transpose()?.unwrap_or_default();
    Ok(reported.egress(environment, machine, |key| Some(&observed.get(key)?.observed)).or_else(|| is_private.then(BTreeSet::new)))
}
