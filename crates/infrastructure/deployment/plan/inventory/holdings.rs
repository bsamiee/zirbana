use core::{fmt, future::ready, iter, num::NonZero};
use std::collections::BTreeMap;

use futures::future::{BoxFuture, join};
use futures::{FutureExt, StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::hosting::HostedService;
use zirbana::machine::Machine;
use zirbana::machine::assets::{Asset, AssetSite};
use zirbana::network::{self, Vpc};
use zirbana::provider::{DnsZone, ProviderLocation, ProviderScope};
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana_accounts::{Declaration, Holder, Location, ObjectReference, Observation, Provider, ProviderError, Records, Resource, Scope, Supplier, Survey, Surveyed, SyncStatus};
use zirbana_compute::attachments::Attachment;
use zirbana_compute::inventory::{AttachmentDeclaration, Declared};
use zirbana_dns::zones::Zone;
use zirbana_managed_databases::servers::Server;
use zirbana_provisioning::record::Record;
use zirbana_virtual_networks::resources::{self, Network};
use zirbana_virtual_networks::topology::NetworkSpec;

use crate::DeploymentError;
use crate::errors::refused;
use crate::network::ingress::dns;
use crate::operator::Operator;
use crate::services::hosted;
use crate::state::Snapshot;
use crate::state::work::Infrastructure;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOLDINGS]

#[derive(Debug, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Held {
    Compute(Box<zirbana_compute::inventory::Inventory>),
    #[display("{networks}{subnets}")]
    Networks {
        networks: Survey<Network>,
        subnets: Survey<resources::Subnet>,
    },
    Databases(Survey<Server>),
    Zones(Survey<Zone>),
}

pub(crate) trait Visitor {
    fn visit<T: Resource>(&mut self, kind: Kind, survey: &Survey<T>);
}

impl Held {
    pub(crate) fn each(&self, visitor: &mut impl Visitor) {
        match self {
            Self::Compute(stock) => {
                visitor.visit(Kind::Machine, &stock.machines);
                stock.disks.iter().for_each(|disks| visitor.visit(Kind::Disk, disks));
                stock.snapshots.iter().for_each(|snapshots| visitor.visit(Kind::Snapshot, snapshots));
                stock.images.iter().for_each(|images| visitor.visit(Kind::Image, images));
                stock.addresses.iter().for_each(|addresses| visitor.visit(Kind::Address, addresses));
            }
            Self::Networks { networks, subnets } => {
                visitor.visit(Kind::Network, networks);
                visitor.visit(Kind::Subnet, subnets);
            }
            Self::Databases(servers) => visitor.visit(Kind::Runtime, servers),
            Self::Zones(zones) => visitor.visit(Kind::Zone, zones),
        }
    }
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

impl fmt::Display for Holdings {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { provider, account, location, held, .. } = self;
        write!(out, "{provider}")?;
        account.iter().try_for_each(|account| write!(out, " account {account}"))?;
        location.zone.as_ref().or(location.region.as_ref()).into_iter().try_for_each(|place| write!(out, " in {place}"))?;
        write!(out, " holds:\n{held}")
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
    fn adopted(&self) -> Option<&'plan str> { self.origin.id().filter(|_| matches!(self.origin, Origin::Adopt { .. })) }
}

struct Station<'plan> {
    machine: &'plan Machine,
    placement: Option<&'plan str>,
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

struct Search<'survey> {
    holdings: &'survey Holdings,
    declared: Vec<(&'survey Address, &'survey str)>,
    adoptions: Vec<Adoption>,
    failure: Option<ProviderError>,
}

impl Visitor for Search<'_> {
    fn visit<T: Resource>(&mut self, kind: Kind, survey: &Survey<T>) {
        let Holdings { provider, account, location, .. } = self.holdings;
        let adoptions = self.declared.iter().filter(|(address, _)| address.kind() == kind).filter_map(|&(address, id)| {
            let Surveyed { found, holder, .. } = survey.resources.iter().find(|resource| resource.requested.as_deref() == Some(id))?;
            let location = if found.location == Location::default() { location } else { &found.location };
            Some(Adoption {
                address: address.clone(),
                provider: *provider,
                account: found.observed.native_account().or(account.as_deref()).map(str::to_owned),
                found: Observation { location: location.clone(), ..Observation::new(&found.identity.id, &found.identity.immutable, found.owner.clone(), found.condition.clone(), ()) },
                holder: holder.clone(),
            })
        });
        self.adoptions.extend(adoptions);
        self.failure = self.failure.take().or_else(|| survey.failures.iter().find_map(|failure| ProviderError::shared(failure)));
    }
}

