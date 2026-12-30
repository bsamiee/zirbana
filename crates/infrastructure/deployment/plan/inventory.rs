use core::{fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, sync::Arc};

use bytesize::ByteSize;
use futures::{StreamExt, future::OptionFuture, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use tokio::time::Instant;
use zirbana::environment::Environment;
use zirbana::errors::{Subject, grouped};
use zirbana::hosting::HostedService;
use zirbana::machine::assets::Asset;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Origin, Segment, ZoneId};
use zirbana_accounts::{Lookup, Observation, SyncStatus, quotas::Quota};
use zirbana_compute::{machines, offers::Offering};
use zirbana_costs::prices::Estimate;
use zirbana_dns::zones::Zone;
use zirbana_docker::Project;
use zirbana_managed_databases::offers;
use zirbana_object_storage::buckets::Bucket;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::resources::Resources;
use zirbana_placement::services::{BucketPolicy, Hosting, Instance, ServicePlacement, Share, ShareKind};
use zirbana_provisioning::graph::Action;

use self::holdings::Surveying;
use crate::accounts::compute::{provider, terms};
use crate::accounts::requirements::Missing;
use crate::accounts::{AccountError, Accounts, AssetDetails};
use crate::application::container::process_name;
use crate::changes::machine_address;
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::clusters::namespaces;
use crate::errors::{ErrorReport, refused, unsupported_by};
use crate::grants::borrowers;
use crate::machines::configuration::{HostReview, HostSettings};
use crate::machines::connections::Connections;
use crate::machines::hosts::{self, Engine, Facts, GpuWorkloads, Provision, Reached};
use crate::machines::servers::{self, Access};
use crate::machines::{registries, storage};
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::callers::CallerPath;
use crate::network::connectivity::hosts::{Reported, reported};
use crate::network::ingress::{dns, edge};
use crate::network::meshes::DeclaredMesh;
use crate::plan::notes::Note;
use crate::plan::{Intended, Planner, Review, resources};
use crate::retirement::services::holds_data;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::{bucket_spec, hosted, object_storage};
use crate::state::Snapshot;
use crate::state::copies::CopiedResource;
use crate::state::work::meshes::MeshHost;
use crate::state::work::routes::Exposure;
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod demand;
mod filesystems;
pub mod holdings;
pub mod rollout;
pub(crate) mod supervision;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct Inventory {
    pub machines: BTreeMap<Name, Machine>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<(Address, Option<Observation<AssetDetails>>)>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub disks: BTreeMap<Name, Estimate>,
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub filesystems: BTreeMap<Address, Estimate>,
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub quotas: BTreeMap<Address, Vec<Quota>>,
    pub databases: BTreeMap<Name, offers::Offer>,
    #[serde_as(as = "BTreeMap<_, ErrorReport>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(with = "BTreeMap<Name, String>")]
    unoffered: BTreeMap<Name, AccountError>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) managed: BTreeMap<Name, hosted::Change>,
    pub buckets: Vec<BucketEvidence>,
    #[serde_as(as = "Vec<DisplayFromStr>")]
    #[schemars(with = "Vec<String>")]
    pub missing: Vec<Missing>,
    #[serde(rename = "declaredNetworks")]
    pub networks: Vec<Vpc>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub connectivity: BTreeMap<Name, crate::network::observation::Network>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub exposures: BTreeMap<Id<{ Kind::Machine }>, Exposure>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<CallerPath>,
    #[schemars(with = "BTreeMap<String, Vec<String>>")]
    pub platforms: BTreeMap<String, Vec<Arch>>,
    pub zones: Vec<Observation<Zone>>,
    #[serde(skip)]
    unsupported_ttls: BTreeMap<ZoneId, DeploymentError>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub holdings: Vec<holdings::Holdings>,
    pub overlay: Option<String>,
    #[serde_as(as = "Option<ErrorReport>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub unscheduled: Option<DeploymentError>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub copies: BTreeMap<Address, CopiedResource>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
    #[serde_as(as = "Vec<ErrorReport>")]
    #[schemars(with = "Vec<String>")]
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
    pub(crate) observations: BTreeMap<Address, ResourceObservation>,
    #[serde(skip)]
    pub(crate) hosted: BTreeMap<Address, crate::machines::filesystems::hosted::Observed>,
    #[serde(skip)]
    pub(crate) contents: BTreeMap<Address, namespaces::Contents>,
    #[serde(skip)]
    pub(crate) mesh: Option<DeclaredMesh>,
    #[serde(skip)]
    pub(crate) tunnels: BTreeMap<Address, Option<Observation<zirbana_edge::Tunnel>>>,
    #[serde(skip)]
    pub(crate) leaving: BTreeMap<Address, Name>,
    #[serde(skip)]
    pub(crate) exchange: Arc<MessageExchange>,
    #[serde(skip)]
    pub(crate) units: BTreeMap<Name, zirbana_service_manager::Observation>,
    #[serde(skip)]
    pub(crate) coverage: Option<crate::continuity::Coverage>,
    #[serde(skip)]
    outside: BTreeSet<Name>,
    #[serde(skip)]
    excluded: BTreeMap<Name, Vec<Name>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Stays {
    #[display(" until `destroy` removes it")]
    Undeclared,
    #[display(" with its data until `destroy --delete` names it")]
    Data,
    #[display(" and runs until it has the messages sent to it. The next complete `apply` after that stops it")]
    Awaited,
    #[display(", as {_0} is protected")]
    Protected(Address),
    #[display(", as {object} is in use by {}", users.iter().format(" and "))]
    Lent { object: Address, users: BTreeSet<EnvironmentAddress> },
    #[display(" as it is, and the next complete `apply` forgets it")]
    Read,
    #[display(" as it is until `destroy` empties it")]
    Former,
}

impl Stays {
    fn of(state: &Snapshot, users: &BTreeMap<Address, BTreeSet<EnvironmentAddress>>, address: &Address) -> Self {
        Self::lent(users, address).unwrap_or_else(|| match state.protection(address) {
            _ if state.is_borrowed(address) => Self::Read,
            Some(protected) => Self::Protected(protected.clone()),
            None if holds_data(state, address) => Self::Data,
            None if state.is_unanswered(address) => Self::Read,
            None => Self::Undeclared,
        })
    }

