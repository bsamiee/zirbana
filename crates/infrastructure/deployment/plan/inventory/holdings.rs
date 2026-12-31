use core::{fmt, iter};
use std::collections::BTreeMap;

use futures::FutureExt;
use futures::future::join;
use itertools::{Itertools, chain};
use nonempty_collections::NEVec;
use serde::Serialize;
use zirbana::errors::grouped;
use zirbana::hosting::HostedService;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::network;
use zirbana::provider::{DnsZone, ProviderAccount, ProviderScope, cloudflare};
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana_accounts::{Holder, Location, ObjectReference, Observation, Provider, ProviderError, Records, Resource, Scope, Supplier, Survey, Surveyed, SyncStatus};
use zirbana_compute::inventory::Requested;
use zirbana_dns::zones::Zone;
use zirbana_edge::Tunnel;
use zirbana_managed_databases::servers::Server;
use zirbana_object_storage::buckets::Bucket;
use zirbana_placement::candidates::Candidates;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_provisioning::record::Record;
use zirbana_virtual_networks::resources::{self, Network};

use crate::DeploymentError;
use crate::errors::refused;
use crate::host::each;
use crate::network::ingress::{dns, edge};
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
    #[serde(skip)]
    Buckets(Survey<Bucket>),
    #[serde(skip)]
    Tunnels(Survey<Tunnel>),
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
            Self::Buckets(buckets) => visitor.visit(Kind::Bucket, buckets),
            Self::Tunnels(tunnels) => visitor.visit(Kind::Tunnel, tunnels),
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

struct Claim<'plan> {
    address: Address,
    origin: &'plan Origin,
    id: Option<String>,
}

impl<'plan> Claim<'plan> {
    fn adopted(&self) -> Option<&'plan str> { self.origin.id().filter(|_| matches!(self.origin, Origin::Adopt { .. })) }
}

