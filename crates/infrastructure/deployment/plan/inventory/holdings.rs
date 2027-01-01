use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join, join5};
use itertools::{Itertools, chain};
use nonempty_collections::NEVec;
use serde::Serialize;
use serde_json::Value;
use zirbana::errors::grouped;
use zirbana::hosting::HostedService;
use zirbana::machine::Machine;
use zirbana::network;
use zirbana::provider::{DnsZone, ProviderAccount, ProviderScope, cloudflare};
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana_accounts::{Holder, Identity, Location, ObjectReference, Observation, Provider, ProviderError, Records, Refusal, Resource, Supplier, Survey};
use zirbana_compute::Suppliers;
use zirbana_dns::zones::Zone;
use zirbana_edge::Tunnel;
use zirbana_managed_databases::servers::Server;
use zirbana_object_storage::buckets::Bucket;
use zirbana_placement::candidates::Candidates;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_provisioning::record::Record;
use zirbana_virtual_networks::resources::{Network, Subnet};

use crate::DeploymentError;
use crate::definition::disclosure::disclosed;
use crate::errors::failure::report;
use crate::errors::refused;
use crate::host::each;
use crate::network::ingress::{dns, edge};
use crate::operator::Operator;
use crate::plan::drift::Unread;
use crate::services::hosted;
use crate::state::Snapshot;
use crate::state::work::Infrastructure;

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Clone, PartialEq, Eq)]
#[schemars(rename = "InventoryObject")]
pub struct Object {
    pub kind: String,
    #[serde(flatten)]
    pub account: Account,
    #[serde(flatten)]
    pub identity: Identity,
    pub name: Option<String>,
    pub address: Option<Address>,
    pub related: Option<Address> = None,
    pub holder: Option<String>,
    pub observed: Value,
}

impl fmt::Display for Object {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { kind, account: Account { provider, id, location: Location { region, zone }, parent }, identity, name, address, related, holder, .. } = self;
        write!(line, "{provider} {kind} {}", identity.id)?;
        name.iter().filter(|name| **name != identity.id).try_for_each(|name| write!(line, " ({name})"))?;
        parent.iter().try_for_each(|parent| write!(line, " under {}", parent.id))?;
        [id, region, zone].into_iter().flatten().try_for_each(|place| write!(line, " in {place}"))?;
        related.iter().try_for_each(|related| write!(line, " beside {related}"))?;
        match address {
            Some(address) => write!(line, " serves {address}"),
            None => line.write_str(" is undeclared"),
        }?;
        holder.iter().try_for_each(|holder| write!(line, " and belongs to {holder}"))
    }
}

#[report(Clone, Default, PartialEq, Eq)]
pub struct Holdings {
    pub objects: Vec<Object>,
    pub unread: BTreeSet<Unread>,
}

impl Holdings {
    pub const fn is_empty(&self) -> bool { self.objects.is_empty() && self.unread.is_empty() }
}

impl fmt::Display for Holdings {
    fn fmt(&self, lines: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.objects.iter().try_for_each(|object| writeln!(lines, "{object}"))?;
        self.unread.iter().try_for_each(|failure| writeln!(lines, "unread: {}", failure.reason))
    }
}

#[report(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Account {
    pub provider: Provider,
    #[serde(rename = "account")]
    pub id: Option<String>,
    #[serde(flatten)]
    pub location: Location,
    pub parent: Option<Identity> = None,
}

impl Account {
    pub(crate) fn object<T: Serialize>(&self, kind: impl fmt::Display, found: &Observation<T>, address: Option<Address>, holder: Option<&Holder>) -> Result<Object, serde_json::Error> {
        Ok(Object {
            kind: kind.to_string(),
            account: Self { location: self.place(found), ..self.clone() },
            identity: found.identity.clone(),
            name: found.name.clone(),
            address,
            holder: holder.map(ToString::to_string),
            observed: disclosed(serde_json::to_value(found)?),
            ..
        })
    }

    fn place<T>(&self, found: &Observation<T>) -> Location { if found.location == Location::default() { self.location.clone() } else { found.location.clone() } }
}

pub(crate) struct Surveying<'plan> {
    pub operator: &'plan Operator<'plan>,
    pub state: &'plan Snapshot,
    pub instances: &'plan [Instance<Hosting<Candidates>>],
    pub all: bool = false,
}

