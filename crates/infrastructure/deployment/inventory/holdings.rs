use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::FutureExt;
use futures::future::{BoxFuture, join};
use itertools::Itertools;
use serde::Serialize;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::machine::assets::Asset;
use zirbana::network::Vpc;
use zirbana::provider::DnsZone;
use zirbana::provider::digitalocean::Postgres;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::{Declaration, Records, Refusal, Resource, Supplier, Survey};
use zirbana_compute::disks::Attachment;
use zirbana_compute::inventory::{Declared, Placed};
use zirbana_compute::machines::Change;
use zirbana_dns::zones::Zone;
use zirbana_managed_databases::servers::Server;
use zirbana_virtual_networks::resources::{Network, Segment as Part, Subnet};
use zirbana_virtual_networks::topology::{NetworkSpec, Source};

use super::each;
use crate::accounts::compute::size;
use crate::ingress::dns;
use crate::network::Topology;
use crate::plan::Planner;
use crate::state::Snapshot;
use crate::storage::refused;
use crate::{DeploymentError, hosted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Held {
    Compute(Box<zirbana_compute::inventory::Inventory>),
    Networks { networks: Survey<Network>, subnets: Survey<Subnet> },
    Databases(Survey<Server>),
    Zones(Survey<Zone>),
}

#[derive(Debug, Serialize)]
pub struct Holdings {
    pub account: String,
    #[serde(flatten)]
    pub held: Held,
}

impl fmt::Display for Holdings {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "account {} holds:", self.account)?;
        match &self.held {
            Held::Compute(held) => write!(out, "{held}"),
            Held::Networks { networks, subnets } => write!(out, "{}{}", networks.lines("network"), subnets.lines("subnet")),
            Held::Databases(held) => write!(out, "{}", held.lines("database server")),
            Held::Zones(held) => write!(out, "{}", held.lines("zone")),
        }
    }
}

pub(crate) struct Surveying<'plan> {
    pub planner: &'plan Planner<'plan>,
    pub topology: Topology<'plan>,
    pub state: &'plan Snapshot,
    pub databases: Vec<(Address, &'plan Postgres)>,
}

