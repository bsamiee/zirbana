use core::{fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, sync::Arc};

use bytesize::ByteSize;
use futures::{StreamExt, future::OptionFuture, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana::environment::Environment;
use zirbana::errors::{Subject, grouped};
use zirbana::hosting::{HostedService, Replicas};
use zirbana::machine::assets::Asset;
use zirbana::network::{Mesh, Vpc};
use zirbana::reference::{Address, Origin, Segment, ZoneId};
use zirbana::{machine::Capacity, machine::Reach, names::Name};
use zirbana_accounts::{Lookup, Observation, SyncStatus};
use zirbana_compute::{machines, offers::Offering, quotas::Quota};
use zirbana_costs::prices::Estimate;
use zirbana_dns::zones::Zone;
use zirbana_managed_databases::offers;
use zirbana_mesh_networks::peers::Peer;
use zirbana_object_storage::buckets::Bucket;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::services::{BucketPolicy, ServicePlacement, Share, ShareKind};
use zirbana_provisioning::graph::{Action, DataEffect};

use self::holdings::Surveying;
use crate::DeploymentError;
use crate::accounts::compute::provider;
use crate::accounts::requirements::Missing;
use crate::accounts::suppliers::unsupported_by;
use crate::accounts::{AccountError, Accounts, AssetDetails};
use crate::changes::{ObservedState, ResourceObservation};
use crate::errors::ErrorReport;
use crate::machines::connections::Connections;
use crate::machines::servers::{self, Access};
use crate::machines::{registries, storage};
use crate::network::Topology;
use crate::network::connectivity::ConsumerPaths;
use crate::network::ingress::{Exposure, dns, edge};
use crate::plan::Planner;
use crate::retirement::services::holds_data;
use crate::services::{bucket_spec, hosted};
use crate::state::Snapshot;
use crate::state::copies::CopiedResource;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod demand;
pub mod holdings;
pub mod rollout;
pub mod ssh;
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
    pub connectivity: BTreeMap<Name, crate::network::Network>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure: Option<Exposure>,
    #[serde(skip)]
    pub(crate) consumers: BTreeMap<Name, ConsumerPaths>,
    #[schemars(with = "BTreeMap<String, Vec<String>>")]
    pub platforms: BTreeMap<String, Vec<Arch>>,
    pub zones: Vec<Observation<Zone>>,
    #[serde(skip)]
    unsupported_ttls: BTreeMap<ZoneId, DeploymentError>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub holdings: Vec<holdings::Holdings>,
    pub overlay: Option<String>,
    pub peers: Vec<Observation<Peer>>,
    #[serde_as(as = "Option<ErrorReport>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub unscheduled: Option<DeploymentError>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub copies: BTreeMap<Address, CopiedResource>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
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
    pub(crate) standing: BTreeSet<Address>,
    #[serde(skip)]
    pub(crate) live: BTreeMap<Address, ResourceObservation>,
    #[serde(skip)]
    pub(crate) evidence: BTreeMap<Address, Vec<crate::changes::comparison::Field>>,
    #[serde(skip)]
    pub(crate) absent: BTreeSet<Address>,
    #[serde(skip)]
    pub(crate) tunnels: BTreeMap<Address, Option<Observation<zirbana_edge::Tunnel>>>,
    #[serde(skip)]
    pub(crate) leaving: BTreeMap<Address, Name>,
    #[serde(skip)]
    pub(crate) awaited: BTreeSet<Name>,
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
    #[display(" as it is, and the next complete `apply` forgets it")]
    Read,
    #[display(" as it is until `destroy` empties it")]
    Former,
}