impl<'plan> Surveying<'plan> {
    pub(crate) async fn read(&self, selected: impl Fn(&Address) -> bool) -> (Holdings, Vec<DeploymentError>) {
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
        let networks = networks.into_iter().filter_map(|(account, claims)| Some((Place::Networks(provided.get(account?)?.0), claims)));
        let databases = self.instances.iter().filter_map(|instance| Some((instance, hosted::managed(instance)?))).filter(|(instance, _)| selected(&instance.address()));
        let databases =
            databases.filter_map(|(instance, offering)| Some((Place::Databases(offering), vec![self.claim(instance.address().child(Segment::Runtime), hosted::origin(environment, instance))?])));
        let shares = self.instances.iter().filter(|_| self.all).filter_map(|instance| Some((instance.hosting.provider()?, &instance.shares)));
        let buckets = shares.flat_map(|(offering, shares)| shares.iter().filter(|share| share.owner.kind() == Kind::Bucket).map(move |share| (offering, share)));
        let buckets = buckets.map(|(offering, share)| (offering, [Claim { address: share.owner.clone(), origin: &share.origin, id: Some(share.object().to_owned()) }]));
        let buckets = grouped::<_, _, Vec<_>>(buckets).into_iter().map(|(offering, claims)| (Place::Buckets(offering), claims));
        let tunnels = edge::tunnels(environment).into_iter().filter(|_| self.all);
        let tunnels = tunnels.filter_map(|(address, (zone, tunnel))| Some((Place::Tunnels(zone, tunnel), vec![self.claim(address, &tunnel.origin)?])));
        let zones = dns::declared(environment).into_iter().filter(|(address, _)| selected(address));
        let zones = zones.filter_map(|(address, (zone, origin))| Some((Place::Zones(zone), vec![self.claim(address, origin)?])));
        let places = chain!(stock, networks, databases, zones, buckets, tunnels).filter_map(|(place, claims)| Some((place, NEVec::try_from_vec(claims)?)));
        let read = each(places, self.operator.run.parallel, async |(place, claims)| {
            let survey = Box::pin(self.survey(records, place, &claims)).await;
            survey.map_err(|error| error.at(claims.first().address.clone()))
        });
        let (read, unopened): (Vec<_>, Vec<_>) = read.await.into_iter().partition_result();
        let ((held, unread), adoptions): ((Vec<_>, Vec<_>), Vec<_>) = read.into_iter().flatten().map(|(Holdings { objects, unread }, adoptions)| ((objects, unread), adoptions)).unzip();
        let adoptions = adoptions.into_iter().flatten().collect::<Vec<_>>();
        let conflicts = adoptions.iter().filter_map(|adoption| self.conflict(adoption, &adoptions, objects));
        (Holdings { objects: held.into_iter().flatten().collect(), unread: unread.into_iter().flatten().collect() }, conflicts.chain(unopened).collect())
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

    fn conflict(
        &self,
        Adoption { address, account: Account { provider, id, .. }, found, holder }: &Adoption,
        beside: &[Adoption],
        objects: &BTreeMap<&Address, ObjectReference>,
    ) -> Option<DeploymentError> {
        let competes = |other: &Address| other != address && other.kind() == address.kind();
        let recorded = objects.iter().find_map(|(&other, held)| (competes(other) && held.owner.is_some() && held.matches(*provider, id.as_deref(), found)).then_some(other));
        let submitted = || {
            let claims = |record: &Record<Infrastructure>| record.live().any(|request| request.claims_supplier(*provider, id.as_deref(), found));
            self.state.records.iter().find_map(|(other, record)| (competes(other) && claims(record)).then_some(other))
        };
        let declared = beside.iter().find(|other| {
            competes(&other.address) && (other.account.provider, &other.account.id) == (*provider, id) && found.location.contains(&other.found.location) && found.identity == other.found.identity
        });
        let other = recorded.or_else(submitted).or_else(|| declared.map(|other| &other.address));
        let reason = match (other, holder) {
            (Some(other), _) => format!("`{other}` holds it"),
            (None, Holder::Another(_) | Holder::Other(_)) => format!("{}: {holder}", Refusal::Foreign),
            (None, Holder::Project | Holder::Nobody | Holder::Unrecorded) => return None,
        };
        Some(refused(address, format!("cannot be adopted, as {reason}")).at(address.clone()))
    }

    async fn survey(&self, records: &Records, place: Place<'plan>, claims: &NEVec<Claim<'plan>>) -> Result<Vec<(Holdings, Vec<Adoption>)>, DeploymentError> {
        let (accounts, address) = (&self.operator.accounts, &claims.first().address);
        let reading = match place {
            Place::Compute(scope, machine) => {
                let account = accounts.account(scope, machine.origin.id()).await?;
                let Suppliers { disks, snapshots, images, addresses } = account.suppliers();
                let (machines, disks, snapshots, images, addresses) = join5(
                    self.surveyed(Kind::Machine, account.machines(), records, claims),
                    OptionFuture::from(disks.map(|disks| self.surveyed(Kind::Disk, disks, records, claims))),
                    OptionFuture::from(snapshots.map(|snapshots| self.surveyed(Kind::Snapshot, snapshots, records, claims))),
                    OptionFuture::from(images.map(|images| self.surveyed(Kind::Image, images, records, claims))),
                    OptionFuture::from(addresses.map(|addresses| self.surveyed(Kind::Address, addresses, records, claims))),
                )
                .await;
                return [Some(machines), disks, snapshots, images, addresses].into_iter().flatten().collect();
            }
            Place::Networks(provider) => {
                let client = accounts.networks(provider).await?;
                let (networks, subnets) = join(self.surveyed::<Network>(Kind::Network, &*client, records, claims), self.surveyed::<Subnet>(Kind::Subnet, &*client, records, claims)).await;
                return Ok(vec![networks?, subnets?]);
            }
            Place::Databases(offering) => self.surveyed::<Server>(Kind::Runtime, &*accounts.database_account(offering).await?, records, claims).await,
            Place::Buckets(offering) => {
                let storage = accounts.service_storage(offering).await?.ok_or_else(|| refused(address, "its supplier keeps no buckets"))?;
                self.surveyed::<Bucket>(Kind::Bucket, &*storage, records, claims).await
            }
            Place::Zones(zone) => {
                let bound = accounts.zone_provider(zone).await?.ok_or_else(|| refused(address, "its names are managed outside its configured accounts"))?;
                self.surveyed::<Zone>(Kind::Zone, &*bound, records, claims).await
            }
            Place::Tunnels(zone, tunnel) => self.surveyed::<Tunnel>(Kind::Tunnel, &accounts.edge(zone, tunnel).await?, records, claims).await,
        };
        reading.map(|reading| vec![reading])
    }

    async fn surveyed<T: Resource>(&self, kind: Kind, supplier: &dyn Supplier<T>, records: &Records, claims: &NEVec<Claim<'plan>>) -> Result<(Holdings, Vec<Adoption>), DeploymentError> {
        let claims = claims.iter().filter(|claim| claim.address.kind() == kind).collect::<Vec<_>>();
        let ids = claims.iter().filter_map(|claim| claim.adopted()).unique().collect::<Vec<_>>();
        let (account, Survey { resources, failures, .. }) = join(supplier.account(), supplier.survey(records, &ids)).await;
        let (id, unidentified) = match account {
            Err(error) if self.all => (None, Some(error)),
            account => (account?, None),
        };
        let shared = failures.iter().filter(|_| !self.all).find_map(|failure| ProviderError::shared(failure));
        shared.map_or(Ok(()), Err)?;
        let (location, unread) = (supplier.location(), failures.iter().chain(&unidentified).map(Unread::from).collect());
        let (mut objects, mut adoptions) = (Vec::new(), Vec::new());
        for surveyed in resources {
            let (found, holder) = (&surveyed.found, &surveyed.holder);
            let id = found.observed.native_account().map(str::to_owned).or_else(|| id.clone());
            let account = Account { provider: supplier.provider(), id, location: location.clone(), .. };
            let claim = claims.iter().find(|claim| claim.id.as_deref().is_some_and(|id| surveyed.is_named(id)) && self.is_standing(claim, &account, found));
            objects.push(account.object(kind, found, claim.map(|claim| claim.address.clone()), Some(holder))?);
            let Observation { identity, owner, condition, .. } = found;
            let found = Observation { location: account.place(found), ..Observation::new(&identity.id, &identity.immutable, owner.clone(), condition.clone(), ()) };
            let adopting = claims.iter().filter(|claim| claim.adopted().is_some_and(|id| surveyed.is_named(id)));
            adoptions.extend(adopting.map(|claim| Adoption { address: claim.address.clone(), account: account.clone(), found: found.clone(), holder: holder.clone() }));
        }
        Ok((Holdings { objects, unread }, adoptions))
    }

    fn is_standing<T>(&self, Claim { address, id, .. }: &Claim<'_>, account: &Account, found: &Observation<T>) -> bool {
        self.state.object(address).is_none_or(|held| {
            let is_superseded = held.owner.is_none() && id.as_deref().is_some_and(|id| !held.identity.has_id(id));
            let is_in_scope = || held.scope.as_ref().is_none_or(|scope| scope.contains(account.provider, &account.location));
            is_superseded || is_in_scope() && held.matches(account.provider, account.id.as_deref(), found)
        })
    }
}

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
    Networks(&'plan network::Provider),
    Databases(&'plan HostedService),
    Buckets(&'plan HostedService),
    Zones(&'plan DnsZone),
    Tunnels(&'plan DnsZone, &'plan cloudflare::Tunnel),
}

struct Adoption {
    address: Address,
    account: Account,
    found: Observation<()>,
    holder: Holder,
}
