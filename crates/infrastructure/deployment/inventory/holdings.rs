use core::{fmt, future::ready, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{BoxFuture, join};
use futures::{FutureExt, StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::hosting::HostedService;
use zirbana::machine::assets::Asset;
use zirbana::machine::{Machine, ProviderScope};
use zirbana::network::{self, Vpc};
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::{Declaration, Holder, Location, Observation, Provider, ProviderError, Recorded, Records, Resource, Scope, Standing, Supplier, Survey, Surveyed};
use zirbana_compute::disks::Attachment;
use zirbana_compute::inventory::{AttachmentDeclaration, Declared};
use zirbana_dns::zones::Zone;
use zirbana_managed_databases::servers::Server;
use zirbana_provisioning::{execution::ChangeError, record::Record};
use zirbana_virtual_networks::resources::{self, Network};
use zirbana_virtual_networks::topology::{NetworkSpec, Source};

use crate::{DeploymentError, hosted, ingress::dns, network::Topology, plan::Planner, state::Snapshot, storage::refused};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOLDINGS]

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Held {
    Compute(Box<zirbana_compute::inventory::Inventory>),
    Networks { networks: Survey<Network>, subnets: Survey<resources::Subnet> },
    Databases(Survey<Server>),
    Zones(Survey<Zone>),
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Holdings {
    pub provider: Provider,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub location: Location,
    #[serde(flatten)]
    pub held: Held,
    #[serde(skip)]
    pub(crate) declarations: Vec<(Address, String)>,
}

impl Held {
    fn failures_mut(&mut self) -> &mut Vec<ProviderError> {
        match self {
            Self::Compute(stock) => &mut stock.machines.failures,
            Self::Networks { networks, .. } => &mut networks.failures,
            Self::Databases(servers) => &mut servers.failures,
            Self::Zones(zones) => &mut zones.failures,
        }
    }
}

impl Surveying<'_> {
    async fn holdings<D: Sync>(&self, scope: &dyn Scope, claims: &NEVec<Claim<'_, D>>, survey: impl Future<Output = Held> + Send) -> Reading {
        let (account, mut held) = join(scope.account(), survey).await;
        let account = match account {
            Err(error) if self.all => {
                held.failures_mut().push(error);
                None
            }
            result => result?,
        };
        let failure = held.failures_mut().iter().find_map(|error| ProviderError::unreachable(error)).filter(|_| !self.all);
        failure.map_or(Ok(()), Err)?;
        let declarations = claims.iter().filter_map(|claim| Some((claim.address.clone(), claim.id.clone()?))).collect();
        let holdings = Holdings { provider: scope.provider(), account, location: scope.location().clone(), held, declarations };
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
}

impl Holdings {
    fn adoptions<T: Resource>(&self, kind: Kind, survey: Option<&Survey<T>>, stated: &[(&Address, &str)]) -> Vec<Adoption> {
        survey.map_or_default(|survey| {
            let answered = stated.iter().filter(|(address, _)| address.kind() == kind);
            let adoptions = answered.filter_map(|(address, id)| {
                let Surveyed { found, holder, .. } = survey.resources.iter().find(|resource| resource.requested.as_deref() == Some(*id))?;
                let location = if found.location == Location::default() { &self.location } else { &found.location };
                Some(Adoption {
                    address: Address::clone(address),
                    provider: self.provider,
                    account: found.observed.native_account().or(self.account.as_deref()).map(str::to_owned),
                    found: Observation { location: location.clone(), ..Observation::new(&found.identity.id, &found.identity.immutable, found.owner.clone(), found.ready, ()) },
                    holder: holder.clone(),
                })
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
    id: Option<String>,
}

impl<'plan, D> Claim<'plan, D> {
    fn adopted(&self) -> Option<&'plan str> { self.origin.id().filter(|_| matches!(self.origin, Origin::Adopt(_))) }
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
    account: Option<String>,
    found: Observation<()>,
    holder: Holder,
}

pub(crate) struct Surveying<'plan> {
    pub planner: &'plan Planner<'plan>,
    pub topology: Topology<'plan>,
    pub state: &'plan Snapshot,
    pub databases: Vec<(Address, &'plan HostedService)>,
    pub all: bool = false,
}

type Reading = Result<(Holdings, Vec<Adoption>), DeploymentError>;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'plan> Surveying<'plan> {
    pub(crate) async fn read(&self, selected: impl Fn(&Address) -> bool) -> (Vec<Holdings>, Vec<DeploymentError>) {
        let readings =
            self.state.records.keys().filter_map(|address| self.state.held(address).map(|object| object.map(|object| (address, object))).map_err(|error| error.at(address.clone())).transpose());
        let (objects, unread): (BTreeMap<&Address, Recorded>, Vec<_>) = readings.partition_result();
        let objects = &objects;
        let requests = self.state.records.values().flat_map(Record::requests).map(|request| request.id);
        let lost = self.planner.operator.document.declarations(Some(self.planner.named)).into_iter().filter_map(|declared| declared.origin.mark());
        let records = &Records { objects: objects.values().cloned().collect(), requests: requests.chain(self.topology.owners()).chain(lost).collect() };
        let named = self.planner.named;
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
            let subnets = subnets.map(move |subnet| self.claim(address.child(Segment::Subnet(subnet.cidr)), &subnet.origin, Part { provider, network, subnet: Some(subnet) }));
            iter::once(self.claim((&network.id).into(), &network.origin, Part { provider, network, .. })).chain(subnets).flatten().map(move |claim| (account, [claim]))
        }));
        let databases = self.databases.iter().filter(|(address, _)| selected(address)).filter_map(|(address, provider)| {
            let origin = named.instances.iter().find(|instance| Address::from(&instance.id) == *address).map_or(const { &Origin::Create }, |instance| &instance.origin);
            self.claim(address.child(Segment::Runtime), origin, *provider)
        });
        let zones = dns::declared(named).filter(|(address, ..)| selected(address)).unique_by(|(address, ..)| address.clone());
        let zones = zones.filter_map(|(address, zone, origin)| self.claim(address, origin, zone));
        let stock = stock.into_iter().filter_map(|(scope, claims)| Some((scope, NEVec::try_from_vec(claims)?)));
        let stock = stock.map(|(scope, claims)| (claims.first().address.clone(), self.stock(records, scope, claims).boxed()));
        let networks = networks.into_values().filter_map(NEVec::try_from_vec).map(|claims| (claims.first().address.clone(), self.networks(records, claims).boxed()));
        let databases = databases.map(NEVec::new).map(|claims| (claims.first().address.clone(), self.database(records, claims).boxed()));
        let zones = zones.map(NEVec::new).map(|claims| (claims.first().address.clone(), self.zone(records, claims).boxed()));
        let surveys = stock.chain(networks).chain(databases).chain(zones).collect::<Vec<(Address, BoxFuture<'_, Reading>)>>();
        let reading = stream::iter(surveys).map(|(address, survey)| survey.map(move |result| result.map_err(|error| error.at(address))));
        let read = reading.buffered(self.planner.bound.get()).collect::<Vec<_>>().await;
        let (read, unopened): (Vec<_>, Vec<_>) = read.into_iter().partition_result();
        let (holdings, adoptions): (Vec<_>, Vec<_>) = read.into_iter().unzip();
        let adoptions = adoptions.into_iter().flatten().collect::<Vec<_>>();
        let conflicts = adoptions.iter().filter_map(|adoption| self.conflict(adoption, &adoptions, objects).unwrap_or_else(Some));
        (holdings, conflicts.chain(unopened).chain(unread).collect())
    }

    fn claim<D>(&self, address: Address, origin: &'plan Origin, declared: D) -> Option<Claim<'plan, D>> {
        let id = match self.state.acquired(&address, origin, None) {
            Ok(None) if self.all || origin.id().is_some() => origin.id().map(str::to_owned),
            Ok(Some(held)) if self.all => Some(held.identity.id),
            Err(_) if self.all => self.state.held(&address).ok().flatten().map(|held| held.identity.id),
            _ => return None,
        };
        Some(Claim { address, origin, declared, id })
    }

    fn conflict(
        &self,
        Adoption { address, provider, account, found, holder }: &Adoption,
        beside: &[Adoption],
        objects: &BTreeMap<&Address, Recorded>,
    ) -> Result<Option<DeploymentError>, DeploymentError> {
        let competes = |other: &Address| other != address && other.kind() == address.kind();
        let recorded = objects.iter().find_map(|(&other, held)| (competes(other) && held.owner.is_some() && held.matches(*provider, account.as_deref(), found)).then_some(other));
        let submitted = || {
            self.state
                .records
                .iter()
                .filter(|(other, _)| competes(other))
                .find_map(|(other, record)| {
                    let request = record.live().find(|request| found.is_owned_by(request.id))?;
                    request
                        .claims_supplier(*provider, account.as_deref(), found)
                        .map(|claims| claims.then_some(other))
                        .map_err(|fault| DeploymentError::from(ChangeError { address: other.clone(), request: Some(request.id), fault }))
                        .transpose()
                })
                .transpose()
        };
        let declared = beside.iter().find(|other| {
            competes(&other.address)
                && (other.provider, &other.account) == (*provider, account)
                && found.location.contains(*provider, &other.found.location)
                && found.is(*provider, &other.found.identity)
        });
        let other = recorded.map_or_else(submitted, |other| Ok(Some(other)))?.or(declared.map(|other| &other.address));
        let reason = match (other, holder.adoption()) {
            (Some(other), _) => Some(format!("`{other}` holds it")),
            (None, Standing::Refused(refusal)) => Some(format!("{refusal}: {holder}")),
            (None, _) => None,
        };
        Ok(reason.map(|reason| refused(address, format!("cannot be adopted, as {reason}")).at(address.clone())))
    }

    fn station(&self, asset: Asset<'plan>) -> Option<(ProviderScope<'plan>, Station<'plan>)> {
        let named = self.planner.named;
        let on = |id: &Id<{ Kind::Machine }>| named.machines.iter().find(|machine| machine.id == *id);
        let placed = asset.machine().map(|_| asset).or_else(|| named.assets().find(|source| Some(source.address()) == asset.dependency()))?;
        let machine = on(placed.machine()?)?;
        let scope = machine.capacity.provider_scope()?;
        let attachment = asset.attachment().and_then(on).and_then(|target| {
            let held = self.state.acquired(&(&target.id).into(), &target.origin, crate::accounts::compute::provider(&target.capacity)).ok()?;
            let native = held.map(|held| held.identity.id).or_else(|| target.origin.id().map(str::to_owned))?;
            Some(Attachment { machine: native, interface: None })
        });
        let bytes = match asset {
            Asset::Disk(disk) => disk.size.map(|size| size.0),
            Asset::Address(_) | Asset::Image(_) | Asset::Snapshot(_) => None,
        };
        Some((ProviderScope { credential: placed.credential_scope().or(scope.credential), ..scope }, Station { machine, attachment, bytes }))
    }

    async fn stock(&self, records: &Records, scope: ProviderScope<'plan>, claims: NEVec<Claim<'plan, Station<'plan>>>) -> Reading {
        let machine = claims.first().declared.machine;
        let account = self.planner.operator.accounts.scope(scope.credential).placed(&machine.capacity, machine.origin.id(), None, None).await?;
        let adopted = |kind: Kind| {
            let claims = claims.iter().filter(move |claim| claim.address.kind() == kind);
            claims.filter_map(|claim| Some((AttachmentDeclaration { id: claim.adopted()?, attachment: claim.declared.attachment.as_ref() }, claim.declared.bytes)))
        };
        let declared = Declared {
            machines: adopted(Kind::Machine).map(|(placed, _)| Declaration::new(placed.id, [])).collect(),
            disks: adopted(Kind::Disk).collect(),
            snapshots: adopted(Kind::Snapshot).map(|(placed, _)| Declaration::new(placed.id, [])).collect(),
            images: adopted(Kind::Image).map(|(placed, _)| Declaration::new(placed.id, [])).collect(),
            addresses: adopted(Kind::Address).map(|(placed, _)| placed).collect(),
        };
        let stock = account.compute();
        self.holdings(stock, &claims, stock.survey(records, &declared).map(|stock| Held::Compute(Box::new(stock)))).await
    }

    async fn networks(&self, records: &Records, claims: NEVec<Claim<'plan, Part<'plan>>>) -> Reading {
        let Part { provider, network, .. } = claims.first().declared;
        let client = self.planner.operator.accounts.networks(provider, network.id.name()).await?;
        let specs = claims.iter().filter(|claim| claim.declared.subnet.is_none()).filter_map(|claim| {
            let Vpc { blocks, ipv6, .. } = claim.declared.network;
            let prefixes = blocks.iter().copied().collect();
            Some((claim.adopted()?, NetworkSpec { owner: Uuid::nil(), source: Source::Create, prefixes, ipv6: *ipv6, subnets: BTreeMap::new(), peers: BTreeSet::new(), ingress: None }))
        });
        let specs = specs.collect::<Vec<_>>();
        let wholes = specs.iter().map(|(id, spec)| Declaration::new(id, [spec])).collect::<Vec<_>>();
        let parts = claims.iter().filter_map(|claim| {
            let subnet = claim.declared.subnet?;
            Some(Declaration::new(claim.adopted()?, [resources::SubnetRequest { network: "", prefix: subnet.cidr, ipv6: subnet.ipv6, location: subnet.location.as_deref() }]))
        });
        let parts = parts.collect::<Vec<_>>();
        let survey = join((&*client as &dyn Supplier<Network>).survey(records, &wholes), (&*client as &dyn Supplier<resources::Subnet>).survey(records, &parts));
        self.holdings(&*client, &claims, survey.map(|(networks, subnets)| Held::Networks { networks, subnets })).await
    }

    async fn database(&self, records: &Records, claims: NEVec<Claim<'plan, &'plan HostedService>>) -> Reading {
        let (claim, accounts) = (claims.first(), &self.planner.operator.accounts);
        let account = accounts.database_account(&claim.address, claim.declared).await?;
        let servers = hosted::survey(&*account, claim.declared, claim.adopted(), records).await;
        self.holdings(&*account, &claims, ready(Held::Databases(servers))).await
    }

    async fn zone(&self, records: &Records, claims: NEVec<Claim<'plan, &'plan DnsZone>>) -> Reading {
        let declared_zone = claims.first().declared;
        let bound = self.planner.operator.accounts.zone_provider(declared_zone).await?;
        let bound = bound.ok_or_else(|| refused(&claims.first().address, "its names are managed outside its configured accounts"))?;
        let zones: &dyn Supplier<Zone> = &*bound;
        let declared = claims.iter().filter_map(Claim::adopted).map(|id| Declaration::new(id, [])).collect::<Vec<_>>();
        self.holdings(zones, &claims, zones.survey(records, &declared).map(Held::Zones)).await
    }
}
