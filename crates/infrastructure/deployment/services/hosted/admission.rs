use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use futures::{TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use tokio::net::lookup_host;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::cluster::{Cluster, Distribution};
use zirbana::environment::Environment;
use zirbana::hosting::HostedService;
use zirbana::machine::{Capacity, Machine};
use zirbana::provider;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Origin, Segment};
use zirbana_accounts::Supplier;
use zirbana_managed_databases::public_address;
use zirbana_managed_databases::servers::{self, Capabilities, Server, Source, SourceChange};
use zirbana_placement::dependencies::Relation;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance, Share};

use crate::DeploymentError;
use crate::definition::target;
use crate::errors::{both, refused};
use crate::host::boxed;
use crate::machines::hosts::Facts;
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::hosts::Reported;
use crate::operator::{Claimed, Operator};
use crate::services::postgres::queues::exchange::messaging;
use crate::state::availability::{Availability, Vacancy};
use crate::state::release::{Contents, Running};
use crate::state::work::Supplied;
use crate::state::work::servers::{AdmittedMachine, HostedDetails, HostedServer};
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

pub(super) fn consumers(operator: &Operator<'_>, placement: &Placement, instance: &Instance<Hosting>, state: &Snapshot) -> Result<BTreeSet<ComputeTarget>, DeploymentError> {
    let (environment, candidates) = (operator.environment, target::placement(operator.document, operator.environment, &state.native())?);
    let shares = instance.shares.iter().flat_map(Share::sources).collect::<BTreeSet<_>>();
    let users = placement.dependencies.connections().filter_map(|(program, source)| shares.contains(source).then_some(program)).collect::<BTreeSet<_>>();
    let consumes = |program: &Address| users.contains(program) || program.parent().is_some_and(|app| users.contains(&app));
    let running = candidates.processes.iter().filter(|run| consumes(&Address::from(&run.process)));
    let processes = running.flat_map(|run| run.on.targets.iter().cloned());
    let containers = placement.resources.containers.iter().filter(|container| consumes(&Address::from(&container.id))).map(|container| container.on.clone().into());
    let daemons = placement.resources.daemons.iter().filter(|daemon| consumes(&Address::from(&daemon.id))).map(|daemon| daemon.on.clone().into());
    let relayed = placement.dependencies.links().iter().filter(|link| link.relation == Relation::Uses && shares.contains(&link.to)).map(|link| &link.from);
    let relays = shares.iter().copied().chain(relayed).filter_map(|database| placement.relays.get(database)).flatten().cloned().map(ComputeTarget::from);
    let former = state.hosted_server(&instance.address().child(Segment::Runtime)).map_or_default(|server| server.consumers.clone());
    let owing = messaging(&state.services).flat_map(|database| state.services.members(&database.instance)).filter_map(|member| member.machine.cloned()).map(ComputeTarget::from);
    let owing = owing.filter(|machine| former.contains(machine)).collect::<BTreeSet<_>>();
    let returnable = state.released().filter_map(|(_, request)| Some((request.work_of::<Contents>()?, Running::read(request)?)));
    let returnable = returnable.filter(|(contents, _)| contents.app.processes().any(|(name, _)| consumes(&Address::from(&contents.app.id).child(Segment::Process(name.clone())))));
    let returnable = returnable.flat_map(|(_, running)| running.images.keys().cloned());
    let present = state.copies().filter(|(owner, ..)| consumes(owner)).map(|(_, on, _)| on.clone()).chain(returnable);
    let is_declared = |target: &ComputeTarget| match target {
        ComputeTarget::Machine(id) => environment.machines.iter().any(|machine| machine.id == *id),
        ComputeTarget::Cluster(id) => environment.clusters.iter().any(|cluster| cluster.id == *id),
    };
    Ok(processes.chain(containers).chain(daemons).chain(present).chain(relays).chain(owing).filter(is_declared).collect())
}

impl Snapshot {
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

    fn lists_machines(&self) -> bool {
        let is_shut = self.provider.terms().admits.is_some() && !self.ranges().any(|range| Source::Network(*range) == Source::EVERYONE);
        is_shut && !matches!((&self.origin, &self.provider), (Origin::Existing(_), _) | (_, HostedService::AwsRds(_)))
    }

    fn shared_sources(&self, environment: &Environment, state: &Snapshot) -> Result<BTreeSet<Source>, DeploymentError> {
        let (granted, clusters) = (state.sources(self.name()), DeploymentError::collected(self.clusters(environment).map(|cluster| self.cluster_ranges(cluster)))?);
        Ok(self.ranges().copied().map(Source::Network).chain(public(&granted)).chain(clusters.into_iter().flatten()).collect())
    }