impl Stays {
    pub(crate) fn of(state: &Snapshot, address: &Address) -> Self {
        match state.protection(address) {
            _ if state.is_borrowed(address) => Self::Read,
            Some(protected) => Self::Protected(protected.clone()),
            None if holds_data(state, address) => Self::Data,
            None => Self::Undeclared,
        }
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boot_price: Option<Estimate>,
    #[serde_as(as = "Option<ErrorReport>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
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
    fn empties_temporary_disk(&self) -> bool {
        let is_stopped = matches!(self.provision, Some(Provision::Resize | Provision::Start));
        is_stopped && self.server.as_ref().is_some_and(|server| server.observed.temporary_disk && server.observed.power == machines::PowerState::Running)
    }

    pub(crate) const fn stands(&self) -> bool { self.server.is_some() && matches!(self.provision, None | Some(Provision::Initialize)) }

    fn doubts(&self) -> Option<String> {
        let Self { observed, catalog_error, .. } = Some(self).filter(|machine| matches!(machine.provision, Some(Provision::Allocate | Provision::Resize)))?;
        let unavailable = observed.as_ref().filter(|offering| offering.offer.is_unavailable()).map(|_| "the provider reports no available location".to_owned());
        let unlisted = catalog_error.iter().map(|error| Report::new(error.as_ref()).to_string());
        let doubts = unlisted.chain(unavailable).join(", ");
        (!doubts.is_empty()).then_some(doubts)
    }
}

pub(crate) struct Reached {
    pub connection: zirbana_ssh::Client,
    pub engine: Option<ssh::Engine>,
}

impl Reached {
    pub(crate) fn host(machine: &zirbana::machine::Machine, standing: Option<&Self>) -> Option<String> {
        standing.map(|reached| reached.connection.host().to_owned()).or_else(|| if let Capacity::Ssh(ssh) = &machine.capacity { Some(ssh.host.to_string()) } else { None })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Provision {
    #[display("allocate provider server")]
    Allocate,
    #[display("complete server initialization")]
    Initialize,
    #[display("adopt provider server")]
    Adopt,
    #[display("resize provider server with downtime")]
    Resize,
    #[display("start provider server")]
    Start,
}

impl Provision {
    #[must_use]
    pub const fn is_reconnecting(self) -> bool {
        match self {
            Self::Allocate | Self::Initialize | Self::Resize | Self::Start => true,
            Self::Adopt => false,
        }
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
            machine.boot_price.iter().try_for_each(|price| writeln!(f, "  boot disk: {price}"))?;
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
        self.databases.iter().try_for_each(|(name, offer)| writeln!(f, "database {name}: {offer}"))?;
        self.unoffered.iter().try_for_each(|(name, error)| writeln!(f, "database {name}: offer unavailable ({})", Report::new(error)))?;
        self.buckets.iter().try_for_each(|BucketEvidence { offering, name, standing, bucket, .. }| writeln!(f, "bucket {name} in {offering} {standing}: {bucket}"))?;
        self.platforms.iter().try_for_each(|(image, arches)| writeln!(f, "{image} runs on Linux {}", arches.iter().format(", ")))?;
        self.networks.iter().try_for_each(|network| {
            writeln!(f, "declared network {}: {}", network.id.name(), network.blocks.iter().format(", "))?;
            network.subnets.iter().try_for_each(|subnet| {
                writeln!(f, "  {}: {}", subnet.cidr, subnet.machines.iter().format(", "))?;
                subnet.routes.iter().try_for_each(|route| writeln!(f, "    {} via {}", route.to, route.via))
            })?;
            let observed = self.connectivity.get(network.id.name());
            crate::network::internet(f, network, observed)?;
            observed.into_iter().flat_map(|observed| &observed.changes).try_for_each(|(key, action)| writeln!(f, "  {action} {key}"))?;
            observed.and_then(|observed| observed.internet_access.as_ref()).iter().try_for_each(|access| write!(f, "network {}: {access}", network.id.name()))
        })?;
        self.exposure.iter().try_for_each(|exposure| writeln!(f, "{exposure}"))?;
        self.zones.iter().try_for_each(|zone| writeln!(f, "zone {}", zone.observed))?;
        self.holdings.iter().try_for_each(|held| write!(f, "{held}"))?;
        self.overlay.iter().try_for_each(|overlay| writeln!(f, "access: {overlay}"))?;
        self.peers.iter().try_for_each(|peer| {
            let connected = peer.observed.connected.map_or("unknown", |is_connected| if is_connected { "connected" } else { "disconnected" });
            writeln!(f, "  candidate {} [{}] ({connected}): {}", peer.name.as_deref().unwrap_or_default(), peer.identity.id, peer.observed.addresses.iter().format(", "))
        })?;
        self.copies.iter().try_for_each(|(owner, CopiedResource { source, captured, .. })| writeln!(f, "{owner} starts from {source}, captured {captured}"))?;
        self.renamed.iter().try_for_each(|(former, current)| writeln!(f, "rename {former} to {current}, with everything recorded below it"))?;
        self.undeclared.iter().try_for_each(|(target, stays)| writeln!(f, "undeclared: {target} stays{stays}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn each<Subject, Found>(subjects: impl IntoIterator<Item = Subject>, bound: NonZero<usize>, read: impl AsyncFn(Subject) -> Found) -> Vec<Found> {
    stream::iter(subjects).map(|subject| read(subject)).buffered(bound.get()).collect().await
}

async fn offered(Planner { operator, named, bound, .. }: &Planner<'_>, placement: &Intent, missing: Vec<Missing>, concerns: impl Fn(&Subject) -> bool) -> Inventory {
    let (document, accounts, bound) = (operator.document, &operator.accounts, *bound);
    let (at, instances) = (Timestamp::now(), &placement.resources.instances);
    let is_offered = |machine: &&zirbana::machine::Machine| !matches!(machine.origin, Origin::Existing(_));
    let capacities = named.machines.iter().filter(is_offered).map(|machine| &machine.capacity).collect::<BTreeSet<_>>();
    let boots = named.machines.iter().filter(is_offered);
    let zones = named.served_zones(&placement.routes).into_iter().filter(|zone| concerns(&zone.id().into()));
    let hosted = instances.iter().filter_map(|instance| Some((instance, instance.placed.provider()?))).filter(|(instance, _)| concerns(&instance.address().into()));
    let (capacities, disks, boots, zones, hosted) = tokio::join!(
        each(capacities, bound, async |capacity| (capacity, accounts.offering(capacity, at).await.map_err(Arc::new))),
        each(&named.disks, bound, async |disk| (disk, accounts.asset_price(Asset::Disk(disk), named, at).await)),
        each(boots, bound, async |machine| (&machine.id, accounts.boot_price(&machine.capacity, machine.boot.as_ref(), at).await)),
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
            let (offer, buckets) = tokio::join!(accounts.database_offer(offering, instance.placed.major, at), buckets(accounts, offering, shares, bound));
            (instance, offer, buckets)
        }),
    );
    let capacities = capacities.into_iter().collect::<BTreeMap<_, _>>();
    let boots = boots.into_iter().collect::<BTreeMap<_, _>>();
    let mut inventory = Inventory {
        missing,
        networks: named.networks.clone(),
        overlay: document.network.as_ref().map(ToString::to_string),
        instances: instances.iter().map(|instance| (instance.name().clone(), instance.address())).collect(),
        ..Inventory::default()
    };
    let machines = named.machines.iter().map(|machine| {
        let offered = capacities.get(&machine.capacity).filter(|_| is_offered(&machine));
        let catalog_error = offered.and_then(|offered| offered.as_ref().err()).filter(|error| !inventory.explains(&(&machine.id).into(), error)).cloned();
        let observed = offered.and_then(|offered| offered.as_ref().ok()?.clone());
        let boot_price = boots.get(&machine.id).and_then(|price| price.as_ref().map_or_else(|_| Some(Estimate::default()), Clone::clone));
        (machine.id.name().clone(), Machine { capacity: machine.capacity.to_string(), observed, boot_price, catalog_error, ..Machine::default() })
    });
    inventory.machines = machines.collect();
    let failed = boots.into_iter().filter_map(|(machine, price)| Some((machine, price.err()?))).filter(|(machine, error)| {
        let is_listed = inventory.machines.get(machine.name()).is_some_and(|read| read.observed.is_some());
        is_listed && !inventory.explains(&(*machine).into(), error)
    });
    let notes = failed.map(|(machine, error)| format!("the price of the boot disk of {machine} could not be read: {}", Report::new(error))).collect::<Vec<_>>();
    inventory.notes.extend(notes);
    for (disk, price) in disks {
        match price {
            Ok(estimate) => inventory.disks.extend(estimate.map(|estimate| (disk.id.name().clone(), estimate))),
            Err(error) if inventory.explains(&(&disk.id).into(), &error) => (),
            Err(error) => inventory.notes.push(format!("the price of {} could not be read: {}", disk.id, Report::new(&error))),
        }
    }
    inventory.zones = zones
        .into_iter()
        .filter_map(|(zone, answer, refusal)| {
            inventory.unsupported_ttls.extend(refusal.map(|error| (zone.clone(), DeploymentError::from(error))));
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
                Some(None) => {
                    inventory.absent.insert(share.owner.clone());
                    match share.origin.id() {
                        Some(id) => inventory.fail([unread(share.owner.clone(), format!("{id} is gone at its supplier"))]),
                        None => inventory.notes.push(format!("{} has no bucket `{}` yet", share.owner, share.object())),
                    }
                }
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

pub(crate) fn unread(subject: impl Into<Subject>, reason: impl Into<String>) -> DeploymentError { DeploymentError::Reported(reason.into()).at(subject) }

fn gone(address: &Address, origin: &Origin, state: &Snapshot) -> Option<DeploymentError> {
    let recorded = state.acquired(address, origin, None).ok().flatten();
    let recorded = recorded.map(|held| format!("{} is gone at its supplier. Once its declaration is out, `destroy` drops its record", held.identity.id));
    recorded.or_else(|| origin.id().map(|id| format!("{id} is gone at its supplier"))).map(|reason| unread(address.clone(), reason))
}

fn is_about(held: Option<&Subject>, subject: Option<&Subject>) -> bool {
    held == subject || matches!((held, subject), (Some(Subject::Declared(held)), Some(Subject::Declared(part))) if held.contains(part))
}

fn causes(failure: &DeploymentError) -> Vec<(Option<&Subject>, String)> {
    match failure {
        DeploymentError::Failed(errors) => errors.iter().flat_map(causes).collect(),
        DeploymentError::At { subject, source } => vec![(Some(subject), Report::new(source.as_ref()).to_string())],
        DeploymentError::Refused { refusals, .. } => refusals.iter().map(|refusal| (Some(&refusal.at.subject), refusal.reason.to_string())).collect(),
        failure => vec![(None, Report::new(failure).to_string())],
    }
}

impl Inventory {
    pub(crate) fn settle<T>(&mut self, subject: impl Into<Subject>, reading: Result<T, impl Into<DeploymentError>>) -> Option<T> {
        reading.map_err(|source| self.fail([source.into().at(subject)])).ok()
    }

    fn fail(&mut self, failures: impl IntoIterator<Item = DeploymentError>) {
        for failure in failures {
            let told = causes(&failure);
            let is_told = |(subject, reason): &(Option<&Subject>, String)| self.failures.iter().flat_map(causes).any(|(held, known)| known == *reason && is_about(held, *subject));
            let is_explained = matches!(&failure, DeploymentError::At { subject, source: DeploymentError::Account(error) } if self.explains(subject, error));
            if is_explained || told.iter().all(is_told) {
                continue;
            }
            let tells = |address: Address, error: &AccountError| {
                let (subject, reason) = (Subject::from(address), Report::new(error).to_string());
                told.iter().any(|(held, known)| *known == reason && is_about(Some(&subject), *held))
            };
            self.unoffered.retain(|name, error| self.instances.get(name).is_none_or(|address| !tells(address.clone(), error)));
            self.machines.iter_mut().for_each(|(name, machine)| drop(machine.catalog_error.take_if(|error| tells(Segment::Machine(name.clone()).into(), error))));
            self.failures.push(failure);
        }
    }

    fn explains(&self, subject: &Subject, error: &AccountError) -> bool {
        let AccountError::MissingCredential { credential, .. } = error else { return false };
        self.missing.iter().any(|missing| missing.credential.as_ref() == Some(credential) && is_about(Some(&missing.refusal.at.subject), Some(subject)))
    }

    pub(crate) fn narrow(&mut self, concerns: impl Fn(&Subject) -> bool) {
        let is_ours = |address: &Address| concerns(&address.clone().into());
        self.failures.retain(|failure| causes(failure).into_iter().any(|(subject, _)| subject.is_none_or(&concerns)));
        self.missing.retain(|missing| concerns(&missing.refusal.at.subject));
        self.assets.retain(|(address, _)| is_ours(address));
        self.quotas.retain(|address, _| is_ours(address));
        self.disks.retain(|name, _| is_ours(&Segment::Disk(name.clone()).into()));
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
        let topology = Topology { ingress: named.public_ingress(&requested.routes), ..operator.topology(named) };
        let (accounts, unrecorded, bound, mesh) = (&operator.accounts, Snapshot::default(), *bound, operator.document.network.as_ref());
        let instances = &requested.resources.instances;
        let selected = |address: &Address| concerns(&address.clone().into());
        let look_up = async |held: &Snapshot| {
            let databases = instances.iter().filter_map(|instance| Some((instance.address(), hosted::managed(instance)?))).collect();
            let tunnels = edge::tunnels(named).into_keys().filter(selected);
            tokio::join!(
                each(instances, bound, async |instance| {
                    let needed = hosted::managed(instance).is_none() || concerns(&instance.address().into());
                    OptionFuture::from(needed.then(|| hosted::major(instance, named, accounts, held))).await
                }),
                storage::observe(named, accounts, held, bound),
                each(tunnels, bound, async |tunnel| {
                    let found = async { edge::observe(named, accounts, &tunnel, held.held(&tunnel)?).await }.await;
                    (tunnel, found)
                }),
                async { Surveying { planner, topology, state: held, databases, .. }.read(selected).await },
            )
        };
        let observing = async {
            let (held, connections) = (stored.as_ref().ok(), operator.connections(named));
            let hosts = named.machines.iter().filter(|machine| machine.reach() != Reach::Priced);
            let seeing = held.map(|held| each(hosts, bound, async |machine| (machine.id.name().clone(), observe_machine(planner, requested, &connections, machine, held).await)));
            tokio::join!(
                OptionFuture::from(seeing),
                topology.observe(held.unwrap_or(&unrecorded), bound),
                OptionFuture::from(mesh.map(|mesh| accounts.mesh_peers(mesh))),
                OptionFuture::from(held.map(|held| Box::pin(look_up(held)))),
            )
        };
        let (mut inventory, (seen, networks, peers, recorded)) = tokio::join!(offered(planner, requested, missing, &concerns), Box::pin(observing));
        let state = inventory.settle(&named.id, stored);
        let machines = seen.into_iter().flatten().filter_map(|(name, seen)| inventory.admit(name, seen)).collect::<BTreeMap<_, _>>();
        if let Some((mesh, peers)) = mesh.zip(peers) {
            inventory.identify(mesh, peers, machines.keys());
        }
        let networks = inventory.settle(&named.id, networks).unwrap_or_default();
        inventory.connectivity = networks.into_iter().filter_map(|(name, result)| Some((name.clone(), inventory.settle(Segment::Network(name), result)?))).collect();
        inventory.operator_access(named, planner.is_whole());
        inventory.standing.extend(inventory.machines.iter().filter(|(_, machine)| machine.stands()).map(|(name, _)| Address::from(Segment::Machine(name.clone()))));
        let Some((held, (majors, assets, tunnels, (holdings, conflicts)))) = state.as_ref().zip(recorded) else { return Ok((inventory, Observed { machines, state, majors: Vec::new() })) };
        let majors = iter::zip(instances, majors).map(|(instance, major)| {
            let Some(major) = major else { return instance.placed.major };
            let latest = || inventory.databases.get(instance.name()).and_then(offers::Offer::latest_major);
            let major = major.and_then(|major| match major.or_else(latest) {
                None if hosted::managed(instance).is_some() && !inventory.unoffered.contains_key(instance.name()) =>
                    Err(unsupported_by(instance.name(), "the provider listed no available PostgreSQL major")),
                major => Ok(major),
            });
            inventory.settle(instance.address(), major).flatten()
        });
        let majors = majors.collect();
        let connections = operator.connections(named);
        for (address, found) in assets {
            let Some(storage::Observed { found, standing, quotas }) = inventory.settle(address.clone(), found) else { continue };
            let standing = inventory.settle(address.clone(), standing).unwrap_or_default();
            if let Some(quotas) = quotas {
                let (quotas, unread): (Vec<_>, Vec<_>) = quotas.into_iter().partition_result();
                inventory.notes.extend(unread.iter().map(|error| format!("a quota for {address} could not be read: {}", Report::new(error))));
                inventory.quotas.insert(address.clone(), quotas);
            }
            let declared = named.assets().find(|asset| asset.address() == address);
            let source = OptionFuture::from(declared.zip(found.as_ref()).map(|(asset, found)| storage::attachments::stopped_source(asset, &connections, held, found, &inventory))).await.transpose();
            if let Some(Some(source)) = inventory.settle(address.clone(), source.map(Option::flatten)) {
                inventory.machines.get_mut(&source).filter(|machine| machine.provision.is_none()).into_iter().for_each(|machine| machine.provision = Some(Provision::Start));
                inventory.standing.remove(&Segment::Machine(source).into());
            }
            inventory.fail(declared.filter(|_| found.is_none()).and_then(|asset| gone(&address, asset.origin(), held)));
            inventory.assets.push((address, found));
            inventory.standing.extend(standing);
        }
        let filesystems = named.disks.iter().filter(|disk| !disk.detached).filter_map(|disk| {
            let (address, filesystem) = (Address::from(&disk.id), disk.filesystem?);
            let found = inventory.assets.iter().find(|(asset, _)| *asset == address)?.1.as_ref()?;
            let (reached, server) = (machines.get(disk.on.name())?, inventory.machines.get(disk.on.name())?.server.as_ref()?);
            let provider = named.machines.iter().find(|machine| machine.id == disk.on).and_then(|machine| provider(&machine.capacity))?;
            Some((address, filesystem, found, reached, server, provider))
        });
        let filesystems = each(filesystems, bound, async |(address, filesystem, found, reached, server, provider)| {
            let observing = async {
                let Some(guest) = storage::filesystems::GuestDisk::of(&address, provider, found, server)? else { return Ok((Ok(false), Vec::new())) };
                guest.observe(&reached.connection.clone().into(), (&operator.document.backend, named.id.name()), filesystem, held).await
            };
            let observed = observing.await;
            (address, observed)
        })
        .await;
        for (address, found) in filesystems {
            if let Some((standing, evidence)) = inventory.settle(address.clone(), found) {
                let standing = inventory.settle(address.clone(), standing) == Some(true);
                let address = address.child(Segment::Filesystem);
                inventory.evidence.insert(address.clone(), evidence);
                inventory.standing.extend(standing.then_some(address));
            }
        }
        for (tunnel, result) in tunnels {
            let observed = inventory.settle(tunnel.clone(), result).map(|found| (tunnel, found));
            observed.into_iter().for_each(|(address, found)| {
                match &found {
                    Some(_) => _ = inventory.standing.insert(address.clone()),
                    None => inventory.fail(gone(&address, &Origin::Create, held)),
                }
                inventory.tunnels.insert(address, found);
            });
        }
        for (address, zone, origin) in dns::followed(named, held).filter(|(address, ..)| selected(address)) {
            let serving = inventory.zones.iter().find(|found| found.observed.serves(zone.id().domain().as_ref())).cloned();
            let stated = serving.as_ref().map_or_else(|| origin.clone(), |found| dns::selected(origin, &found.identity));
            let provider = serving.as_ref().and_then(|found| found.observed.provider);
            let acquired = inventory.settle(address.clone(), held.acquired(&address, &stated, provider)).flatten();
            let is_standing = serving.zip(acquired).is_some_and(|(found, acquisition)| {
                let is_marked = acquisition.owner.zip(found.owning_request()).is_none_or(|(owner, marked)| owner == marked);
                is_marked && provider.is_some_and(|provider| acquisition.matches(provider, found.observed.account.as_deref(), &found))
            });
            inventory.standing.extend(is_standing.then_some(address));
        }
        let changed = held.standing().filter_map(|address| {
            let interruption = topology.keys(address).iter().filter_map(|key| topology.interruption(&inventory.connectivity, key)).max()?;
            Some((address.clone(), ResourceObservation { status: ObservedState::Same, effects: (interruption, DataEffect::None), shown: serde_json::Value::Null, .. }))
        });
        inventory.live.extend(changed);
        inventory.standing.extend(topology.standing(&inventory.connectivity, held)?);
        inventory.holdings = holdings;
        let emptied = inventory.machines.iter().filter(|(_, machine)| machine.empties_temporary_disk());
        inventory.notes.extend(emptied.map(|(name, _)| format!("machine:{name} is stopped, which empties its temporary disk")));
        inventory.fail(conflicts);
        Ok((inventory, Observed { machines, state, majors }))
    }

    fn admit(&mut self, name: Name, seen: Result<Access<(ssh::Observation, Reached)>, DeploymentError>) -> Option<(Name, Reached)> {
        let at = Address::from(Segment::Machine(name.clone()));
        self.absent.extend(matches!(&seen, Err(DeploymentError::Account(AccountError::Provider(error))) if error.refusal() == Some(zirbana_accounts::Refusal::Absent)).then(|| at.clone()));
        let Access { instance, connection, provision } = self.settle(at.clone(), seen)?;
        let (host, reached) = self.settle(at, connection).flatten().unzip();
        let machine = self.machines.get_mut(&name)?;
        (machine.server, machine.provision, machine.host) = (instance, provision, host);
        Some((name, reached?))
    }

    fn identify<'reached>(&mut self, mesh: &Mesh, peers: Result<Vec<Observation<Peer>>, AccountError>, reached: impl Iterator<Item = &'reached Name>) {
        match peers {
            Ok(peers) => {
                self.peers = peers.into_iter().filter(|peer| peer.name.as_deref().is_some_and(|name| self.machines.contains_key(name))).collect();
                let counts = self.peers.iter().filter(|peer| peer.ready).filter_map(|peer| peer.name.as_deref()).counts();
                let counted = reached.map(|name| (name, counts.get(name.as_ref()).copied().unwrap_or_default())).filter(|(_, count)| *count != 1);
                self.notes.extend(
                    counted.map(|(name, count)| format!("{count} connected and approved peers of {mesh} are named {name}, where one identifies the machine. No private path uses the mesh there")),
                );
            }
            Err(error) if self.explains(&Subject::Backend, &error) => (),
            Err(error) => self.notes.push(format!("the peers of {mesh} were not read, so no private path uses it: {}", Report::new(&error))),
        }
    }

    pub(crate) async fn manage(&mut self, planner: &Planner<'_>, placement: &Placement, concerns: impl Fn(&Subject) -> bool, state: &Snapshot) {
        let managed = placement.resources.instances.iter().filter(|instance| hosted::managed(instance).is_some() && instance.placed.major.is_some() && concerns(&instance.address().into()));
        let observed = each(managed, planner.bound, async |instance| (instance, hosted::Change::observe(planner, placement, instance, state).await)).await;
        for (instance, change) in observed {
            let runtime = instance.address().child(Segment::Runtime);
            let Some(change) = self.settle(instance.address(), change) else { continue };
            let Some(evidence) = self.settle(runtime.clone(), change.drift(state)) else { continue };
            self.evidence.insert(runtime.clone(), evidence);
            let Some(()) = self.settle(instance.address(), change.supported(state)) else { continue };
            let (live, notes) = change.shown();
            self.live.extend(live.map(|live| (runtime.clone(), live)));
            self.notes.extend(notes.map(|note| format!("{} {note}", instance.address())));
            self.standing.extend((change.action == Action::Keep).then_some(runtime));
            self.managed.insert(instance.name().clone(), change);
        }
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
                        Either::Right(unread(closing, reason))
                    })
                }
                Some(_) | None => None,
            }
        });
        let (excluded, shut_out): (Vec<_>, Vec<_>) = affected.partition_map(core::convert::identity);
        self.excluded = grouped(excluded);
        self.fail(shut_out);
    }