pub(crate) struct Surveying<'plan> {
    pub operator: &'plan Operator<'plan>,
    pub state: &'plan Snapshot,
    pub databases: Vec<(Address, &'plan HostedService)>,
    pub all: bool = false,
}

type Reading = Result<(Holdings, Vec<Adoption>, Option<ProviderError>), DeploymentError>;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'plan> Surveying<'plan> {
    pub(crate) async fn read(&self, selected: impl Fn(&Address) -> bool) -> (Vec<Holdings>, Vec<DeploymentError>) {
        let objects = &self.state.records.keys().filter_map(|address| Some((address, self.state.object(address)?.clone()))).collect::<BTreeMap<_, _>>();
        let requests = self.state.all_records().flat_map(|(_, record)| record.requests()).flat_map(|request| iter::once(request.id).chain(request.orders.iter().map(|order| order.id)));
        let (environment, lost) = (self.operator.environment, self.operator.declarations().into_iter().filter_map(|declared| declared.origin.mark()));
        let records = &Records {
            objects: objects.values().cloned().chain(self.state.successors().map(|successor| successor.object.clone())).collect(),
            requests: requests.chain(self.operator.provided_networks().map(|network| self.operator.network_owner(network.id.name()))).chain(lost).collect(),
        };
        let machines = environment.machines.iter().filter_map(|machine| {
            let scope = machine.capacity.provider_scope()?;
            Some((scope.without_placement(), [self.claim((&machine.id).into(), &machine.origin, Station { machine, placement: scope.placement, .. })?]))
        });
        let assets = environment.assets().filter_map(|asset| {
            let site = environment.asset_site(asset)?;
            Some((site.scope.without_placement(), [self.claim(asset.address(), asset.origin(), self.station(asset, site))?]))
        });
        let stock = grouped::<_, _, Vec<_>>(machines.chain(assets));
        let provided = self.operator.provided_networks().filter_map(|network| Some((network.provider.as_ref()?, network))).collect::<Vec<_>>();
        let networks = grouped::<_, _, Vec<_>>(provided.iter().flat_map(|&(provider, network)| {
            let (address, account) = (Address::from(&network.id), provided.iter().position(|(held, _)| *held == provider));
            let subnets = network.subnets.iter();
            let subnets = subnets.map(move |subnet| self.claim(address.child(Segment::Subnet(subnet.cidr)), &subnet.origin, Part { provider, network, subnet: Some(subnet) }));
            iter::once(self.claim((&network.id).into(), &network.origin, Part { provider, network, .. })).chain(subnets).flatten().map(move |claim| (account, [claim]))
        }));
        let databases = self.databases.iter().filter(|(address, _)| selected(address)).filter_map(|(address, provider)| {
            let origin = environment.instances.iter().find(|instance| Address::from(&instance.id) == *address).map_or(const { &Origin::Create }, |instance| &instance.origin);
            self.claim(address.child(Segment::Runtime), origin, *provider)
        });
        let zones = dns::declared(environment).filter(|(address, ..)| selected(address)).unique_by(|(address, ..)| address.clone());
        let zones = zones.filter_map(|(address, zone, origin)| self.claim(address, origin, zone));
        let stock = stock.into_iter().filter_map(|(scope, claims)| Some((scope, NEVec::try_from_vec(claims)?)));
        let stock = stock.map(|(scope, claims)| (claims.first().address.clone(), self.stock(records, scope, claims).boxed()));
        let networks = networks.into_values().filter_map(NEVec::try_from_vec).map(|claims| (claims.first().address.clone(), self.networks(records, claims).boxed()));
        let databases = databases.map(NEVec::new).map(|claims| (claims.first().address.clone(), self.database(records, claims).boxed()));
        let zones = zones.map(NEVec::new).map(|claims| (claims.first().address.clone(), self.zone(records, claims).boxed()));
        let surveys = stock.chain(networks).chain(databases).chain(zones).collect::<Vec<(Address, BoxFuture<'_, Reading>)>>();
        let reading = stream::iter(surveys).map(|(address, survey)| survey.map(move |result| result.map_err(|error| error.at(address))));
        let read = reading.buffered(self.operator.run.parallel.get()).collect::<Vec<_>>().await;
        let (read, unopened): (Vec<_>, Vec<_>) = read.into_iter().partition_result();
        let (holdings, adoptions, unidentified): (Vec<_>, Vec<_>, Vec<_>) = read.into_iter().multiunzip();
        let adoptions = adoptions.into_iter().flatten().collect::<Vec<_>>();
        let conflicts = adoptions.iter().filter_map(|adoption| self.conflict(adoption, &adoptions, objects));
        (holdings, conflicts.chain(unidentified.into_iter().flatten().map(DeploymentError::from)).chain(unopened).collect())
    }

    fn claim<D>(&self, address: Address, origin: &'plan Origin, declared: D) -> Option<Claim<'plan, D>> {
        let id = match self.state.acquired(&address, origin, None) {
            Ok(None) if self.all || origin.id().is_some() => origin.id().map(str::to_owned),
            Ok(Some(held)) if self.all => Some(held.identity.id),
            Err(_) if self.all => self.state.object(&address).map(|held| held.identity.id.clone()),
            _ => return None,
        };
        Some(Claim { address, origin, declared, id })
    }

    fn conflict(&self, Adoption { address, provider, account, found, holder }: &Adoption, beside: &[Adoption], objects: &BTreeMap<&Address, ObjectReference>) -> Option<DeploymentError> {
        let competes = |other: &Address| other != address && other.kind() == address.kind();
        let recorded = objects.iter().find_map(|(&other, held)| (competes(other) && held.owner.is_some() && held.matches(*provider, account.as_deref(), found)).then_some(other));
        let submitted = || {
            let claims = |record: &Record<Infrastructure>| record.live().any(|request| request.claims_supplier(*provider, account.as_deref(), found));
            self.state.records.iter().find_map(|(other, record)| (competes(other) && claims(record)).then_some(other))
        };
        let declared = beside.iter().find(|other| {
            competes(&other.address) && (other.provider, &other.account) == (*provider, account) && found.location.contains(&other.found.location) && found.identity == other.found.identity
        });
        let other = recorded.or_else(submitted).or_else(|| declared.map(|other| &other.address));
        let reason = match (other, holder.adoption()) {
            (Some(other), _) => Some(format!("`{other}` holds it")),
            (None, SyncStatus::Refused(refusal)) => Some(format!("{refusal}: {holder}")),
            (None, _) => None,
        };
        reason.map(|reason| refused(address, format!("cannot be adopted, as {reason}")).at(address.clone()))
    }

    fn station(&self, asset: Asset<'plan>, AssetSite { machine, scope, .. }: AssetSite<'plan>) -> Station<'plan> {
        let attachment = asset.attachment().and_then(|id| self.operator.find::<Machine>(id)).and_then(|target| {
            let held = self.state.acquired(&(&target.id).into(), &target.origin, crate::accounts::compute::provider(&target.capacity)).ok()?;
            let native = held.map(|held| held.identity.id).or_else(|| target.origin.id().map(str::to_owned))?;
            Some(Attachment { machine: native, .. })
        });
        let bytes = match asset {
            Asset::Disk(disk) => disk.size.map(|size| size.0),
            Asset::Address(_) | Asset::Image(_) | Asset::Snapshot(_) => None,
        };
        Station { machine, placement: scope.placement, attachment, bytes }
    }

    async fn holdings<D: Sync>(&self, scope: &dyn Scope, claims: &NEVec<Claim<'_, D>>, survey: impl Future<Output = Held> + Send) -> Reading {
        let (account, held) = join(scope.account(), survey).await;
        let (account, unidentified) = match account {
            Err(error) if self.all => (None, Some(error)),
            account => (account?, None),
        };
        let declarations = claims.iter().filter_map(|claim| Some((claim.address.clone(), claim.id.clone()?))).collect();
        let holdings = Holdings { provider: scope.provider(), account, location: scope.location().clone(), held, declarations };
        let declared = claims.iter().filter_map(|claim| Some((&claim.address, claim.adopted()?))).collect();
        let (adoptions, failure) = {
            let mut read = Search { holdings: &holdings, declared, adoptions: Vec::new(), failure: None };
            holdings.held.each(&mut read);
            (read.adoptions, read.failure)
        };
        failure.filter(|_| !self.all).map_or(Ok(()), Err)?;
        Ok((holdings, adoptions, unidentified))
    }

    async fn stock(&self, records: &Records, scope: ProviderScope<'plan>, claims: NEVec<Claim<'plan, Station<'plan>>>) -> Reading {
        let Station { machine, placement, .. } = claims.first().declared;
        let placement = match scope.location {
            ProviderLocation::Incus { .. } => claims.iter().map(|claim| claim.declared.placement).all_equal_value().ok().flatten(),
            _ => placement,
        };
        let account = self.operator.accounts.account(ProviderScope { placement, ..scope }, &machine.capacity, machine.origin.id()).await?;
        let adopted = |kind: Kind| {
            let claims = claims.iter().filter(move |claim| claim.address.kind() == kind);
            claims.filter_map(|claim| Some(AttachmentDeclaration { id: claim.adopted()?, attachment: claim.declared.attachment.as_ref(), bytes: claim.declared.bytes }))
        };
        let declared = Declared {
            machines: adopted(Kind::Machine).map(|placed| Declaration { id: placed.id, changes: Vec::new() }).collect(),
            disks: adopted(Kind::Disk).collect(),
            snapshots: adopted(Kind::Snapshot).map(|placed| Declaration { id: placed.id, changes: Vec::new() }).collect(),
            images: adopted(Kind::Image).map(|placed| Declaration { id: placed.id, changes: Vec::new() }).collect(),
            addresses: adopted(Kind::Address).collect(),
        };
        let stock = account.compute();
        self.holdings(stock, &claims, stock.survey(records, &declared).map(|stock| Held::Compute(Box::new(stock)))).await
    }

    async fn networks(&self, records: &Records, claims: NEVec<Claim<'plan, Part<'plan>>>) -> Reading {
        let Part { provider, network, .. } = claims.first().declared;
        let client = self.operator.accounts.networks(provider, network.id.name()).await?;
        let specs = claims.iter().filter(|claim| claim.declared.subnet.is_none()).filter_map(|claim| {
            let Vpc { blocks, ipv6, .. } = claim.declared.network;
            let prefixes = blocks.iter().copied().collect();
            Some((claim.adopted()?, NetworkSpec { owner: Uuid::nil(), prefixes, ipv6: *ipv6, .. }))
        });
        let specs = specs.collect::<Vec<_>>();
        let wholes = specs.iter().map(|(id, spec)| Declaration { id, changes: vec![spec] }).collect::<Vec<_>>();
        let parts = claims.iter().filter_map(|claim| {
            let subnet = claim.declared.subnet?;
            let request = resources::SubnetRequest { network: "", prefix: subnet.cidr, ipv6: subnet.ipv6.map(crate::network::ipv6_access), location: subnet.location.as_deref(), .. };
            Some(Declaration { id: claim.adopted()?, changes: vec![request] })
        });
        let parts = parts.collect::<Vec<_>>();
        let survey = join((&*client as &dyn Supplier<Network>).survey(records, &wholes), (&*client as &dyn Supplier<resources::Subnet>).survey(records, &parts));
        self.holdings(&*client, &claims, survey.map(|(networks, subnets)| Held::Networks { networks, subnets })).await
    }

    async fn database(&self, records: &Records, claims: NEVec<Claim<'plan, &'plan HostedService>>) -> Reading {
        let (claim, accounts) = (claims.first(), &self.operator.accounts);
        let account = accounts.database_account(&claim.address, claim.declared).await?;
        let servers = hosted::survey(&*account, claim.declared, claim.adopted(), records).await;
        self.holdings(&*account, &claims, ready(Held::Databases(servers))).await
    }

    async fn zone(&self, records: &Records, claims: NEVec<Claim<'plan, &'plan DnsZone>>) -> Reading {
        let declared_zone = claims.first().declared;
        let bound = self.operator.accounts.zone_provider(declared_zone).await?;
        let bound = bound.ok_or_else(|| refused(&claims.first().address, "its names are managed outside its configured accounts"))?;
        let zones: &dyn Supplier<Zone> = &*bound;
        let declared = claims.iter().filter_map(Claim::adopted).map(|id| Declaration { id, changes: Vec::new() }).collect::<Vec<_>>();
        self.holdings(zones, &claims, zones.survey(records, &declared).map(Held::Zones)).await
    }
}