enum Place<'plan> {
    Compute(ProviderScope<'plan>, &'plan Machine),
    Networks(&'plan network::Provider, &'plan Name),
    Databases(&'plan HostedService),
    Buckets(&'plan HostedService),
    Zones(&'plan DnsZone),
    Tunnels(&'plan DnsZone, &'plan cloudflare::Tunnel),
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
    pub instances: &'plan [Instance<Hosting<Candidates>>],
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
            Some((scope.without_placement(), [((scope.placement, machine), self.claim((&machine.id).into(), &machine.origin)?)]))
        });
        let assets = environment.assets().filter_map(|asset| {
            let site = environment.asset_site(asset)?;
            Some((site.scope.without_placement(), [((site.scope.placement, site.machine), self.claim(asset.address(), asset.origin())?)]))
        });
        let stock = grouped::<_, _, Vec<_>>(machines.chain(assets)).into_iter().filter_map(|(scope, held)| {
            let (sites, claims): (Vec<_>, Vec<_>) = held.into_iter().unzip();
            let is_pooled = matches!(scope.account, ProviderAccount::Incus { .. });
            let mut placements = sites.iter().map(|(placement, _)| *placement).filter(|placement| is_pooled || placement.is_some());
            Some((Place::Compute(ProviderScope { placement: placements.all_equal_value().ok().flatten(), ..scope }, sites.first()?.1), claims))
        });
        let provided = self.operator.provided_networks().filter_map(|network| Some((network.provider.as_ref()?, network))).collect::<Vec<_>>();
        let networks = grouped::<_, _, Vec<_>>(provided.iter().flat_map(|&(provider, network)| {
            let (address, account) = (Address::from(&network.id), provided.iter().position(|(held, _)| *held == provider));
            let subnets = network.subnets.iter().map(move |subnet| self.claim(address.child(Segment::Subnet(subnet.cidr)), &subnet.origin));
            iter::once(self.claim((&network.id).into(), &network.origin)).chain(subnets).flatten().map(move |claim| (account, [claim]))
        }));
        let networks = networks.into_iter().filter_map(|(account, claims)| {
            let &(provider, network) = provided.get(account?)?;
            Some((Place::Networks(provider, network.id.name()), claims))
        });
        let databases = self.instances.iter().filter_map(|instance| Some((instance, hosted::managed(instance)?))).filter(|(instance, _)| selected(&instance.address()));
        let databases =
            databases.filter_map(|(instance, offering)| Some((Place::Databases(offering), vec![self.claim(instance.address().child(Segment::Runtime), hosted::origin(environment, instance))?])));
        let shares = self.instances.iter().filter(|_| self.all).filter_map(|instance| Some((instance.hosting.provider()?, &instance.shares)));
        let buckets = shares.flat_map(|(offering, shares)| shares.iter().filter(|share| share.owner.kind() == Kind::Bucket).map(move |share| (offering, share)));
        let buckets = buckets.map(|(offering, share)| (offering, [Claim { address: share.owner.clone(), origin: &share.origin, id: Some(share.object().to_owned()) }]));
        let buckets = grouped::<_, _, Vec<_>>(buckets).into_iter().map(|(offering, claims)| (Place::Buckets(offering), claims));
        let tunnels = edge::tunnels(environment).into_iter().filter(|_| self.all);
        let tunnels = tunnels.filter_map(|(address, (zone, tunnel))| Some((Place::Tunnels(zone, tunnel), vec![self.claim(address, &tunnel.origin)?])));
        let zones = dns::declared(environment).filter(|(address, ..)| selected(address)).unique_by(|(address, ..)| address.clone());
        let zones = zones.filter_map(|(address, zone, origin)| Some((Place::Zones(zone), vec![self.claim(address, origin)?])));
        let places = chain!(stock, networks, databases, zones, buckets, tunnels).filter_map(|(place, claims)| Some((place, NEVec::try_from_vec(claims)?)));
        let read = each(places, self.operator.run.parallel, async |(place, claims)| {
            let survey = Box::pin(self.survey(records, place, &claims)).await;
            survey.map_err(|error| error.at(claims.first().address.clone()))
        });
        let (read, unopened): (Vec<_>, Vec<_>) = read.await.into_iter().partition_result();
        let (holdings, adoptions, unidentified): (Vec<_>, Vec<_>, Vec<_>) = read.into_iter().multiunzip();
        let adoptions = adoptions.into_iter().flatten().collect::<Vec<_>>();
        let conflicts = adoptions.iter().filter_map(|adoption| self.conflict(adoption, &adoptions, objects));
        (holdings, conflicts.chain(unidentified.into_iter().flatten().map(DeploymentError::from)).chain(unopened).collect())
    }

    fn claim(&self, address: Address, origin: &'plan Origin) -> Option<Claim<'plan>> {
        let id = match self.state.acquired(&address, origin, None) {
            Ok(None) if self.all || origin.id().is_some() => origin.id().map(str::to_owned),
            Ok(Some(held)) if self.all => Some(held.identity.id),
            Err(_) if self.all => self.state.object(&address).map(|held| held.identity.id.clone()),
            _ => return None,
        };
        Some(Claim { address, origin, id })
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

    async fn holdings(&self, scope: &dyn Scope, claims: &NEVec<Claim<'_>>, survey: impl Future<Output = Held>) -> Reading {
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

    async fn survey(&self, records: &Records, place: Place<'plan>, claims: &NEVec<Claim<'plan>>) -> Reading {
        let (accounts, address) = (&self.operator.accounts, &claims.first().address);
        let adopted = |kind: Kind| claims.iter().filter(|claim| claim.address.kind() == kind).filter_map(Claim::adopted).collect::<Vec<_>>();
        match place {
            Place::Compute(scope, machine) => {
                let account = accounts.account(scope, &machine.capacity, machine.origin.id()).await?;
                let [machines, disks, snapshots, images, addresses] = [Kind::Machine, Kind::Disk, Kind::Snapshot, Kind::Image, Kind::Address].map(adopted);
                let (stock, requested) = (account.compute(), Requested { machines, disks, snapshots, images, addresses });
                self.holdings(stock, claims, stock.survey(records, &requested).map(|stock| Held::Compute(Box::new(stock)))).await
            }
            Place::Networks(provider, network) => {
                let client = accounts.networks(provider, network).await?;
                let [networks, subnets] = [Kind::Network, Kind::Subnet].map(adopted);
                let survey = join((&*client as &dyn Supplier<Network>).survey(records, &networks), (&*client as &dyn Supplier<resources::Subnet>).survey(records, &subnets));
                self.holdings(&*client, claims, survey.map(|(networks, subnets)| Held::Networks { networks, subnets })).await
            }
            Place::Databases(offering) => self.surveyed::<Server>(&*accounts.database_account(address, offering).await?, records, claims, Held::Databases).await,
            Place::Buckets(offering) => {
                let storage = accounts.service_storage(offering).await?.ok_or_else(|| refused(address, "its supplier keeps no buckets"))?;
                self.surveyed::<Bucket>(&*storage, records, claims, Held::Buckets).await
            }
            Place::Zones(zone) => {
                let bound = accounts.zone_provider(zone).await?.ok_or_else(|| refused(address, "its names are managed outside its configured accounts"))?;
                self.surveyed::<Zone>(&*bound, records, claims, Held::Zones).await
            }
            Place::Tunnels(zone, tunnel) => self.surveyed::<Tunnel>(&accounts.edge(zone, tunnel).await?, records, claims, Held::Tunnels).await,
        }
    }

    async fn surveyed<T: Resource>(&self, supplier: &dyn Supplier<T>, records: &Records, claims: &NEVec<Claim<'plan>>, held: fn(Survey<T>) -> Held) -> Reading {
        let ids = claims.iter().filter_map(Claim::adopted).collect::<Vec<_>>();
        self.holdings(supplier, claims, supplier.survey(records, &ids).map(held)).await
    }
}
