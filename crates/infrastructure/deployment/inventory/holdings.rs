use core::future::ready;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use futures::FutureExt;
use futures::future::{BoxFuture, join};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::hosting::Instance;
use zirbana::machine::assets::Asset;
use zirbana::machine::{Machine, ProviderScope};
use zirbana::network::{self, Vpc};
use zirbana::provider::DnsZone;
use zirbana::provider::digitalocean::Postgres;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::{Declaration, Holder, Location, Observation, Provider, ProviderError, Records, Scope, Standing, Supplier, Survey, Surveyed};
use zirbana_compute::disks::Attachment;
use zirbana_compute::inventory::{Declared, Placed};
use zirbana_dns::zones::Zone;
use zirbana_managed_databases::servers::Server;
use zirbana_provisioning::record::Record;
use zirbana_virtual_networks::resources::{self, Network};
use zirbana_virtual_networks::topology::{NetworkSpec, Source};

use super::each;
use crate::ingress::dns;
use crate::network::Topology;
use crate::plan::Planner;
use crate::state::Snapshot;
use crate::storage::refused;
use crate::{DeploymentError, hosted};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOLDINGS]

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Held {
    Compute(Box<zirbana_compute::inventory::Inventory>),
    Networks { networks: Survey<Network>, subnets: Survey<resources::Subnet> },
    Databases(Survey<Server>),
    Zones(Survey<Zone>),
}

#[derive(Debug, Serialize)]
pub struct Holdings {
    pub provider: Provider,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub location: Location,
    #[serde(flatten)]
    pub held: Held,
}

impl Held {
    fn unreachable(&self) -> Option<ProviderError> {
        fn read<T>(survey: &Survey<T>) -> (bool, &[ProviderError]) { (survey.resources.is_empty(), &survey.failures) }
        let read = match self {
            Self::Compute(stock) => vec![Some(read(&stock.machines)), stock.disks.as_ref().map(read), stock.snapshots.as_ref().map(read), stock.images.as_ref().map(read), stock.addresses.as_ref().map(read)],
            Self::Networks { networks, subnets } => vec![Some(read(networks)), Some(read(subnets))],
            Self::Databases(servers) => vec![Some(read(servers))],
            Self::Zones(zones) => vec![Some(read(zones))],
        };
        let is_empty = read.iter().flatten().all(|(is_empty, _)| *is_empty);
        read.into_iter().flatten().flat_map(|(_, failures)| failures).filter(|_| is_empty).find_map(|failure| ProviderError::unreachable(failure))
    }
}

impl Holdings {
    async fn of<D: Sync>(scope: &dyn Scope, claims: &NEVec<Claim<'_, D>>, survey: impl Future<Output = Held> + Send) -> Reading {
        let (account, held) = join(scope.account(), survey).await;
        held.unreachable().map_or(Ok(()), |failure| Err(DeploymentError::from(failure)))?;
        let holdings = Self { provider: scope.provider(), account: account.ok().flatten(), location: scope.location().clone(), held };
        let stated = claims.iter().filter_map(|claim| Some((&claim.address, claim.adopted()?))).collect::<Vec<_>>();
        let adoptions = match &holdings.held {
            Held::Compute(stock) => vec![
                holdings.adoptions(Kind::Machine, Some(&stock.machines), &stated),
                holdings.adoptions(Kind::Disk, stock.disks.as_ref(), &stated),
                holdings.adoptions(Kind::Snapshot, stock.snapshots.as_ref(), &stated),
                holdings.adoptions(Kind::Image, stock.images.as_ref(), &stated),
                holdings.adoptions(Kind::Address, stock.addresses.as_ref(), &stated),
            ],
            Held::Networks { networks, subnets } => vec![holdings.adoptions(Kind::Network, Some(networks), &stated), holdings.adoptions(Kind::Subnet, Some(subnets), &stated)],
            Held::Databases(servers) => vec![holdings.adoptions(Kind::Runtime, Some(servers), &stated)],
            Held::Zones(zones) => vec![holdings.adoptions(Kind::Zone, Some(zones), &stated)],
        };
        let adoptions = adoptions.into_iter().flatten().collect();
        Ok((holdings, adoptions))
    }