    pub(crate) fn excluded_operators(&self) -> impl Iterator<Item = &Name> {
        self.excluded.iter().filter(|(_, members)| members.iter().any(|member| !self.outside.contains(member))).map(|(name, _)| name)
    }

    #[must_use]
    pub fn is_partial(&self) -> bool { self.unscheduled.is_some() || self.unresolved().next().is_some() }

    #[must_use]
    pub(crate) fn is_blocked(&self) -> bool { self.unscheduled.is_some() || self.unresolved().any(|(subject, _)| subject.is_none()) }

    pub(crate) fn unresolved(&self) -> impl Iterator<Item = (Option<Address>, String)> {
        let scoped = |subject: &Subject| match subject {
            Subject::Declared(address) if !matches!(address.root(), Segment::Environment(_)) => Some(address.clone()),
            Subject::Declared(_) | Subject::Backend | Subject::Local => None,
        };
        let failures = self.failures.iter().flat_map(causes).map(move |(subject, reason)| (subject.and_then(scoped), reason));
        let missing = self.missing.iter().map(move |Missing { refusal, .. }| (scoped(&refusal.at.subject), refusal.reason.to_string()));
        let buckets = self.buckets.iter().filter(|evidence| evidence.standing != SyncStatus::Synced);
        let buckets = buckets.map(|BucketEvidence { owner, name, standing, .. }| (Some(owner.clone()), format!("its bucket {name} {standing}")));
        let is_ordered = |name: &Name| self.managed.get(name).is_none_or(|change| !matches!(change.action, Action::Keep | Action::Read));
        let doubted = self.databases.iter().filter(|(_, offer)| !offer.restrictions.is_empty()).map(|(name, offer)| (name, offer.restrictions.iter().join(", ")));
        let databases = doubted.chain(self.unoffered.iter().map(|(name, error)| (name, Report::new(error).to_string()))).filter(move |(name, _)| is_ordered(name));
        let databases = databases.map(|(name, doubts)| (self.instances.get(name).cloned(), doubts));
        let machines = self.machines.iter().filter(|(name, _)| !self.outside.contains(*name));
        let machines = machines.filter_map(|(name, machine)| Some((Some(Segment::Machine(name.clone()).into()), machine.doubts()?)));
        let offers = databases.chain(machines).map(|(address, doubts)| (address, format!("its offer holds it back: {doubts}")));
        failures.chain(missing).chain(buckets).chain(offers)
    }
}