    pub(super) async fn firewall(
        &self,
        capabilities: Capabilities,
        operator: &Operator<'_>,
        connectivity: Option<&Connectivity<'_>>,
        identities: Identities<'_>,
    ) -> Result<Option<Firewall>, DeploymentError> {
        match &self.provider {
            _ if self.branch.is_some() || matches!(self.origin, Origin::Existing(_)) => Ok(None),
            HostedService::AwsRds(server) => {
                let groups = server.security_groups.iter().map(|group| Source::SecurityGroup(group.to_string())).collect::<BTreeSet<_>>();
                Ok((!groups.is_empty()).then_some(Firewall { sources: groups, .. }))
            }
            _ if !self.lists_machines() => Ok(Some(Firewall { sources: [Source::EVERYONE].into(), .. })),
            _ => {
                let (state, address) = (identities.state, self.address());
                let (serving, away): (Vec<_>, Vec<_>) = self.machines(operator.environment).partition(|machine| state.availability(machine).retains_work());
                let reading = serving.into_iter().map(async |machine| {
                    let admitted = self.admission(machine, identities, operator.machine_egress(connectivity, machine, identities)).await?;
                    Ok::<_, DeploymentError>(admitted.map(|admitted| (machine.id.clone(), admitted)).ok_or_else(|| machine.id.clone()))
                });
                let (answers, shared) = both(DeploymentError::collected(join_all(reading).await), self.shared_sources(operator.environment, state))?;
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

    async fn admission(
        &self,
        machine: &Machine,
        identities: Identities<'_>,
        egress: impl Future<Output = Result<Option<BTreeSet<IpNet>>, DeploymentError>>,
    ) -> Result<Option<AdmittedMachine>, DeploymentError> {
        let address = Address::from(&machine.id);
        let server = identities.object(&address).map(|object| object.identity.clone());
        let sources = match (&machine.capacity, &self.provider) {
            (Capacity::Digitalocean(droplet), HostedService::DigitaloceanPostgres(hosted)) if droplet.credential == hosted.credential =>
                server.as_ref().map(|server| BTreeSet::from([Source::Machine(server.id.clone())])),
            _ => egress.await?.map(|addresses| public(&addresses).collect()),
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

impl Operator<'_> {
    async fn machine_egress(&self, connectivity: Option<&Connectivity<'_>>, machine: &Machine, identities: Identities<'_>) -> Result<Option<BTreeSet<IpNet>>, DeploymentError> {
        let address = Address::from(&machine.id);
        let known = connectivity.filter(|_| identities.object(&address) == identities.state.object(&address)).and_then(|connectivity| connectivity.egress(&machine.id));
        match (known, &machine.capacity) {
            (Some(known), _) => Ok(Some(known.clone())),
            (None, Capacity::Ssh(login)) => {
                let resolved = lookup_host((login.host.to_string(), 0)).await.map_err(|error| refused(&address, format!("has a host name that leads to no address ({error})")))?;
                Ok(Some(resolved.map(|address| IpNet::from(address.ip().to_canonical())).collect()))
            }
            (None, _) => self.supplied_egress(machine, None, identities).await,
        }
    }

    async fn observed_egress(&self, machine: &Machine, state: &Snapshot) -> Result<Option<BTreeSet<IpNet>>, DeploymentError> {
        let connection = self.open(machine, state.into()).await?;
        let (facts, _) = Box::pin(self.observe_host(&connection, None)).await?;
        self.supplied_egress(machine, Some(&facts), state.into()).await
    }

    async fn supplied_egress(&self, machine: &Machine, facts: Option<&Facts>, identities: Identities<'_>) -> Result<Option<BTreeSet<IpNet>>, DeploymentError> {
        let server = self.server(machine, identities).await?;
        let reported = Reported { facts, server: server.as_ref() };
        let translating = self.nat_gateways(machine, reported.public(machine).as_ref()).map(|(key, _)| key).collect_vec();
        let is_private = translating.is_empty() && reported.is_located();
        let observed = OptionFuture::from((!translating.is_empty()).then(async || Ok::<_, DeploymentError>(self.topology(identities.state, None).open(identities).await?.observe(translating).await?)));
        let observed = observed.await.transpose()?.unwrap_or_default();
        Ok(self.egress(machine, reported, |key| Some(&observed.get(key)?.observed)).or_else(|| is_private.then(BTreeSet::new)))
    }
}

// --- [CHANGES]

impl Claimed<'_> {
    pub(crate) async fn admit_machine<'server>(&self, machine: &Machine, servers: impl IntoIterator<Item = &'server HostedServer>, state: &Snapshot) -> Result<Vacancy, DeploymentError> {
        let egress = OnceCell::new();
        let admitting = servers.into_iter().map(async |server| {
            let observing = async { egress.get_or_try_init(|| boxed(|| self.observed_egress(machine, state))).await.cloned() };
            match server.admission(machine, state.into(), observing).await? {
                Some(admitted) => self.change_admission(server, &machine.id, Some(admitted), state).await,
                None => Ok(Vacancy::Waiting { reason: format!("`{}` cannot admit {}, whose address its supplier does not show yet", server.instance, machine.id) }),
            }
        });
        Ok(DeploymentError::collected(join_all(admitting).await)?.into_iter().collect())
    }

    pub(crate) async fn admit_to_hosted_servers(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> {
        let admitting = async || {
            let state = (**self).state().await?;
            let consumed = state.hosted_servers().filter(|server| server.lists_machines() && server.machines(self.environment).any(|consumer| consumer.id == machine.id));
            self.admit_machine(machine, consumed, &state).await
        };
        self.run.bounded(admitting).await
    }

    pub(crate) async fn dismiss_from_hosted_servers(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> {
        let dismissing = async || {
            let state = (**self).state().await?;
            let dismissed = join_all(state.hosted_servers().map(async |server| self.change_admission(server, &machine.id, None, &state).await)).await;
            Ok::<_, DeploymentError>(DeploymentError::collected(dismissed)?.into_iter().collect())
        };
        self.run.bounded(dismissing).await
    }

    pub(crate) async fn admit_borrowers(&self) -> Result<(), DeploymentError> {
        let state = self.state();
        let lending = state.hosted_servers().filter(|server| server.lists_machines() && self.claim.writes(&server.address()));
        DeploymentError::all(join_all(lending.map(async |server| self.change_sources(server, None).await)).await.into_iter().filter_map(Result::err))
    }

    async fn change_admission(&self, server: &HostedServer, machine: &Id<{ Kind::Machine }>, admitted: Option<AdmittedMachine>, state: &Snapshot) -> Result<Vacancy, DeploymentError> {
        let address = server.address();
        if state.outputs::<HostedServer>(&address).is_none_or(|serving| serving.details.machines.get(machine) == admitted.as_ref()) {
            return Ok(Vacancy::Ready);
        }
        let command = format!("change what `{}` admits from {machine}", server.instance);
        let changing = async {
            self.briefly([&address], command, async |claimed| claimed.change_sources(server, Some((machine, admitted))).await).await?;
            self.claim.current_at(&address).await?;
            Ok(Vacancy::Ready)
        };
        Vacancy::unless_held(changing.await)
    }

    async fn change_sources(&self, server: &HostedServer, changed: Option<(&Id<{ Kind::Machine }>, Option<AdmittedMachine>)>) -> Result<(), DeploymentError> {
        let (address, state) = (server.address(), self.state());
        let Some(Supplied { object, details: HostedDetails { sources: Some(sources), machines, .. }, .. }) = state.outputs::<HostedServer>(&address) else { return Ok(()) };
        let machine = changed.as_ref().map(|(machine, _)| *machine);
        let own = changed.iter().filter_map(|(_, admitted)| admitted.as_ref()).flat_map(|admitted| admitted.sources.iter().cloned()).collect::<BTreeSet<_>>();
        let beside = machines.iter().filter(|(other, _)| Some(*other) != machine).flat_map(|(_, admitted)| admitted.sources.iter().cloned());
        let needed = server.shared_sources(self.environment, &state)?.into_iter().chain(beside).chain(own.iter().cloned()).collect::<BTreeSet<_>>();
        let (arriving, former) = (&(&needed - sources) | &own, machine.and_then(|machine| machines.get(machine)).map_or_default(|former| &former.sources - &needed));
        if changed.is_none() && arriving.is_empty() {
            return Ok(());
        }
        let service = server.service(&self.accounts).await?;
        let servers: &dyn Supplier<Server> = &*service;
        let is_shut = servers.capabilities().firewall == servers::Firewall::ShutWithoutSources || !(sources | &arriving).is_subset(&former);
        let leaving = if is_shut { former } else { BTreeSet::new() };
        let changes = arriving.iter().map(SourceChange::Admit).chain(leaving.iter().map(SourceChange::Withdraw));
        let changing = stream::iter(changes.map(Ok::<_, DeploymentError>)).try_for_each(async |source| {
            self.claim.admit().await?;
            servers.settle(object, &servers::Change { sources: Some(source), .. }, Uuid::new_v4(), servers.limits().step).await?;
            Ok(())
        });
        changing.await?;
        let recording = self.claim.update(|state| {
            if let Some(HostedDetails { sources: Some(sources), machines, .. }) = state.serving_mut(&address, object).map(|serving| &mut serving.details) {
                *sources = &(&*sources | &arriving) - &leaving;
                changed.into_iter().for_each(|(machine, admitted)| {
                    machines.remove(machine);
                    machines.extend(admitted.map(|admitted| (machine.clone(), admitted)));
                });
            }
            Ok(())
        });
        recording.await
    }
}