    fn lent(users: &BTreeMap<Address, BTreeSet<EnvironmentAddress>>, address: &Address) -> Option<Self> {
        let (object, users) = users.iter().find(|(object, _)| address.contains(object))?;
        Some(Self::Lent { object: object.clone(), users: users.clone() })
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct BucketEvidence {
    #[serde(skip)]
    pub owner: Address,
    pub offering: HostedService,
    pub name: String,
    pub standing: SyncStatus,
    #[serde(flatten)]
    pub bucket: Bucket,
}

#[serde_as]
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct Machine {
    pub capacity: String,
    pub requested: Demand,
    pub observed: Option<Offering>,
    #[serde_as(as = "Option<ErrorReport>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub catalog_error: Option<Arc<AccountError>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<Observation<machines::Machine>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provision: Option<Provision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<Facts>,
    #[serde(skip)]
    pub(crate) settings: Option<HostSettings>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<Name, rollout::Service>,
}

impl Machine {
    fn empties_temporary_disk(&self) -> bool {
        let is_stopped = matches!(self.provision, Some(Provision::Resize | Provision::Start));
        is_stopped
            && self.server.as_ref().is_some_and(|server| {
                server.observed.lifecycle == machines::Lifecycle::Persistent { local: machines::LocalStorage::Temporary } && server.observed.power == machines::PowerState::Running
            })
    }

    fn doubts(&self) -> Option<String> {
        let Self { observed, catalog_error, .. } = Some(self).filter(|machine| matches!(machine.provision, Some(Provision::Allocate | Provision::Resize)))?;
        let unavailable = observed.as_ref().filter(|offering| offering.offer.is_unavailable()).map(|_| "the provider reports no available location".to_owned());
        let unlisted = catalog_error.iter().map(|error| Report::new(error.as_ref()).to_string());
        let doubts = unlisted.chain(unavailable).join(", ");
        (!doubts.is_empty()).then_some(doubts)
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize, derive_more::Add, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Demand {
    pub replicas: u128,
    pub containers: u128,
    pub services: u128,
    pub daemons: u128,
    #[serde(with = "rust_decimal::serde::float")]
    #[schemars(with = "f64")]
    pub cpus: Decimal,
    pub memory_bytes: u128,
    pub gpus: u128,
    pub unspecified_cpu: u128,
    pub unspecified_memory: u128,
}

impl fmt::Display for Demand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { replicas, containers, services, daemons, cpus, memory_bytes, gpus, unspecified_cpu, unspecified_memory } = *self;
        let stated = |count: u128, what: &str| (count > 0).then(|| format!("{count} {what}"));
        let held = [
            stated(replicas, "process replicas"),
            stated(containers, "containers"),
            stated(services, "services"),
            stated(daemons, "daemons"),
            (cpus > Decimal::ZERO).then(|| format!("{cpus} CPUs")),
            (memory_bytes > 0).then(|| format!("{} memory", ByteSize(u64::try_from(memory_bytes).unwrap_or(u64::MAX)))),
            stated(gpus, "GPUs"),
            stated(unspecified_cpu, "without a CPU limit"),
            stated(unspecified_memory, "without a memory limit"),
        ];
        let held = held.into_iter().flatten().join(", ");
        f.write_str(if held.is_empty() { "nothing" } else { &held })
    }
}

impl fmt::Display for Inventory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.machines.iter().filter(|(name, _)| !self.outside.contains(*name)).try_for_each(|(name, machine)| {
            write!(f, "machine {name}: {}", machine.capacity)?;
            machine.observed.iter().try_for_each(|offering| write!(f, ", {offering}"))?;
            machine.catalog_error.iter().try_for_each(|error| write!(f, ", catalog unavailable ({})", Report::new(error.as_ref())))?;
            machine.server.iter().try_for_each(|server| write!(f, ", server {}, {}", server.identity.id, server.observed))?;
            machine.provision.iter().try_for_each(|provision| write!(f, ", {provision}"))?;
            machine.host.iter().try_for_each(|host| write!(f, ", {host}"))?;
            writeln!(f)?;
            self.unscheduled.is_none().then(|| writeln!(f, "  carries {}", machine.requested)).transpose()?;
            machine.services.iter().try_for_each(|(instance, change)| writeln!(f, "  service {instance} {change}"))
        })?;
        self.assets.iter().try_for_each(|(asset, found)| match found {
            Some(Observation { identity, ready, .. }) => writeln!(f, "{asset} at {} is {}", identity.id, if *ready { "ready" } else { "pending" }),
            None => {
                write!(f, "{asset} is absent")?;
                self.quotas.get(asset).into_iter().flatten().try_for_each(|quota| write!(f, ", {quota}"))?;
                writeln!(f)
            }
        })?;
        self.disks.iter().try_for_each(|(name, price)| writeln!(f, "disk {name}: {price}"))?;
        self.filesystems.iter().try_for_each(|(address, price)| {
            write!(f, "{address}: {price}")?;
            self.quotas.get(address).into_iter().flatten().try_for_each(|quota| write!(f, ", {quota}"))?;
            writeln!(f)
        })?;
        self.databases.iter().try_for_each(|(name, offer)| writeln!(f, "database {name}: {offer}"))?;
        self.unoffered.iter().try_for_each(|(name, error)| writeln!(f, "database {name}: offer unavailable ({})", Report::new(error)))?;
        self.buckets.iter().try_for_each(|BucketEvidence { offering, name, standing, bucket, .. }| writeln!(f, "bucket {name} in {offering} {standing}: {bucket}"))?;
        self.platforms.iter().try_for_each(|(image, arches)| writeln!(f, "{image} runs on Linux {}", arches.iter().format(", ")))?;
        self.networks.iter().try_for_each(|network| {
            writeln!(f, "declared network {}: {}", network.id.name(), network.blocks.iter().format(", "))?;
            network.subnets.iter().try_for_each(|subnet| {
                writeln!(f, "  {}: {}", subnet.cidr, subnet.members().format(", "))?;
                subnet.routes.iter().try_for_each(|route| writeln!(f, "    {} via {}", route.to, route.via))
            })?;
            let observed = self.connectivity.get(network.id.name());
            crate::network::observation::write_internet_routes(f, network, observed)?;
            let Some(observed) = observed else { return Ok(()) };
            observed.changes.iter().try_for_each(|(key, action)| writeln!(f, "  {action} {key}"))?;
            let mut guarded = observed.guarded.iter();
            guarded.try_for_each(|(name, groups)| writeln!(f, "  {name} answers what {} admits, as the firewall of this network does not reach it", groups.iter().format(", ")))?;
            observed.internet_access.iter().try_for_each(|access| write!(f, "network {}: {access}", network.id.name()))
        })?;
        self.exposures.iter().try_for_each(|(entrance, exposure)| writeln!(f, "routes enter at {entrance}, {exposure}"))?;
        self.zones.iter().try_for_each(|zone| writeln!(f, "zone {}", zone.observed))?;
        self.holdings.iter().try_for_each(|held| write!(f, "{held}"))?;
        self.overlay.iter().try_for_each(|overlay| writeln!(f, "access: {overlay}"))?;
        self.copies.iter().try_for_each(|(owner, CopiedResource { source, captured, .. })| writeln!(f, "{owner} starts from {source}, captured {captured}"))?;
        self.renamed.iter().try_for_each(|(former, current)| writeln!(f, "rename {former} to {current}, with everything recorded below it"))?;
        self.undeclared.iter().try_for_each(|(target, stays)| writeln!(f, "undeclared: {target} stays{stays}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn each<Subject, Found>(subjects: impl IntoIterator<Item = Subject>, bound: NonZero<usize>, read: impl AsyncFn(Subject) -> Found) -> Vec<Found> {
    stream::iter(subjects).map(|subject| read(subject)).buffered(bound.get()).collect().await
}

async fn offered(Planner { operator, named, bound, review, .. }: &Planner<'_>, placement: &Intent, missing: Vec<Missing>, concerns: impl Fn(&Subject) -> bool) -> Inventory {
    let (document, accounts, bound) = (operator.document, &operator.accounts, *bound);
    let (at, instances) = (Timestamp::now(), &placement.resources.instances);
    let is_offered = |machine: &&zirbana::machine::Machine| !matches!(machine.origin, Origin::Existing(_));
    let orders = named.machines.iter().filter(is_offered).map(|machine| (terms(machine, named), machine)).collect::<BTreeMap<_, _>>();
    let priced = review.shows_prices().then_some(named);
    let zones = named.served_zones(&placement.routes).into_iter().filter(|zone| concerns(&zone.id().into()));
    let hosted = instances.iter().filter_map(|instance| Some((instance, instance.hosting.provider()?))).filter(|(instance, _)| concerns(&instance.address().into()));
    let (offerings, disks, zones, hosted) = tokio::join!(
        each(orders, bound, async |(terms, machine)| (terms, accounts.offering(machine, named, at).await.map_err(Arc::new))),
        each(priced.into_iter().flat_map(|named| &named.disks), bound, async |disk| (disk, accounts.asset_price(Asset::Disk(disk), named, at).await)),
        each(zones, bound, async |zone| {
            let opened = accounts.zone_client(zone).await;
            let ingress = zone.managed().and(named.ingress.as_ref());
            let refusal = ingress.and_then(|ingress| opened.as_ref().ok()?.check_ttl(ingress.ttl.into()).err());
            let found = async {
                let client = opened?;
                let account = client.account().await?;
                Ok::<_, AccountError>(client.zone().clone().map(|native| Zone { account, ..native }))
            };
            (zone.id(), found.await, refusal)
        }),
        each(hosted, bound, async |(instance, offering)| {
            let shares = instance.shares.iter().filter(|share| concerns(&share.owner.clone().into()));
            let (offer, buckets) = tokio::join!(accounts.database_offer(offering, instance.hosting.major(), at), buckets(accounts, offering, shares, bound));
            (instance, offer, buckets)
        }),
    );
    let offerings = offerings.into_iter().collect::<BTreeMap<_, _>>();
    let mut inventory = Inventory {
        missing,
        networks: named.networks.clone(),
        overlay: document.mesh(named).map(ToString::to_string),
        instances: instances.iter().map(|instance| (instance.name().clone(), instance.address())).collect(),
        ..Inventory::default()
    };
    let machines = named.machines.iter().map(|machine| {
        let offered = offerings.get(&terms(machine, named)).filter(|_| is_offered(&machine));
        let catalog_error = offered.and_then(|offered| offered.as_ref().err()).filter(|error| !inventory.explains(&(&machine.id).into(), error)).cloned();
        let observed = offered.and_then(|offered| offered.as_ref().ok()?.clone());
        (machine.id.name().clone(), Machine { capacity: machine.capacity.to_string(), observed, catalog_error, ..Machine::default() })
    });
    inventory.machines = machines.collect();
    for (disk, price) in disks {
        match price {
            Ok(estimate) => inventory.disks.extend(estimate.map(|estimate| (disk.id.name().clone(), estimate))),
            Err(error) if inventory.explains(&(&disk.id).into(), &error) => (),
            Err(error) => inventory.notes.push(Note::UnreadPrice { disk: (&disk.id).into(), reason: Report::new(&error).to_string() }),
        }
    }
    inventory.zones = zones
        .into_iter()
        .filter_map(|(zone, answer, refusal)| {
            inventory.unsupported_ttls.extend(refusal.map(|refusal| (zone.clone(), refused(&Address::from(zone), refusal.to_string()))));
            inventory.settle(zone, answer)
        })
        .collect();
    for (instance, offer, buckets) in hosted {
        match offer {
            Ok(offer) => inventory.databases.extend(offer.map(|offer| (instance.name().clone(), offer))),
            Err(error) if inventory.explains(&instance.address().into(), &error) => (),
            Err(error) => drop(inventory.unoffered.insert(instance.name().clone(), error)),
        }
        for (share, bucket) in inventory.settle(instance.address(), buckets).into_iter().flatten() {
            match inventory.settle(share.owner.clone(), bucket) {
                Some(Some(evidence)) => inventory.buckets.push(evidence),
                Some(None) => match share.origin.id() {
                    Some(id) => inventory.lose(share.owner.clone(), format!("{id} is gone at its supplier")),
                    None => {
                        inventory.observations.insert(share.owner.clone(), ResourceObservation::lost(ObservedState::Current));
                        inventory.notes.push(Note::MissingBucket { bucket: share.owner.clone(), name: share.object().to_owned() });
                    }
                },
                None => (),
            }
        }
    }
    inventory
}

async fn buckets<'placed>(
    accounts: &Accounts,
    offering: &HostedService,
    shares: impl Iterator<Item = &'placed Share>,
    bound: NonZero<usize>,
) -> Result<Vec<(&'placed Share, Result<Option<BucketEvidence>, DeploymentError>)>, DeploymentError> {
    let Some(storage) = accounts.service_storage(offering).await? else { return Ok(Vec::new()) };
    let policies = shares.filter_map(|share| match &share.kind {
        ShareKind::Bucket(policy) => Some((share, policy)),
        ShareKind::Database { .. } | ShareKind::Identity(_) | ShareKind::Prefix => None,
    });
    let read = async |share: &Share, policy: &BucketPolicy| match storage.read(Lookup::Id(share.object())).await? {
        Some(found) => {
            let standing = storage.compare(&found, &bucket_spec(policy)).status();
            Ok(Some(BucketEvidence { owner: share.owner.clone(), offering: offering.clone(), name: share.object().to_owned(), standing, bucket: found.observed }))
        }
        None => Ok(None),
    };
    Ok(each(policies, bound, async |(share, policy)| (share, read(share, policy).await)).await)
}

pub(crate) async fn providers<'plan>(
    planner: &Planner<'_>,
    (placement, state, inventory): (&'plan Placement, &Snapshot, &Inventory),
    concerns: impl Fn(&Subject) -> bool,
) -> Vec<(&'plan Instance<Hosting>, Result<hosted::Change, DeploymentError>)> {
    let connectivity = Connectivity::new((planner.operator.document, planner.named, &planner.operator.project), (placement, state, inventory), |_| None);
    let managed = placement.resources.instances.iter().filter(|instance| hosted::managed(instance).is_some() && instance.hosting.major().is_some() && concerns(&instance.address().into()));
    each(managed, planner.bound, async |instance| (instance, hosted::Change::observe(planner, (placement, &connectivity), instance, state).await)).await
}

pub(crate) fn unread(subject: impl Into<Subject>, reason: impl Into<String>) -> DeploymentError { DeploymentError::reported(FailureClass::Unavailable, reason).at(subject) }

fn gone(address: &Address, origin: &Origin, state: &Snapshot) -> Option<String> {
    let recorded = state.acquired(address, origin, None).ok().flatten();
    let recorded = recorded.map(|held| format!("{} is gone at its supplier. Once its declaration is out, `destroy` drops its record", held.identity.id));
    recorded.or_else(|| origin.id().map(|id| format!("{id} is gone at its supplier")))
}

pub(crate) struct Unresolved {
    pub address: Option<Address>,
    pub class: FailureClass,
    pub reason: String,
}

fn is_about(held: Option<&Subject>, subject: Option<&Subject>) -> bool {
    held == subject || matches!((held, subject), (Some(Subject::Declared(held)), Some(Subject::Declared(part))) if held.contains(part))
}

fn causes(failure: &DeploymentError) -> Vec<(Option<&Subject>, FailureClass, String)> {
    match failure {
        DeploymentError::Failed(errors) => errors.iter().flat_map(causes).collect(),
        DeploymentError::At { subject, source } => vec![(Some(subject), source.class(), Report::new(source.as_ref()).to_string())],
        DeploymentError::Refused { refusals, .. } => refusals.iter().map(|refusal| (Some(&refusal.at.subject), FailureClass::Refused, refusal.reason.to_string())).collect(),
        failure => vec![(None, failure.class(), Report::new(failure).to_string())],
    }
}

impl Inventory {
    pub(crate) fn settle<T>(&mut self, subject: impl Into<Subject>, reading: Result<T, impl Into<DeploymentError>>) -> Option<T> {
        reading.map_err(|source| self.fail([source.into().at(subject)])).ok()
    }

    fn fail(&mut self, failures: impl IntoIterator<Item = DeploymentError>) {
        for failure in failures {
            let told = causes(&failure);
            let is_told = |(subject, _, reason): &(Option<&Subject>, FailureClass, String)| self.failures.iter().flat_map(causes).any(|(held, _, known)| known == *reason && is_about(held, *subject));
            let is_explained = matches!(&failure, DeploymentError::At { subject, source: DeploymentError::Foreign(error) } if error.downcast_ref().is_some_and(|error| self.explains(subject, error)));
            if is_explained || told.iter().all(is_told) {
                continue;
            }
            let tells = |address: Address, error: &AccountError| {
                let (subject, reason) = (Subject::from(address), Report::new(error).to_string());
                told.iter().any(|(held, _, known)| *known == reason && is_about(Some(&subject), *held))
            };
            self.unoffered.retain(|name, error| self.instances.get(name).is_none_or(|address| !tells(address.clone(), error)));
            self.machines.iter_mut().for_each(|(name, machine)| drop(machine.catalog_error.take_if(|error| tells(Segment::Machine(name.clone()).into(), error))));
            self.failures.push(failure);
        }
    }

    fn enter(&mut self, address: Address, observation: ResourceObservation) {
        if let ObservedState::Unread(reason) = &observation.state {
            self.fail([unread(address.clone(), reason.clone())]);
        }
        self.observations.insert(address, observation);
    }

    pub(crate) fn read(&mut self, observed: impl IntoIterator<Item = (Address, Result<ResourceObservation, DeploymentError>)>) {
        for (address, found) in observed {
            self.settle(address.clone(), found).into_iter().for_each(|observation| self.enter(address.clone(), observation));
        }
    }

    fn lose(&mut self, address: Address, reason: String) { self.enter(address, ResourceObservation::lost(ObservedState::Unread(reason))); }

    fn explains(&self, subject: &Subject, error: &AccountError) -> bool {
        let AccountError::MissingCredential { credential, .. } = error else { return false };
        self.missing.iter().any(|missing| missing.credential.as_ref() == Some(credential) && is_about(Some(&missing.refusal.at.subject), Some(subject)))
    }

    pub(crate) fn narrow(&mut self, concerns: impl Fn(&Subject) -> bool) {
        let is_ours = |address: &Address| concerns(&address.clone().into());
        self.failures.retain(|failure| causes(failure).into_iter().any(|(subject, ..)| subject.is_none_or(&concerns)));
        self.missing.retain(|missing| concerns(&missing.refusal.at.subject));
        self.assets.retain(|(address, _)| is_ours(address));
        self.quotas.retain(|address, _| is_ours(address));
        self.disks.retain(|name, _| is_ours(&Segment::Disk(name.clone()).into()));
        self.filesystems.retain(|address, _| is_ours(address));
        self.databases.retain(|name, _| self.instances.get(name).is_none_or(is_ours));
        self.unoffered.retain(|name, _| self.instances.get(name).is_none_or(is_ours));
        self.buckets.retain(|evidence| is_ours(&evidence.owner));
        self.outside = self.machines.keys().filter(|name| !is_ours(&Segment::Machine((*name).clone()).into())).cloned().collect();
    }

    pub(crate) async fn observe(
        planner: &Planner<'_>,
        requested: &Intent,
        missing: Vec<Missing>,
        stored: Result<Snapshot, DeploymentError>,
        concerns: impl Fn(&Subject) -> bool,
    ) -> Result<(Self, Observed), DeploymentError> {
        let Planner { operator, named, bound, .. } = planner;
        let topology = operator.topology(named, named.public_ingress(&requested.routes));
        let (accounts, unrecorded, bound) = (&operator.accounts, Snapshot::default(), *bound);
        let instances = &requested.resources.instances;
        let selected = |address: &Address| concerns(&address.clone().into());
        let look_up = async |held: &Snapshot| {
            let databases = instances.iter().filter_map(|instance| Some((instance.address(), hosted::managed(instance)?))).collect();
            let (tunnels, connections) = (edge::tunnels(named).into_keys().filter(selected), operator.connections(named));
            let clusters = named.clusters.iter().map(|cluster| (Address::from(&cluster.id), cluster)).filter(|(address, _)| selected(address));
            tokio::join!(
                each(instances, bound, async |instance| {
                    let needed = hosted::managed(instance).is_none() || concerns(&instance.address().into());
                    OptionFuture::from(needed.then(|| hosted::major(instance, named, accounts, held))).await
                }),
                storage::observe(named, accounts, held, bound),
                filesystems::observe(planner, held, selected),
                each(tunnels, bound, async |tunnel| {
                    let found = edge::observe(named, accounts, &tunnel, held).await;
                    (tunnel, found)
                }),
                each(clusters, bound, async |(address, cluster)| {
                    let found = namespaces::observe(&connections, cluster, held).await;
                    (address, found)
                }),
                async { Surveying { planner, topology: &topology, state: held, databases, .. }.read(selected).await },
            )
        };
        let observing = async {
            let (held, connections) = (stored.as_ref().ok(), operator.connections(named));
            let seeing = held.map(|held| {
                each(named.hosts().filter(move |machine| !held.is_down(machine.id.name())), bound, async |machine| (machine, observe_machine(planner, requested, &connections, machine, held).await))
            });
            tokio::join!(OptionFuture::from(seeing), topology.observe(held.unwrap_or(&unrecorded), bound), OptionFuture::from(held.map(|held| Box::pin(look_up(held)))),)
        };
        let (mut inventory, (seen, networks, recorded)) = tokio::join!(offered(planner, requested, missing, &concerns), Box::pin(observing));
        let state = inventory.settle(&named.id, stored);
        state.iter().for_each(|held| inventory.observations.retain(|address, _| held.work(address).is_some()));
        let seen = seen.zip(state.as_ref()).into_iter().flat_map(|(seen, held)| seen.into_iter().map(move |(machine, seen)| (machine, seen, held)));
        let machines = seen.filter_map(|(machine, seen, held)| inventory.admit(machine, seen, held)).collect::<BTreeMap<_, _>>();
        let networks = inventory.settle(&named.id, networks).unwrap_or_default();
        inventory.connectivity = networks.into_iter().filter_map(|(name, result)| Some((name.clone(), inventory.settle(Segment::Network(name), result)?))).collect();
        inventory.operator_access(named, planner.is_whole());
        let Some((held, (majors, assets, shared, tunnels, clusters, (holdings, conflicts)))) = state.as_ref().zip(recorded) else {
            return Ok((inventory, Observed { machines, state, majors: Vec::new() }));
        };
        let shares = instances.iter().flat_map(|instance| &instance.shares).filter(|share| held.work(&share.owner).is_some());
        let supplied = shares.filter_map(|share| {
            let BucketEvidence { owner, name, bucket, .. } = inventory.buckets.iter().find(|evidence| evidence.owner == share.owner)?;
            let declared = if let (ShareKind::Bucket(policy), false) = (&share.kind, share.is_read()) { Some(policy) } else { None };
            let fields = BTreeMap::from([(Some(name.clone()), object_storage::fields(owner, declared, held, bucket))]);
            Some((owner.clone(), ResourceObservation { fields, ..ObservedState::Current.into() }))
        });
        inventory.observations.extend(supplied);
        let majors = iter::zip(instances, majors).map(|(instance, major)| {
            let Some(major) = major else { return instance.hosting.major() };
            let default = || inventory.databases.get(instance.name()).and_then(offers::Offer::default_major);
            let major = major.and_then(|major| match major.or_else(default) {
                None if hosted::managed(instance).is_some() && !inventory.unoffered.contains_key(instance.name()) =>
                    Err(unsupported_by(instance.name(), "the provider listed no available PostgreSQL major")),
                major => Ok(major),
            });
            inventory.settle(instance.address(), major).flatten()
        });
        let majors = majors.collect();
        let connections = operator.connections(named);
        for (address, asset) in assets {
            let Some(asset) = inventory.settle(address.clone(), asset) else { continue };
            let restarted = asset.restarted(&connections, held, |name| inventory.machines.get(name)?.server.as_ref()).await;
            inventory.settle(address.child(Segment::Attachment), restarted).flatten().into_iter().for_each(|source| inventory.restart(&source));
            if let Some(quotas) = asset.quotas {
                let (quotas, unread): (Vec<_>, Vec<_>) = quotas.into_iter().partition_result();
                inventory.notes.extend(unread.iter().map(|error| Note::UnreadQuota { order: address.clone(), reason: Report::new(error).to_string() }));
                inventory.quotas.insert(address.clone(), quotas);
            }
            asset.parts.into_iter().for_each(|(part, observation)| inventory.enter(part, observation));
            inventory.assets.push((address, asset.found));
        }
        inventory.supply(shared);
        let filesystems = named.disks.iter().filter(|disk| !disk.detached).filter_map(|disk| {
            let (address, filesystem) = (Address::from(&disk.id), disk.filesystem?);
            let found = inventory.assets.iter().find(|(asset, _)| *asset == address)?.1.as_ref()?;
            let (reached, server) = (machines.get(disk.on.name())?, inventory.machines.get(disk.on.name())?.server.as_ref()?);
            let provider = named.machines.iter().find(|machine| machine.id == disk.on).and_then(|machine| provider(&machine.capacity))?;
            Some((address, filesystem, found, reached, server, provider))
        });
        let filesystems = each(filesystems, bound, async |(address, filesystem, found, reached, server, provider)| {
            let observing = async {
                let Some(guest) = storage::filesystems::GuestDisk::of(&address, provider, found, server)? else { return Ok(ObservedState::Differs(NEBTreeSet::new("mount".to_owned())).into()) };
                guest.observe(&reached.connection.clone().into(), (&operator.document.backend, named.id.name()), filesystem, held).await
            };
            let observed = observing.await;
            (address.child(Segment::Filesystem), observed)
        })
        .await;
        inventory.read(filesystems);
        for (address, found) in clusters {
            let subject = Subject::from(address.clone());
            if inventory.missing.iter().all(|missing| missing.refusal.at.subject != subject) {
                let Some((observation, contents)) = inventory.settle(subject, found) else { continue };
                inventory.enter(address.clone(), observation);
                contents.iter().flat_map(|contents| &contents.lost).for_each(|(volume, reason)| inventory.lose(volume.clone(), reason.clone()));
                inventory.contents.extend(contents.map(|contents| (address, contents)));
            }
        }
        for (tunnel, result) in tunnels {
            let observed = inventory.settle(tunnel.clone(), result).map(|found| (tunnel, found));
            observed.into_iter().for_each(|(address, found)| {
                match &found {
                    Some(found) => drop(inventory.observations.insert(address.clone(), edge::observation((held, &operator.project), &address, requested.routes.iter(), found))),
                    None => gone(&address, &Origin::Create, held).into_iter().for_each(|reason| inventory.lose(address.clone(), reason)),
                }
                inventory.tunnels.insert(address, found);
            });
        }
        for (address, zone, origin) in dns::declared(named).filter(|(address, ..)| selected(address)) {
            let Some(serving) = inventory.zones.iter().find(|found| found.observed.serves(zone.id().domain().as_ref())) else { continue };
            let observed = dns::observe_zone(held, &address, origin, serving);
            let observed = inventory.settle(address.clone(), observed);
            inventory.observations.extend(observed.map(|observed| (address, observed)));
        }
        let login = |name: &Name| machines.get(name).map(|reached: &Reached| &reached.connection);
        inventory.observations.extend(topology.observations(&inventory.connectivity, held, login, bound).await);
        inventory.observe_mesh(planner, held, &machines).await;
        inventory.holdings = holdings;
        let emptied = inventory.machines.iter().filter(|(_, machine)| machine.empties_temporary_disk());
        inventory.notes.extend(emptied.map(|(name, _)| Note::EmptiedDisk { machine: Segment::Machine(name.clone()).into() }));
        inventory.fail(conflicts);
        Ok((inventory, Observed { machines, state, majors }))
    }

    fn admit(&mut self, machine: &zirbana::machine::Machine, seen: Result<Access<(Facts, Option<HostSettings>, Reached)>, DeploymentError>, state: &Snapshot) -> Option<(Name, Reached)> {
        let (name, at) = (machine.id.name(), Address::from(&machine.id));
        let is_lost = |error: &&DeploymentError| matches!(error, DeploymentError::Provider(error) if error.refusal() == Some(zirbana_accounts::Refusal::Absent));
        let loss = seen.as_ref().err().filter(is_lost).filter(|_| state.work(&at).is_some());
        self.observations.extend(loss.map(|error| (at.clone(), ResourceObservation::lost(ObservedState::Unread(Report::new(error).to_string())))));
        let Access { instance, connection, provision } = self.settle(at.clone(), seen)?;
        let reviewed = provision.as_ref().copied().map_err(|error| causes(error).into_iter().map(|(.., reason)| reason).join("; "));
        self.observations.extend(instance.as_ref().map(|server| (at.clone(), servers::observation(machine, server, reviewed, state))));
        let provision = self.settle(at.clone(), provision).flatten();
        let connected = self.settle(at, connection).flatten();
        let machine = self.machines.get_mut(name)?;
        (machine.server, machine.provision) = (instance, provision);
        let (host, settings, reached) = connected?;
        (machine.host, machine.settings) = (Some(host), settings);
        Some((name.clone(), reached))
    }

    fn restart(&mut self, name: &Name) {
        let Some(machine) = self.machines.get_mut(name).filter(|machine| machine.provision.is_none()) else { return };
        machine.provision = Some(Provision::Start);
        let observation = self.observations.get_mut(&machine_address(name, None)).filter(|observation| observation.state == ObservedState::Current);
        observation.into_iter().for_each(|observation| observation.state = machine.provision.into());
    }

    pub(crate) fn configure(&mut self, planner: &Planner<'_>, placement: Option<&Placement>, reached: &BTreeMap<Name, Reached>, state: &Snapshot) {
        let (operator, named, inventory) = (&planner.operator, planner.named, &*self);
        let connectivity = placement.map(|placement| Connectivity::new((operator.document, named, &operator.project), (placement, state, inventory), |_| None));
        let apart = connectivity.iter().flat_map(Connectivity::apart).collect_vec();
        let hosts = HostReview { project: &operator.project, mesh: operator.document.mesh(named), state, connectivity: connectivity.as_ref() };
        let is_changed = |runtime: &Address| {
            let covers = |placement: &Placement| resources::includes_subject(&placement.selection, true, (named, &placement.routes), &runtime.clone().into());
            !matches!(planner.review, Review::Drift) && (planner.is_whole() || placement.is_some_and(covers))
        };
        let observed = named.machines.iter().map(|machine| {
            let (name, runtime) = (machine.id.name(), Address::from(&machine.id).child(Segment::Runtime));
            let host = reached.get(name).zip(inventory.machines.get(name)).and_then(|(reached, seen)| Some((&reached.connection, seen.host.as_ref()?, seen.settings.as_ref()?)));
            let refusals = host.filter(|_| is_changed(&runtime)).map_or_default(|host| hosts.refusals(machine, host, planner.is_whole()));
            let refusals = refusals.into_iter().map(|refusal| DeploymentError::reported(FailureClass::Refused, refusal.to_string()).at(runtime.clone())).collect::<Vec<_>>();
            (hosts.observation(machine, host).map(|observation| (runtime, observation)), refusals)
        });
        let (observations, refusals): (Vec<_>, Vec<_>) = observed.unzip();
        self.observations.extend(observations.into_iter().flatten());
        self.fail(refusals.into_iter().flatten().chain(apart));
    }

    async fn observe_mesh(&mut self, planner: &Planner<'_>, state: &Snapshot, reached: &BTreeMap<Name, Reached>) {
        let interfaces = self.machines.values().filter_map(|machine| machine.host.as_ref()?.connectivity.0.as_ref().ok()).flatten();
        let used = interfaces.flat_map(|interface| &interface.addresses).map(|address| address.network).collect_vec();
        let Planner { operator, named, bound, review, .. } = planner;
        let Some(declared) = operator.document.mesh(named) else { return };
        let is_changed = |machine: &Id<{ Kind::Machine }>| planner.is_whole() || review.machine().is_some_and(|cut| cut.machine == machine);
        let Some(mesh) = self.settle(&named.id, DeclaredMesh::new((&operator.project, declared, named), state, used, is_changed)) else { return };
        let located = reported((operator.document, named), (self, Some(state)), |_| None);
        let known = planner.named.machines.iter().filter_map(|machine| {
            let seen = self.machines.get(machine.id.name())?;
            let public = Reported { facts: Some(seen.host.as_ref()?), server: seen.server.as_ref() }.public(machine).unwrap_or_default();
            Some((machine.id.clone(), MeshHost::new(located.get(&machine.id.clone().into())?, &public)))
        });
        let clients = planner.named.machines.iter().filter_map(|machine| Some((machine.id.clone(), reached.get(machine.id.name())?.connection.clone())));
        let observed = mesh.observe((&operator.accounts, named, *bound), (&known.collect(), &clients.collect()), state).await;
        let observed = self.settle(Address::from(Segment::Mesh(mesh.id)), observed);
        self.mesh = Some(mesh);
        let Some((states, notes)) = observed else { return };
        states.into_iter().for_each(|(address, state)| self.enter(address, state.into()));
        self.notes.extend(notes);
    }

    pub(crate) fn manage(&mut self, hosted: Vec<(&Instance<Hosting>, Result<hosted::Change, DeploymentError>)>, state: &Snapshot) {
        for (instance, change) in hosted {
            let runtime = instance.address().child(Segment::Runtime);
            let Some(change) = self.settle(instance.address(), change) else { continue };
            self.observations.insert(runtime, change.observation(state));
            let Some(()) = self.settle(instance.address(), change.supported()) else { continue };
            self.notes.extend(change.admissions().map(|admission| Note::Admission { server: instance.address(), admission }));
            self.managed.insert(instance.name().clone(), change);
        }
    }

    pub(crate) fn relate(&mut self, exchange: MessageExchange, state: &Snapshot, concerns: impl Fn(&Subject) -> bool) {
        let (observations, failures) = exchange.observations(state);
        self.observations.extend(observations);
        self.fail(failures.into_iter().filter(|(queue, _)| concerns(&queue.clone().into())).map(|(queue, failure)| failure.at(queue)));
        self.exchange = Arc::new(exchange);
    }

    pub(crate) fn depart(&mut self, planner: &Planner<'_>, requested: &Intent, state: &Snapshot) {
        let named = planner.named;
        self.coverage = Some(crate::continuity::Coverage::of(&requested.resources.instances, named, Some(state)));
        self.renamed.clone_from(&state.moving);
        let undeclared = crate::retirement::selection::undeclared(state, named, |address| crate::network::ingress::declares(requested, address));
        let leaving = planner.operator.topology(named, None).obsolete(state);
        let undeclared = undeclared.into_iter().filter(|address| !leaving.contains(address));
        let awaited = self.exchange.awaited().into_iter().map(|name| (state.services.address(&name), Stays::Awaited));
        let former = state.former(named).map(|machine| ((&machine.id).into(), Stays::Former));
        let users = planner.intended.map_or_else(|| borrowers(&state.grants), |intended| intended.users.clone());
        let departed = state.departed(named).map(|machine| {
            let stays = Stays::lent(&users, &machine).unwrap_or(Stays::Read);
            (machine, stays)
        });
        let kept = planner.intended.into_iter().flat_map(Intended::undeclared);
        self.undeclared = undeclared.map(|address| (address.clone(), Stays::of(state, &users, &address))).chain(departed).chain(former).chain(kept).chain(awaited).collect();
    }

    fn operator_access(&mut self, named: &Environment, whole: bool) {
        let exposed = named.networks.iter().flat_map(|network| named.public_ssh(network).map(move |(machine, port)| (network, &machine.id, port)));
        let affected = exposed.filter_map(|(network, machine, port)| {
            let access = self.connectivity.get(network.id.name())?.internet_access.as_ref()?;
            let member = self.machines.get(machine.name())?;
            match &member.host {
                None if member.server.is_some() && member.provision.is_none() && !access.admits_operators(port) => Some(Either::Left((network.id.name().clone(), [machine.name().clone()]))),
                Some(host) if whole => {
                    let caller = host.login?.0.ip();
                    access.shuts_out(caller, port).then(|| {
                        let closing = Address::from(&network.id).child(Segment::Ingress).child(Segment::Release);
                        let reason =
                            format!("closing its former rules would shut out {caller}, from where this run logs in to {machine}. Add it to `operators`, or run `apply` from an address in them");
                        Either::Right(DeploymentError::reported(FailureClass::Refused, reason).at(closing))
                    })
                }
                Some(_) | None => None,
            }
        });
        let (excluded, shut_out): (Vec<_>, Vec<_>) = affected.partition_map(core::convert::identity);
        self.excluded = grouped(excluded);
        self.fail(shut_out);
    }

    pub(crate) fn is_silent(&self, machine: &Name) -> bool { self.machines.get(machine).is_none_or(|held| held.provision.is_none() && held.host.as_ref().is_none_or(|host| host.docker.is_silent())) }

    pub(crate) fn excluded_operators(&self) -> impl Iterator<Item = &Name> {
        self.excluded.iter().filter(|(_, members)| members.iter().any(|member| !self.outside.contains(member))).map(|(name, _)| name)
    }

    #[must_use]
    pub fn is_partial(&self) -> bool { self.unscheduled.is_some() || self.unresolved().next().is_some() }

    #[must_use]
    pub(crate) fn is_blocked(&self) -> bool { self.unscheduled.is_some() || self.unresolved().any(|unresolved| unresolved.address.is_none()) }

    pub(crate) fn unresolved(&self) -> impl Iterator<Item = Unresolved> {
        let scoped = |subject: &Subject| match subject {
            Subject::Declared(address) if !matches!(address.root(), Segment::Environment(_)) => Some(address.clone()),
            Subject::Declared(_) | Subject::Backend | Subject::Local => None,
        };
        let failures = self.failures.iter().flat_map(causes).map(move |(subject, class, reason)| Unresolved { address: subject.and_then(scoped), class, reason });
        let missing = self.missing.iter().map(move |Missing { refusal, .. }| Unresolved { address: scoped(&refusal.at.subject), class: FailureClass::Refused, reason: refusal.reason.to_string() });
        let buckets = self.buckets.iter().filter(|evidence| evidence.standing != SyncStatus::Synced);
        let buckets = buckets.map(|BucketEvidence { owner, name, standing, .. }| {
            let class = if matches!(standing, SyncStatus::Refused(_)) { FailureClass::Refused } else { FailureClass::Unavailable };
            Unresolved { address: Some(owner.clone()), class, reason: format!("its bucket {name} {standing}") }
        });
        let is_ordered = |name: &Name| self.managed.get(name).is_none_or(|change| !matches!(change.action(), Action::Keep | Action::Read));
        let doubted = self.databases.iter().filter(|(_, offer)| !offer.restrictions.is_empty()).map(|(name, offer)| (name, FailureClass::Refused, offer.restrictions.iter().join(", ")));
        let databases = doubted.chain(self.unoffered.iter().map(|(name, error)| (name, FailureClass::Unavailable, Report::new(error).to_string()))).filter(move |(name, ..)| is_ordered(name));
        let databases = databases.map(|(name, class, doubts)| (self.instances.get(name).cloned(), class, doubts));
        let machines = self.machines.iter().filter(|(name, _)| !self.outside.contains(*name));
        let machines = machines.filter_map(|(name, machine)| Some((Some(Segment::Machine(name.clone()).into()), FailureClass::Unavailable, machine.doubts()?)));
        let offers = databases.chain(machines).map(|(address, class, doubts)| Unresolved { address, class, reason: format!("its offer holds it back: {doubts}") });
        failures.chain(missing).chain(buckets).chain(offers)
    }
}

impl Planner<'_> {
    fn runs_containers(&self, requested: &Intent, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> bool {
        let Resources { containers, instances, volumes, .. } = &requested.resources;
        let servers = instances.iter().filter_map(|instance| if let Hosting::Machines { on, .. } = &instance.hosting { Some(on) } else { None });
        let workloads = requested.processes.iter().map(|run| &run.on).chain(containers.iter().map(|container| &container.on)).chain(volumes.iter().map(|volume| &volume.on));
        let builds = self.named.machines.iter().any(|declared| declared.id == *machine && self.named.builds.reserves(declared));
        let is_used = workloads.chain(servers).any(|on| on.machines().any(|on| on == machine)) || builds || requested.entrances.contains(machine);
        is_used || state.record(&machine_address(machine.name(), Some(Segment::Runtime))).and_then(|record| record.outputs()?.values.engine()).is_some()
    }
}

pub(crate) struct Observed {
    pub machines: BTreeMap<Name, Reached>,
    pub state: Option<Snapshot>,
    pub majors: Vec<Option<NonZero<u16>>>,
}

pub(crate) fn gpu_workloads<'placement>(project: &Project, requested: &'placement Intent, machine: &Id<{ Kind::Machine }>) -> GpuWorkloads<'placement> {
    let here = requested.processes.iter().filter(|run| run.on.machines().any(|on| on == machine));
    let here = here.map(|run| (run, run.on.copies.per_machine()));
    GpuWorkloads::new(here, |process, replica| process_name(project, process.app.name(), &process.process, replica))
}