type Surveyed = Result<Option<(Holdings, Vec<DeploymentError>)>, DeploymentError>;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'plan> Surveying<'plan> {
    pub(crate) async fn read(&self) -> (Vec<Holdings>, Vec<DeploymentError>) {
        let records = &self.records();
        let hosts = grouped::<_, _, Vec<_>>(self.planner.named.machines.iter().filter_map(|machine| Some((serde_json::to_string(&machine.capacity.provider_scope()?).ok()?, [machine]))));
        let compute = hosts.into_values().filter_map(|machines| Some((Address::from(&machines.first()?.id), self.compute(records, machines).boxed())));
        let networks = self.topology.provided().map(|network| (Address::from(&network.id), self.network(records, network).boxed()));
        let databases = self.databases.iter().map(|(address, provider)| (address.clone(), self.database(records, address, provider).boxed()));
        let zones = dns::adopted(self.planner.named).map(|(address, zone, origin)| (address.clone(), self.zone(records, (address, origin), zone).boxed()));
        let surveys = compute.chain(networks).chain(databases).chain(zones).collect::<Vec<(Address, BoxFuture<'_, Surveyed>)>>();
        let read = each(surveys, self.planner.bound, async |(address, survey)| survey.await.map_err(|error| error.at(address))).await;
        let (held, failed): (Vec<_>, Vec<_>) = read.into_iter().partition_result();
        let (holdings, conflicts): (Vec<_>, Vec<_>) = held.into_iter().flatten().unzip();
        (holdings, conflicts.into_iter().flatten().chain(failed).collect())
    }

    fn records(&self) -> Records {
        let requests = self.state.records.values().flat_map(|record| record.standing.iter().chain(&record.latest)).map(|request| request.id);
        Records { objects: self.state.records.keys().filter_map(|address| self.state.held(address).ok()?).collect(), requests: requests.chain(self.topology.owners()).collect() }
    }

    fn is_new(&self, address: &Address, origin: &Origin) -> bool { origin.id().is_some() && matches!(self.state.acquired(address, origin), Ok(None)) }

    // --- [KINDS]

    async fn compute(&self, records: &Records, machines: Vec<&'plan Machine>) -> Surveyed {
        let on = |wanted: Option<&Id<{ Kind::Machine }>>| machines.iter().copied().find(|machine| Some(&machine.id) == wanted);
        let assets = self.planner.named.assets().filter(|asset| on(asset.machine()).is_some() && self.is_new(&asset.address(), asset.origin())).collect::<Vec<_>>();
        let hosts = machines.iter().filter(|machine| self.is_new(&(&machine.id).into(), &machine.origin)).map(|machine| (*machine, size(&machine.capacity))).collect::<Vec<_>>();
        let Some(first) = hosts.first().map(|(machine, _)| *machine).or_else(|| on(assets.first()?.machine())) else { return Ok(None) };
        let native = |asset: &Asset<'_>| {
            let machine = on(asset.attachment())?;
            let held = self.state.held(&(&machine.id).into()).ok().flatten().map(|held| held.identity.id);
            Some(Attachment { machine: held.or_else(|| machine.origin.id().map(str::to_owned))?, interface: None })
        };
        let placed = assets.iter().filter_map(|asset| Some((*asset, asset.origin().id()?, native(asset)))).collect::<Vec<_>>();
        let mut declared = Declared::default();
        declared.machines.extend(hosts.iter().filter_map(|(machine, size)| Some(Declaration { id: machine.origin.id()?, changes: size.iter().map(Change::Resize).collect() })));
        for (asset, id, attachment) in &placed {
            let place = Placed { id, attachment: attachment.as_ref() };
            match asset {
                Asset::Disk(disk) => declared.disks.push((place, disk.size.map(|size| size.0))),
                Asset::Snapshot(_) => declared.snapshots.push(id),
                Asset::Image(_) => declared.images.push(id),
                Asset::Address(_) => declared.addresses.push(place),
            }
        }
        let account = self.planner.operator.accounts.compute(&first.capacity, first.origin.id()).await?;
        let held = account.stock().survey(records, &declared).await;
        let stated = hosts.iter().map(|(machine, _)| (Address::from(&machine.id), &machine.origin)).chain(assets.iter().map(|asset| (asset.address(), asset.origin()))).collect::<Vec<_>>();
        let conflicts = [
            conflicts(Kind::Machine, Some(&held.machines), &stated),
            conflicts(Kind::Disk, held.disks.as_ref(), &stated),
            conflicts(Kind::Snapshot, held.snapshots.as_ref(), &stated),
            conflicts(Kind::Image, held.images.as_ref(), &stated),
            conflicts(Kind::Address, held.addresses.as_ref(), &stated),
        ];
        Ok(Some((Holdings { account: first.capacity.to_string(), held: Held::Compute(Box::new(held)) }, conflicts.into_iter().flatten().collect())))
    }

    async fn network(&self, records: &Records, declared: &'plan Vpc) -> Surveyed {
        let address = Address::from(&declared.id);
        let new = declared.subnets.iter().map(|subnet| (address.child(Segment::Subnet(subnet.cidr)), subnet)).filter(|(part, subnet)| self.is_new(part, &subnet.origin)).collect::<Vec<_>>();
        let whole = self.is_new(&address, &declared.origin).then_some((address, &declared.origin));
        let Some(provider) = declared.provider.as_ref().filter(|_| whole.is_some() || !new.is_empty()) else { return Ok(None) };
        let client = self.planner.operator.accounts.networks(provider, declared.id.name()).await?;
        let (source, peers, prefixes) = (Source::Create, BTreeSet::new(), declared.blocks.iter().copied().collect());
        let spec = NetworkSpec { owner: Uuid::nil(), source, prefixes, subnets: BTreeMap::new(), peers, ingress: None };
        let taken = whole.iter().filter_map(|(_, origin)| Some(Declaration { id: origin.id()?, changes: vec![&spec] })).collect::<Vec<_>>();
        let parts = new.iter().filter_map(|(_, subnet)| Some(Declaration { id: subnet.origin.id()?, changes: vec![Part { network: "", prefix: subnet.cidr, location: subnet.location.as_deref() }] }));
        let parts = parts.collect::<Vec<_>>();
        let (networks, subnets) = join((&*client as &dyn Supplier<Network>).survey(records, &taken), (&*client as &dyn Supplier<Subnet>).survey(records, &parts)).await;
        let segments = new.iter().map(|(part, subnet)| (part.clone(), &subnet.origin)).collect::<Vec<_>>();
        let conflicts = [conflicts(Kind::Network, Some(&networks), whole.as_slice()), conflicts(Kind::Subnet, Some(&subnets), &segments)].into_iter().flatten().collect();
        let account = client.location().region.iter().fold(client.provider().to_string(), |name, region| format!("{name} in {region}"));
        Ok(Some((Holdings { account, held: Held::Networks { networks, subnets } }, conflicts)))
    }

    async fn database(&self, records: &Records, address: &Address, provider: &'plan Postgres) -> Surveyed {
        let instance = self.planner.named.instances.iter().find(|instance| Address::from(&instance.id) == *address);
        let instance = instance.filter(|instance| self.is_new(&address.child(Segment::Runtime), &instance.origin));
        let Some((instance, id)) = instance.and_then(|instance| Some((instance, instance.origin.id()?))) else { return Ok(None) };
        let held = hosted::survey(&self.planner.operator.accounts, instance.id.name(), provider, id, records).await?;
        let conflicts = conflicts(Kind::Instance, Some(&held), &[(address.clone(), &instance.origin)]);
        Ok(Some((Holdings { account: provider.region.clone(), held: Held::Databases(held) }, conflicts)))
    }

    async fn zone(&self, records: &Records, stated: (Address, &'plan Origin), zone: &'plan DnsZone) -> Surveyed {
        let Some(id) = stated.1.id().filter(|_| self.is_new(&stated.0, stated.1)) else { return Ok(None) };
        let bound = self.planner.operator.accounts.zone_client(zone).await?;
        let zones: &dyn Supplier<Zone> = bound.managed()?;
        let held = zones.survey(records, &[Declaration { id, changes: Vec::new() }]).await;
        let conflicts = conflicts(Kind::Zone, Some(&held), &[stated]);
        Ok(Some((Holdings { account: zone.id().domain().to_string(), held: Held::Zones(held) }, conflicts)))
    }
}

fn conflicts<T: Resource>(kind: Kind, survey: Option<&Survey<T>>, stated: &[(Address, &Origin)]) -> Vec<DeploymentError> {
    let foreign = survey.into_iter().flat_map(|survey| &survey.resources).filter(|held| held.conflicts().any(|(_, refusal)| refusal == Refusal::Foreign));
    let refused = foreign.flat_map(|held| {
        let taken = stated.iter().filter(|(address, origin)| address.kind() == kind && matches!(origin, Origin::Adopt(id) if *id == held.found.identity.id));
        taken.map(|(address, _)| refused(address, format!("cannot be adopted, as {}: {}", Refusal::Foreign, held.holder)).at(address.clone()))
    });
    refused.collect()
}
