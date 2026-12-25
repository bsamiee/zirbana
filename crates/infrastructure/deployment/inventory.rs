use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana::errors::{Refusal, Subject};
use zirbana::hosting::{HostedService, Replicas, ServiceKind};
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana_accounts::{Observation, Recorded};
use zirbana_compute::machines;
use zirbana_docker::Project;
use zirbana_managed_databases::offers;
use zirbana_mesh_networks::peers::Peer;
use zirbana_object_storage::buckets::Bucket;
use zirbana_placement::placement::{Candidates, Placement};
use zirbana_placement::services::{BucketPolicy, ServicePlacement, Share, ShareKind};
use zirbana_provisioning::graph::Action;

use self::holdings::Surveying;
use crate::accounts::{AccountError, Accounts, AssetDetails, Offering};
use crate::changes::Live;
use crate::ingress::{dns, edge};
use crate::machines::servers::Access;
use crate::plan::Planner;
use crate::report::ErrorReport;
use crate::state::Snapshot;
use crate::{DeploymentError, hosted, storage};

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Default, Serialize)]
pub struct Inventory {
    pub machines: BTreeMap<Name, Machine>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<(Address, Option<Observation<AssetDetails>>)>,
    pub databases: BTreeMap<Name, offers::Offer>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) managed: BTreeMap<Name, hosted::Change>,
    pub buckets: Vec<BucketEvidence>,
    #[serde_as(as = "Vec<DisplayFromStr>")]
    pub missing: Vec<Refusal>,
    #[serde(rename = "declaredNetworks")]
    pub networks: Vec<Vpc>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub connectivity: BTreeMap<Name, crate::network::Network>,
    pub platforms: BTreeMap<String, Vec<Arch>>,
    pub zones: Vec<Observation<zirbana_dns::zones::Zone>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub holdings: Vec<holdings::Holdings>,
    pub overlay: Option<String>,
    pub peers: Vec<Observation<Peer>>,
    #[serde_as(as = "Option<ErrorReport>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unscheduled: Option<DeploymentError>,
    #[serde(rename = "quotaDiagnostics", skip_serializing_if = "Vec::is_empty")]
    quota_diagnostics: Vec<String>,
    #[serde_as(as = "Vec<ErrorReport>")]
    pub failures: Vec<DeploymentError>,
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub renamed: BTreeMap<Address, Address>,
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub undeclared: BTreeMap<Address, Stays>,
    #[serde(skip)]
    instances: BTreeMap<Name, Address>,
    #[serde(skip)]
    pub(crate) standing: BTreeSet<Address>,
    #[serde(skip)]
    pub(crate) live: BTreeMap<Address, Live>,
    #[serde(skip)]
    pub(crate) leaving: BTreeMap<Address, Name>,
    #[serde(skip)]
    outside: BTreeSet<Name>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Stays {
    #[display(" until `destroy` removes it")]
    Undeclared,
    #[display(" with its data until `destroy --delete` names it")]
    Data,
    #[display(", as {_0} is protected")]
    Protected(Address),
    #[display(" at its provider, and the next complete `apply` forgets it")]
    Read,
}