pub(crate) struct Observed {
    pub machines: BTreeMap<Name, Reached>,
    pub state: Option<Snapshot>,
    pub majors: Vec<Option<NonZero<u16>>>,
}

async fn observe_machine(
    planner: &Planner<'_>,
    requested: &Intent,
    connections: &Connections<'_>,
    machine: &zirbana::machine::Machine,
    state: &Snapshot,
) -> Result<Access<(ssh::Observation, Reached)>, DeploymentError> {
    let Access { instance, connection, provision } = servers::observe(connections, machine, state).await?;
    let (project, registries) = (&planner.operator.project, registries(planner.operator.document));
    let reached = async {
        let Some(connection) = connection? else { return Ok(None) };
        let here = requested.processes.iter().filter(|run| run.on.machines.contains(&machine.id));
        let workloads = ssh::GpuWorkloads::from_runs(project, here.map(|run| (run, if let Replicas::Count(count) = run.on.replicas { count.into() } else { NonZero::<usize>::MIN })));
        let (host, engine) = Box::pin(ssh::observe(&connection, project, &workloads, &registries, planner.bound)).await?;
        if planner.named.maintenance.is_some()
            && let Some(distribution) = host.machine.distribution.0.as_ref().ok().and_then(|distribution| distribution.id.as_deref())
            && !zirbana_machine::maintenance::supports(distribution)
        {
            return Err(servers::unsupported(machine, format!("security updates are unavailable on {distribution}")));
        }
        Ok(Some((host, Reached { connection, engine })))
    };
    Ok(Access { instance, connection: reached.await, provision })
}