async fn observe_machine(
    planner: &Planner<'_>,
    requested: &Intent,
    connections: &Connections<'_>,
    machine: &zirbana::machine::Machine,
    state: &Snapshot,
) -> Result<Access<(Facts, Option<HostSettings>, Reached)>, DeploymentError> {
    let Access { instance, connection, provision } = servers::observe(connections, machine, state).await?;
    let (project, registries) = (&planner.operator.project, registries(planner.operator.document));
    let reached = async {
        let Some(connection) = connection? else { return Ok(None) };
        let workloads = gpu_workloads(project, requested, &machine.id);
        let containers = planner.runs_containers(requested, &machine.id, state).then_some((project, &workloads, &registries));
        let at = Instant::now();
        let settings = planner.review.reports_drift().then(|| HostSettings::read(&connection, project, (planner.named, machine), state));
        let (observed, settings) = tokio::join!(Box::pin(hosts::observe(&connection, containers, planner.bound)), OptionFuture::from(settings));
        let (host, engine) = observed?;
        let registry = planner.operator.registry()?;
        let engine = engine.map(|Engine { docker, daemon, observed }| Engine { docker: docker.with_registry(registry), daemon, observed });
        if planner.named.maintenance.is_some()
            && let Ok(distribution) = &host.machine.distribution.0
            && !zirbana_maintenance::supports(distribution)
        {
            return Err(servers::unsupported(machine, format!("security updates are unavailable on {distribution}")));
        }
        Ok(Some((host, settings, Reached { connection, engine, at })))
    };
    Ok(Access { instance, connection: reached.await, provision })
}