impl Stays {
    pub(crate) fn of(state: &Snapshot, address: &Address) -> Self {
        match (state.protection(address), state.contents.record.home(address)) {
            _ if state.is_borrowed(address) => Self::Read,
            (Some(protected), _) => Self::Protected(protected.clone()),
            (None, Some(_)) => Self::Data,
            (None, None) => Self::Undeclared,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct BucketEvidence {
    #[serde(skip)]
    pub owner: Address,
    pub offering: HostedService,
    pub name: String,
    #[serde(flatten)]
    pub bucket: Bucket,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[serde_as]
#[derive(Debug, Serialize)]
pub struct Machine {
    pub capacity: String,
    pub requested: Demand,
    pub observed: Option<Offering>,
    #[serde_as(as = "Option<ErrorReport>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_error: Option<Arc<AccountError>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<Observation<machines::Machine>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provision: Option<Provision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<ssh::Observation>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<Name, rollout::Service>,
}

impl Machine {
    pub(crate) fn stands(&self, declared: &zirbana::machine::Machine) -> bool {
        self.server.is_some() && (self.provision.is_none() || declared.origin == Origin::Create && self.provision == Some(Provision::Initialize))
    }
}

pub(crate) struct Reached {
    pub connection: zirbana_ssh::Client,
    pub engine: Option<ssh::Engine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Provision {
    #[display("allocate provider server")]
    Allocate,
    #[display("complete server initialization")]
    Initialize,
    #[display("adopt provider server")]
    Adopt,
    #[display("resize provider server with downtime")]
    Resize,
}

#[derive(Debug, Default, Clone, Copy, Serialize, derive_more::Add)]
#[serde(rename_all = "camelCase")]
pub struct Demand {
    pub replicas: u128,
    pub containers: u128,
    pub services: u128,
    pub daemons: u128,
    pub cpus: u128,
    pub memory_bytes: u128,
    pub gpus: u128,
    pub unspecified_cpu: u128,
    pub unspecified_memory: u128,
}

impl fmt::Display for Inventory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.machines.iter().try_for_each(|(name, machine)| {
            write!(f, "machine {name}: {}", machine.capacity)?;
            machine.observed.iter().try_for_each(|offering| write!(f, ", {offering}"))?;
            machine.catalog_error.iter().try_for_each(|error| write!(f, ", catalog unavailable ({error})"))?;
            machine.server.iter().try_for_each(|server| write!(f, ", server {}, {}", server.identity.id, server.observed))?;
            machine.provision.iter().try_for_each(|provision| write!(f, ", {provision}"))?;
            machine.host.iter().try_for_each(|host| write!(f, ", {host}"))?;
            let Demand { replicas, containers, services, daemons, cpus, memory_bytes, gpus, unspecified_cpu, unspecified_memory } = machine.requested;
            writeln!(
                f,
                "\n  {replicas} process replicas, {containers} containers, {services} services, {daemons} daemons \
                request {cpus} CPUs, {memory_bytes} bytes, {gpus} GPUs ({unspecified_cpu} CPU and {unspecified_memory} memory limits unset)"
            )?;
            machine.services.iter().try_for_each(|(instance, change)| writeln!(f, "  service {instance} {change}"))
        })?;
        for (asset, resource) in &self.assets {
            match resource {
                Some(resource) => writeln!(f, "{asset} at {} is {}", resource.identity.id, if resource.ready { "ready" } else { "pending" })?,
                None => writeln!(f, "{asset} is absent")?,
            }
        }
        self.databases.iter().try_for_each(|(name, offer)| writeln!(f, "database {name}: {offer}"))?;
        self.buckets.iter().try_for_each(|BucketEvidence { offering, name, bucket, notes, .. }| {
            writeln!(f, "bucket {name} in {offering}: {bucket}")?;
            notes.iter().try_for_each(|note| writeln!(f, "  unresolved: {note}"))
        })?;
        self.platforms.iter().try_for_each(|(image, arches)| writeln!(f, "{image} runs on Linux {}", arches.iter().format(", ")))?;
        self.networks.iter().try_for_each(|network| {
            writeln!(f, "declared network {}: {}", network.id.name(), network.blocks.iter().format(", "))?;
            network.subnets.iter().try_for_each(|subnet| {
                writeln!(f, "  {}: {}", subnet.cidr, subnet.machines.iter().format(", "))?;
                subnet.routes.iter().try_for_each(|route| writeln!(f, "    {} via {}", route.to, route.via))
            })?;
            let observed = self.connectivity.get(network.id.name());
            observed.into_iter().flat_map(|observed| &observed.changes).try_for_each(|(key, action)| writeln!(f, "  {action} {key}"))?;
            observed.and_then(|observed| observed.internet_access.as_ref()).iter().try_for_each(|access| write!(f, "network {}: {access}", network.id.name()))
        })?;
        self.zones.iter().try_for_each(|zone| writeln!(f, "zone {}", zone.observed))?;
        self.holdings.iter().try_for_each(|held| write!(f, "{held}"))?;
        self.overlay.iter().try_for_each(|overlay| writeln!(f, "access: {overlay}"))?;
        self.peers.iter().try_for_each(|peer| {
            let connected = peer.observed.connected.map_or("unknown", |value| if value { "connected" } else { "disconnected" });
            writeln!(f, "  candidate {} [{}] ({connected}): {}", peer.name.as_deref().unwrap_or_default(), peer.identity.id, peer.observed.addresses.iter().format(", "))
        })?;
        self.renamed.iter().try_for_each(|(former, current)| writeln!(f, "rename {former} to {current}, with everything recorded below it"))?;
        self.undeclared.iter().try_for_each(|(target, stays)| writeln!(f, "undeclared: {target} stays{stays}"))?;
        self.quota_diagnostics.iter().try_for_each(|error| writeln!(f, "quota: {error}"))?;
        self.unscheduled.iter().try_for_each(|error| writeln!(f, "unresolved: {}", Report::new(error)))?;
        self.failures.iter().try_for_each(|error| writeln!(f, "unresolved: {}", Report::new(error)))?;
        self.missing.iter().try_for_each(|item| writeln!(f, "missing: {item}"))
    }
}

// --- [READINGS] ------------------------------------------------------------------------

pub(crate) async fn each<Subject, Found>(subjects: impl IntoIterator<Item = Subject>, bound: NonZero<usize>, read: impl AsyncFn(Subject) -> Found) -> Vec<Found> {
    stream::iter(subjects).map(|subject| read(subject)).buffered(bound.get()).collect().await
}

pub(crate) async fn inventory(Planner { operator, named, bound, .. }: &Planner<'_>, placement: &Placement<Candidates, Candidates>, missing: Vec<Refusal>) -> Inventory {
    let (document, accounts, bound) = (operator.document, &operator.accounts, *bound);
    let (at, instances) = (Timestamp::now(), &placement.resources.instances);
    let hosted = instances.iter().filter_map(|instance| Some((instance, instance.placed.provider()?)));
    let buckets = hosted.clone().flat_map(|(instance, offering)| {
        let policies = instance.shares.iter().filter_map(|share| if let ShareKind::Bucket(policy) = &share.kind { Some((share, policy)) } else { None });
        policies.map(move |(share, policy)| (share, offering, policy))
    });
    let relational = hosted.filter(|(instance, _)| instance.category == ServiceKind::RelationalDatabase);
    let is_ordered = |machine: &&zirbana::machine::Machine| !matches!(machine.origin, Origin::Existing(_));
    let capacities = named.machines.iter().filter(is_ordered).map(|machine| &machine.capacity).collect::<BTreeSet<_>>();
    let (capacities, zones, access, offers, buckets) = tokio::join!(
        each(capacities, bound, async |capacity| (capacity, accounts.offering(capacity, at).await.map_err(Arc::new))),
        each(named.served_zones(&document.apps), bound, async |zone| (zone.id(), accounts.zone_client(zone).await.map(|client| client.zone().clone()))),
        OptionFuture::from(document.network.as_ref().map(|network| accounts.mesh_peers(network))),
        each(relational, bound, async |(instance, offering)| (instance, accounts.database_offer(offering, instance.placed.major, at).await)),
        each(buckets, bound, async |(share, offering, policy)| (share.owner.clone(), bucket(accounts, offering, share, policy).await)),
    );
    let capacities = capacities.into_iter().collect::<BTreeMap<_, _>>();
    let machines = named.machines.iter().map(|machine| {
        let (observed, catalog_error) = match capacities.get(&machine.capacity).filter(|_| is_ordered(&machine)) {
            Some(Ok(offering)) => (offering.clone(), None),
            Some(Err(error)) => (None, Some(Arc::clone(error))),
            None => (None, None),
        };
        let capacity = machine.capacity.to_string();
        (machine.id.name().clone(), Machine { capacity, requested: Demand::default(), observed, catalog_error, server: None, provision: None, host: None, services: BTreeMap::new() })
    });
    let mut inventory = Inventory {
        machines: machines.collect(),
        missing,
        networks: named.networks.clone(),
        overlay: document.network.as_ref().map(ToString::to_string),
        instances: instances.iter().map(|instance| (instance.name().clone(), instance.address())).collect(),
        ..Inventory::default()
    };
    inventory.zones = zones.into_iter().filter_map(|(zone, answer)| inventory.read(zone, answer)).collect();
    inventory.databases = offers.into_iter().filter_map(|(instance, offer)| Some((instance.name().clone(), inventory.read(instance.address(), offer)??))).collect();
    inventory.buckets = buckets.into_iter().filter_map(|(owner, bucket)| inventory.read(owner, bucket)?).collect();
    if let Some(peers) = access.and_then(|peers| inventory.read(Subject::Backend, peers)) {
        inventory.peers = peers.into_iter().filter(|peer| peer.name.as_deref().is_some_and(|name| inventory.machines.contains_key(name))).collect();
        let counts = inventory.peers.iter().filter_map(|peer| peer.name.as_deref()).counts();
        let unidentified = inventory.machines.keys().filter_map(|machine| {
            let reason = match counts.get(machine.as_ref()).copied().unwrap_or_default() {
                1 => return None,
                0 => "no private-network peer has its name".to_owned(),
                count => format!("{count} private-network peers have its name. A name alone cannot identify the machine"),
            };
            Some(unread(Segment::Machine(machine.clone()), reason))
        });
        let unidentified = unidentified.collect::<Vec<_>>();
        inventory.failures.extend(unidentified);
    }
    inventory
}

async fn bucket(accounts: &Accounts, offering: &HostedService, share: &Share, policy: &BucketPolicy) -> Result<Option<BucketEvidence>, DeploymentError> {
    let Some(storage) = accounts.service_storage(offering).await? else { return Ok(None) };
    let name = share.native_name.clone();
    let found = Box::pin(storage.bucket(&name)).await?.ok_or_else(|| zirbana_accounts::Scope::provider(&storage).refuse(&name, zirbana_accounts::Refusal::Absent))?;
    let expires = found.observed.expiration_days().0.into_iter().map(u64::from).eq(policy.expire.map(|days| days.0.get()));
    let notes = [
        policy.lock.then_some("Version retention alone cannot prevent a new upload or delete marker from hiding an object"),
        policy.public.then_some("Bucket policy status alone cannot establish anonymous object reads"),
        (!expires).then_some("Current bucket expiration differs from the request"),
    ];
    let notes = notes.into_iter().flatten().map(str::to_owned).collect();
    Ok(Some(BucketEvidence { owner: share.owner.clone(), offering: offering.clone(), name, bucket: found.observed, notes }))
}

pub(crate) fn unread(subject: impl Into<Subject>, reason: impl Into<String>) -> DeploymentError { DeploymentError::Reported(reason.into()).at(subject) }

impl Inventory {
    pub(crate) fn settle<T>(&mut self, subject: impl Into<Subject>, reading: Result<T, impl Into<DeploymentError>>) -> Option<T> {
        reading.map_err(|source| self.failures.push(source.into().at(subject))).ok()
    }

    fn read<T>(&mut self, subject: impl Into<Subject>, reading: Result<T, impl Into<DeploymentError>>) -> Option<T> {
        match reading.map_err(Into::into) {
            Err(DeploymentError::Account(AccountError::MissingCredential { .. })) => None,
            reading => self.settle(subject, reading),
        }
    }

    pub(crate) fn narrow(&mut self, concerns: impl Fn(&Subject) -> bool) {
        let instance = |name: &Name| self.instances.get(name).cloned().unwrap_or_else(|| Segment::Instance(name.clone()).into()).into();
        self.failures.retain(|failure| if let DeploymentError::At { subject, .. } = failure { concerns(subject) } else { true });
        self.missing.retain(|refusal| concerns(&refusal.at.subject));
        self.databases.retain(|name, _| concerns(&instance(name)));
        self.buckets.retain(|evidence| concerns(&evidence.owner.clone().into()));
        self.outside = self.machines.keys().filter(|name| !concerns(&Segment::Machine((*name).clone()).into())).cloned().collect();
    }

    // --- [OBSERVATION]

    pub(crate) async fn observe(
        &mut self,
        planner: &Planner<'_>,
        requested: &mut Placement<Candidates, Candidates>,
        access: BTreeMap<Name, Result<Access, DeploymentError>>,
        state: Option<&Snapshot>,
    ) -> Result<BTreeMap<Name, Reached>, DeploymentError> {
        let Planner { operator, named, bound, .. } = planner;
        let (accounts, topology, bound) = (&operator.accounts, operator.topology(named), *bound);
        if let Some(state) = state {
            for instance in &mut requested.resources.instances {
                let major = hosted::major(instance, named, accounts, &self.databases, state).await;
                instance.placed.major = self.settle(instance.address(), major).flatten();
            }
        }
        let (seen, assets, networks) = tokio::join!(
            each(access, bound, async |(name, opened)| {
                let seen = observe_machine(&operator.project, requested, &name, opened, bound).await;
                (name, seen)
            }),
            OptionFuture::from(state.map(|state| storage::observe(named, accounts, state, bound))),
            topology.observe(state, named.public_ingress(&requested.routes), bound),
        );
        let machines = seen.into_iter().filter_map(|(name, seen)| self.admit(name, seen)).collect();
        let networks = self.settle(&named.id, networks).unwrap_or_default();
        self.connectivity = networks.into_iter().filter_map(|(name, result)| Some((name.clone(), self.settle(Segment::Network(name), result)?))).collect();
        self.assets = assets
            .into_iter()
            .flatten()
            .filter_map(|(address, found)| {
                let (found, standing) = self.settle(address.clone(), found)?;
                self.standing.extend(standing);
                Some((address, found))
            })
            .collect();
        let stands = |machine: &&zirbana::machine::Machine| self.machines.get(machine.id.name()).is_some_and(|held| held.stands(machine));
        let held = named.machines.iter().filter(stands).map(|machine| Address::from(&machine.id)).chain(edge::tunnels(named).into_keys()).collect::<Vec<_>>();
        self.standing.extend(held);
        if let Some(state) = state {
            self.standing.extend(topology.standing(&self.connectivity, state)?);
            let databases = requested.resources.instances.iter().filter_map(|instance| Some((instance.address(), hosted::managed(instance)?))).collect();
            let (holdings, conflicts) = Box::pin(Surveying { planner, topology, state, databases }.read()).await;
            self.holdings = holdings;
            self.failures.extend(conflicts);
            for (address, _, origin) in dns::adopted(named) {
                let recorded = self.settle(address.clone(), state.acquired(&address, origin)).flatten();
                let is_held = |zone: Recorded| self.zones.iter().any(|found| found.identity == zone.identity && found.owning_request().is_none_or(|owner| Some(owner) == zone.owner));
                self.standing.extend(recorded.is_some_and(is_held).then_some(address));
            }
        }
        Ok(machines)
    }

    fn admit(&mut self, name: Name, seen: Result<Seen, DeploymentError>) -> Option<(Name, Reached)> {
        let at = Address::from(Segment::Machine(name.clone()));
        let Seen { access: Access { instance, connection, provision }, evidence } = self.settle(at.clone(), seen)?;
        let (host, engine) = self.settle(at.clone(), evidence.transpose()).flatten().unzip();
        let connection = self.settle(at.clone(), connection).flatten();
        let machine = self.machines.get_mut(&name)?;
        let is_unavailable = provision == Some(Provision::Allocate) && machine.observed.as_ref().is_some_and(|offering| offering.offer.is_unavailable());
        (machine.server, machine.provision, machine.host) = (instance, provision, host);
        self.failures.extend(is_unavailable.then(|| unread(at, "the provider reports no available location for this allocation")));
        connection.map(|connection| (name, Reached { connection, engine: engine.flatten() }))
    }

    pub(crate) async fn manage(&mut self, planner: &Planner<'_>, placement: &Placement, concerns: impl Fn(&Subject) -> bool, state: &Snapshot) {
        let managed = placement.resources.instances.iter().filter(|instance| hosted::managed(instance).is_some() && concerns(&instance.address().into()));
        let observed = each(managed, planner.bound, async |instance| (instance, hosted::Change::observe(planner, instance, state).await)).await;
        for (instance, change) in observed {
            let Some(change) = self.settle(instance.address(), change) else { continue };
            self.standing.extend((change.action == Action::Keep).then(|| instance.address().child(Segment::Runtime)));
            self.managed.insert(instance.name().clone(), change);
        }
    }

    pub(crate) fn excludes_operators(&self) -> bool {
        self.networks.iter().any(|network| {
            let access = self.connectivity.get(network.id.name()).and_then(|observed| observed.internet_access.as_ref());
            let mut members = network.subnets.iter().flat_map(|subnet| &subnet.machines).filter_map(|id| self.machines.get(id.name()));
            access.is_some_and(|access| !access.admits_operators()) && members.any(|machine| machine.server.is_some() && machine.provision.is_none() && machine.host.is_none())
        })
    }

    #[must_use]
    pub fn partial(&self) -> bool { self.unscheduled.is_some() || self.unresolved().next().is_some() }

    #[must_use]
    pub(crate) fn blocked(&self) -> bool { self.unscheduled.is_some() || self.unresolved().any(|(subject, _)| subject.is_none()) }

    pub(crate) fn unresolved(&self) -> impl Iterator<Item = (Option<Address>, String)> {
        let scoped = |subject: &Subject| if let Subject::Declared(address) = subject { Some(address.clone()).filter(|address| address.kind() != Kind::Environment) } else { None };
        let failures = self.failures.iter().map(move |failure| match failure {
            DeploymentError::At { subject, source } => (scoped(subject), Report::new(source.as_ref()).to_string()),
            failure => (None, Report::new(failure).to_string()),
        });
        let missing = self.missing.iter().map(move |refusal| (scoped(&refusal.at.subject), refusal.reason.to_string()));
        let ordered = |name: &Name| self.managed.get(name).is_none_or(|change| change.action != Action::Keep);
        let databases = self.databases.iter().filter(move |(name, offer)| !offer.warnings.is_empty() && ordered(name));
        let databases = databases.map(|(name, offer)| (self.instances.get(name).cloned(), format!("its offer is uncertain: {}", offer.warnings.iter().format(", "))));
        let buckets = self.buckets.iter().filter(|evidence| !evidence.notes.is_empty() || evidence.bucket.unread().next().is_some() || !evidence.bucket.expiration_days().1.is_empty());
        let buckets = buckets.map(|evidence| (Some(evidence.owner.clone()), "the settings of its bucket are unresolved".to_owned()));
        let machines =
            self.machines.iter().filter(|(name, _)| !self.outside.contains(*name)).filter(|(_, machine)| machine.server.is_none() || machine.provision == Some(Provision::Resize)).filter_map(
                |(name, machine)| {
                    let warnings = machine.observed.as_ref().map_or(&[][..], |offering| &offering.offer.warnings);
                    let reason = machine.catalog_error.as_ref().map(|error| Report::new(error.as_ref()).to_string()).or_else(|| (!warnings.is_empty()).then(|| warnings.iter().join(", ")))?;
                    Some((Some(Segment::Machine(name.clone()).into()), format!("its offer is uncertain: {reason}")))
                },
            );
        failures.chain(missing).chain(databases).chain(buckets).chain(machines)
    }
}

struct Seen {
    access: Access,
    evidence: Option<Result<(ssh::Observation, Option<ssh::Engine>), DeploymentError>>,
}

async fn observe_machine(
    project: &Project,
    requested: &Placement<Candidates, Candidates>,
    name: &Name,
    access: Result<Access, DeploymentError>,
    bound: NonZero<usize>,
) -> Result<Seen, DeploymentError> {
    let access = access?;
    let here = requested.processes.iter().filter(|run| run.on.machines.iter().any(|machine| machine.name() == name));
    let workloads = ssh::GpuWorkloads::from_runs(project, here.map(|run| (run, if let Replicas::Count(count) = run.on.replicas { count.into() } else { NonZero::<usize>::MIN })));
    let evidence = OptionFuture::from(access.connection.as_ref().ok().and_then(Option::as_ref).map(|connection| ssh::observe(connection, project, &workloads, bound))).await;
    Ok(Seen { access, evidence })
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod demand;
pub mod holdings;
pub mod rollout;
pub mod ssh;
pub(crate) mod supervision;