    fn adoptions<T>(&self, kind: Kind, survey: Option<&Survey<T>>, stated: &[(&Address, &str)]) -> Vec<Adoption> {
        survey.map_or_default(|survey| {
            let is_unread = |id: &str| survey.failures.iter().any(|failure| matches!(failure, ProviderError::Unread { location, .. } if location == id));
            let answered = stated.iter().filter(|(address, id)| address.kind() == kind && !is_unread(id) && !survey.absent.iter().any(|absent| absent == id));
            let adoptions = iter::zip(answered, &survey.resources).map(|((address, _), Surveyed { found, holder, .. })| Adoption {
                address: Address::clone(address),
                provider: self.provider,
                found: Observation::new(&found.identity.id, &found.identity.immutable, found.owner.clone(), found.ready, ()),
                holder: holder.clone(),
            });
            adoptions.collect()
        })
    }
}

impl fmt::Display for Holdings {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.provider)?;
        self.account.iter().try_for_each(|account| write!(out, " account {account}"))?;
        self.location.zone.as_ref().or(self.location.region.as_ref()).into_iter().try_for_each(|place| write!(out, " in {place}"))?;
        writeln!(out, " holds:")?;
        match &self.held {
            Held::Compute(held) => write!(out, "{held}"),
            Held::Networks { networks, subnets } => write!(out, "{}{}", networks.lines("network"), subnets.lines("subnet")),
            Held::Databases(held) => write!(out, "{}", held.lines("database server")),
            Held::Zones(held) => write!(out, "{}", held.lines("zone")),
        }
    }
}

// --- [CLAIMS]

struct Claim<'plan, D> {
    address: Address,
    origin: &'plan Origin,
    declared: D,
}

impl<'plan, D> Claim<'plan, D> {
    fn adopted(&self) -> Option<&'plan str> { if let Origin::Adopt(id) = self.origin { Some(id) } else { None } }
}

struct Station<'plan> {
    machine: &'plan Machine,
    attachment: Option<Attachment> = None,
    bytes: Option<NonZero<u64>> = None,
}

struct Part<'plan> {
    provider: &'plan network::Provider,
    network: &'plan Vpc,
    subnet: Option<&'plan network::Subnet> = None,
}

struct Adoption {
    address: Address,
    provider: Provider,
    found: Observation<()>,
    holder: Holder,
}

pub(crate) struct Surveying<'plan> {
    pub planner: &'plan Planner<'plan>,
    pub topology: Topology<'plan>,
    pub state: &'plan Snapshot,
    pub databases: Vec<(Address, &'plan Postgres)>,
}

type Reading = Result<(Holdings, Vec<Adoption>), DeploymentError>;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'plan> Surveying<'plan> {
    pub(crate) async fn read(&self) -> (Vec<Holdings>, Vec<DeploymentError>) {
        let (records, named) = (&self.records(), self.planner.named);
        let machines = named.machines.iter().filter_map(|machine| Some((machine.capacity.provider_scope()?, [self.claim((&machine.id).into(), &machine.origin, Station { machine, .. })?])));
        let assets = named.assets().filter_map(|asset| {
            let (scope, station) = self.station(asset)?;
            Some((scope, [self.claim(asset.address(), asset.origin(), station)?]))
        });
        let stock = grouped::<_, _, Vec<_>>(machines.chain(assets));
        let provided = self.topology.provided().filter_map(|network| Some((network.provider.as_ref()?, network))).collect::<Vec<_>>();
        let networks = grouped::<_, _, Vec<_>>(provided.iter().flat_map(|&(provider, network)| {
            let (address, account) = (Address::from(&network.id), provided.iter().position(|(held, _)| *held == provider));
            let subnets = network.subnets.iter();
            let subnets = subnets.map(|subnet| self.claim(address.child(Segment::Subnet(subnet.cidr)), &subnet.origin, Part { provider, network, subnet: Some(subnet) })).collect::<Vec<_>>();
            iter::once(self.claim(address, &network.origin, Part { provider, network, .. })).chain(subnets).flatten().map(move |claim| (account, [claim]))
        }));
        let databases = self.databases.iter().filter_map(|(address, provider)| {
            let instance = named.instances.iter().find(|instance| Address::from(&instance.id) == *address)?;
            self.claim(address.child(Segment::Runtime), &instance.origin, (instance, *provider))
        });
        let zones = dns::adopted(named).unique_by(|(address, ..)| address.clone()).filter_map(|(address, zone, origin)| self.claim(address, origin, zone));
        let stock = stock.into_iter().filter_map(|(scope, claims)| Some((scope, NEVec::try_from_vec(claims)?)));
        let stock = stock.map(|(scope, claims)| (claims.first().address.clone(), self.stock(records, scope, claims).boxed()));
        let networks = networks.into_values().filter_map(NEVec::try_from_vec).map(|claims| (claims.first().address.clone(), self.networks(records, claims).boxed()));
        let databases = databases.map(NEVec::new).map(|claims| (claims.first().address.clone(), self.database(records, claims).boxed()));
        let zones = zones.map(NEVec::new).map(|claims| (claims.first().address.clone(), self.zone(records, claims).boxed()));
        let surveys = stock.chain(networks).chain(databases).chain(zones).collect::<Vec<(Address, BoxFuture<'_, Reading>)>>();
        let read = each(surveys, self.planner.bound, async |(address, survey)| survey.await.map_err(|error| error.at(address))).await;
        let (read, unopened): (Vec<_>, Vec<_>) = read.into_iter().partition_result();
        let (holdings, adoptions): (Vec<_>, Vec<_>) = read.into_iter().unzip();
        let adoptions = adoptions.into_iter().flatten().collect::<Vec<_>>();
        (holdings, adoptions.iter().filter_map(|adoption| self.conflict(adoption, &adoptions)).chain(unopened).collect())
    }

    fn records(&self) -> Records {
        let requests = self.state.records.values().flat_map(|record| record.standing.iter().chain(&record.latest)).map(|request| request.id);
        Records { objects: self.state.records.keys().filter_map(|address| self.state.held(address).ok()?).collect(), requests: requests.chain(self.topology.owners()).collect() }
    }

    fn claim<D>(&self, address: Address, origin: &'plan Origin, declared: D) -> Option<Claim<'plan, D>> {
        (origin.id().is_some() && matches!(self.state.acquired(&address, origin), Ok(None))).then_some(Claim { address, origin, declared })
    }

    fn conflict(&self, Adoption { address, provider, found, holder }: &Adoption, beside: &[Adoption]) -> Option<DeploymentError> {
        let holds = |(other, record): &(&Address, &Record<Address>)| {
            let is_sent = record.standing.iter().chain(&record.latest).any(|request| found.is_owned_by(request.id));
            let held = self.state.held(other).ok().flatten().filter(|held| held.owner.is_some() && other.kind() == address.kind());
            is_sent || held.is_some_and(|held| found.is(*provider, &held.identity))
        };
        let recorded = self.state.records.iter().filter(holds).map(|(other, _)| other);
        let declared = beside.iter().filter(|other| (other.provider, other.address.kind()) == (*provider, address.kind()) && found.is(*provider, &other.found.identity));
        let other = recorded.chain(declared.map(|other| &other.address)).find(|other| *other != address);
        let reason = match (other, holder.adoption()) {
            (Some(other), _) => Some(format!("`{other}` holds it")),
            (None, Standing::Refused(refusal)) => Some(format!("{refusal}: {holder}")),
            (None, _) => None,
        };
        reason.map(|reason| refused(address, format!("cannot be adopted, as {reason}")).at(address.clone()))
    }

    // --- [KINDS]

    fn station(&self, asset: Asset<'plan>) -> Option<(ProviderScope<'plan>, Station<'plan>)> {
        let named = self.planner.named;
        let on = |id: &Id<{ Kind::Machine }>| named.machines.iter().find(|machine| machine.id == *id);
        let placed = asset.machine().map(|_| asset).or_else(|| named.assets().find(|source| Some(source.address()) == asset.dependency()))?;
        let machine = on(placed.machine()?)?;
        let scope = machine.capacity.provider_scope()?;
        let attachment = asset.attachment().and_then(on).and_then(|target| {
            let held = self.state.held(&(&target.id).into()).ok().flatten().map(|held| held.identity.id);
            Some(Attachment { machine: held.or_else(|| target.origin.id().map(str::to_owned))?, interface: None })
        });
        let bytes = if let Asset::Disk(disk) = asset { disk.size.map(|size| size.0) } else { None };
        Some((ProviderScope { credential: placed.credential_scope().or(scope.credential), ..scope }, Station { machine, attachment, bytes }))
    }

    async fn stock(&self, records: &Records, scope: ProviderScope<'plan>, claims: NEVec<Claim<'plan, Station<'plan>>>) -> Reading {
        let machine = claims.first().declared.machine;
        let account = self.planner.operator.accounts.scope(scope.credential).placed(&machine.capacity, machine.origin.id(), None).await?;
        let adopted = |kind: Kind| {
            let claims = claims.iter().filter(move |claim| claim.address.kind() == kind);
            claims.filter_map(|claim| Some((Placed { id: claim.adopted()?, attachment: claim.declared.attachment.as_ref() }, claim.declared.bytes)))
        };
        let declared = Declared {
            machines: adopted(Kind::Machine).map(|(placed, _)| Declaration { id: placed.id, changes: Vec::new() }).collect(),
            disks: adopted(Kind::Disk).collect(),
            snapshots: adopted(Kind::Snapshot).map(|(placed, _)| placed.id).collect(),
            images: adopted(Kind::Image).map(|(placed, _)| placed.id).collect(),
            addresses: adopted(Kind::Address).map(|(placed, _)| placed).collect(),
        };
        let stock = account.stock();
        Holdings::of(stock, &claims, async { Held::Compute(Box::new(stock.survey(records, &declared).await)) }).await
    }

    async fn networks(&self, records: &Records, claims: NEVec<Claim<'plan, Part<'plan>>>) -> Reading {
        let Part { provider, network, .. } = claims.first().declared;
        let client = self.planner.operator.accounts.networks(provider, network.id.name()).await?;
        let specs = claims.iter().filter(|claim| claim.declared.subnet.is_none()).filter_map(|claim| {
            let prefixes = claim.declared.network.blocks.iter().copied().collect();
            Some((claim.adopted()?, NetworkSpec { owner: Uuid::nil(), source: Source::Create, prefixes, subnets: BTreeMap::new(), peers: BTreeSet::new(), ingress: None }))
        });
        let specs = specs.collect::<Vec<_>>();
        let wholes = specs.iter().map(|(id, spec)| Declaration { id, changes: vec![spec] }).collect::<Vec<_>>();
        let parts = claims.iter().filter_map(|claim| {
            let subnet = claim.declared.subnet?;
            Some(Declaration { id: claim.adopted()?, changes: vec![resources::Segment { network: "", prefix: subnet.cidr, location: subnet.location.as_deref() }] })
        });
        let parts = parts.collect::<Vec<_>>();
        let survey = join((&*client as &dyn Supplier<Network>).survey(records, &wholes), (&*client as &dyn Supplier<resources::Subnet>).survey(records, &parts));
        Holdings::of(&*client, &claims, survey.map(|(networks, subnets)| Held::Networks { networks, subnets })).await
    }

    async fn database(&self, records: &Records, claims: NEVec<Claim<'plan, (&'plan Instance, &'plan Postgres)>>) -> Reading {
        let (claim, accounts) = (claims.first(), &self.planner.operator.accounts);
        let (instance, provider) = claim.declared;
        let team = accounts.database_account(instance.id.name(), provider)?;
        let servers = match claim.adopted() {
            Some(id) => hosted::survey(accounts, instance.id.name(), provider, id, records).await?,
            None => (&team as &dyn Supplier<Server>).survey(records, &[]).await,
        };
        Holdings::of(&team, &claims, ready(Held::Databases(servers))).await
    }

    async fn zone(&self, records: &Records, claims: NEVec<Claim<'plan, &'plan DnsZone>>) -> Reading {
        let bound = self.planner.operator.accounts.zone_client(claims.first().declared).await?;
        let zones: &dyn Supplier<Zone> = bound.managed()?;
        let declared = claims.iter().filter_map(Claim::adopted).map(|id| Declaration { id, changes: Vec::new() }).collect::<Vec<_>>();
        Holdings::of(zones, &claims, zones.survey(records, &declared).map(Held::Zones)).await
    }
}
