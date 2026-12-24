use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{BoxFuture, join};
use futures::{FutureExt, StreamExt, stream};
use serde::Serialize;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::{Asset, Machine};
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::{Declaration, Records, Refusal, Resource, Supplier, Survey};
use zirbana_compute::disks::Attachment;
use zirbana_compute::inventory::{Declared, Placed};
use zirbana_compute::machines::Change;
use zirbana_dns::zones::Zone;
use zirbana_managed_databases::servers::Server;
use zirbana_virtual_networks::resources::{Network, Segment as Part, Subnet};
use zirbana_virtual_networks::topology::{NetworkSpec, Source};

use crate::accounts::Accounts;
use crate::accounts::compute::size;
use crate::network::Topology;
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

struct Stated<'definition> {
    address: Address,
    origin: &'definition Origin,
}

pub(crate) struct Surveying<'plan> {
    pub named: &'plan Environment,
    pub accounts: &'plan Accounts,
    pub topology: Topology<'plan>,
    pub state: &'plan Snapshot,
    pub databases: Vec<(Address, &'plan zirbana::provider::digitalocean::Postgres)>,
}

type Surveyed = Result<(Holdings, Vec<DeploymentError>), (Address, DeploymentError)>;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'plan> Surveying<'plan> {
    pub(crate) async fn read(&self, bound: NonZero<usize>) -> (Vec<Holdings>, Vec<DeploymentError>) {
        let records = &self.records();
        let hosts = grouped::<_, _, Vec<_>>(self.named.machines.iter().filter_map(|machine| Some((serde_json::to_string(&machine.capacity.provider_scope()?).ok()?, [machine]))));
        let compute = hosts.into_values().map(|machines| self.compute(records, machines).boxed());
        let networks = self.topology.provided().map(|network| self.network(records, network).boxed());
        let databases = self.databases.iter().map(|(address, provider)| self.database(records, address, provider).boxed());
        let zones = crate::ingress::dns::adopted(self.named).map(|(address, zone, origin)| self.zone(records, Stated { address, origin }, zone).boxed());
        let surveys = compute.chain(networks).chain(databases).chain(zones).collect::<Vec<BoxFuture<'_, Option<Surveyed>>>>();
        let read = stream::iter(surveys).buffered(bound.get()).filter_map(core::future::ready).collect::<Vec<_>>().await;
        read.into_iter().fold((Vec::new(), Vec::new()), |(mut holdings, mut failures), surveyed| {
            match surveyed {
                Ok((held, conflicts)) => {
                    holdings.push(held);
                    failures.extend(conflicts);
                }
                Err((address, error)) => failures.push(error.at(address)),
            }
            (holdings, failures)
        })
    }

    fn records(&self) -> Records {
        let requests = self.state.records.values().flat_map(|record| record.standing.iter().chain(&record.latest)).map(|request| request.id);
        Records { objects: self.state.records.keys().filter_map(|address| self.state.held(address).ok()?).collect(), requests: requests.chain(self.topology.owners()).collect() }
    }

    fn is_new(&self, address: &Address, origin: &Origin) -> bool { origin.id().is_some() && matches!(self.state.acquired(address, origin), Ok(None)) }

    // --- [KINDS]

    async fn compute(&self, records: &Records, machines: Vec<&'plan Machine>) -> Option<Surveyed> {
        let here = |asset: &Asset<'_>| machines.iter().any(|machine| asset.machine() == Some(&machine.id));
        let assets = self.named.assets().filter(here).filter(|asset| self.is_new(&asset.address(), asset.origin())).collect::<Vec<_>>();
        let hosts = machines.iter().filter(|machine| self.is_new(&(&machine.id).into(), &machine.origin)).map(|machine| (*machine, size(&machine.capacity))).collect::<Vec<_>>();
        let first = hosts.first().map(|(machine, _)| *machine).or_else(|| assets.first().and_then(|asset| machines.iter().copied().find(|machine| asset.machine() == Some(&machine.id))))?;
        let native = |asset: Asset<'_>| {
            let machine = asset.attachment().and_then(|wanted| machines.iter().find(|machine| machine.id == *wanted))?;
            let held = self.state.held(&(&machine.id).into()).ok().flatten().map(|held| held.identity.id);
            Some(Attachment { machine: held.or_else(|| machine.origin.id().map(str::to_owned))?, interface: None })
        };
        let placed = assets.iter().filter_map(|asset| Some((*asset, asset.origin().id()?, native(*asset)))).collect::<Vec<_>>();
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
        let account = self.accounts.compute(&first.capacity, first.origin.id()).await;
        let account = match account {
            Ok(account) => account,
            Err(error) => return Some(Err(((&first.id).into(), error.into()))),
        };
        let held = account.stock().survey(records, &declared).await;
        let stated = |kind: fn(&Asset<'_>) -> bool| assets.iter().filter(move |asset| kind(asset)).map(|asset| Stated { address: asset.address(), origin: asset.origin() }).collect::<Vec<_>>();
        let conflicts = [
            conflicts(Some(&held.machines), hosts.iter().map(|(machine, _)| Stated { address: (&machine.id).into(), origin: &machine.origin })),
            conflicts(held.disks.as_ref(), stated(|asset| matches!(asset, Asset::Disk(_)))),
            conflicts(held.snapshots.as_ref(), stated(|asset| matches!(asset, Asset::Snapshot(_)))),
            conflicts(held.images.as_ref(), stated(|asset| matches!(asset, Asset::Image(_)))),
            conflicts(held.addresses.as_ref(), stated(|asset| matches!(asset, Asset::Address(_)))),
        ];
        Some(Ok((Holdings { account: first.capacity.to_string(), held: Held::Compute(Box::new(held)) }, conflicts.into_iter().flatten().collect())))
    }

    async fn network(&self, records: &Records, declared: &'plan zirbana::network::Vpc) -> Option<Surveyed> {
        let address = Address::from(&declared.id);
        let subnets = declared.subnets.iter().map(|subnet| (Stated { address: address.child(Segment::Subnet(subnet.cidr)), origin: &subnet.origin }, subnet)).collect::<Vec<_>>();
        let is_first = self.is_new(&address, &declared.origin);
        (is_first || subnets.iter().any(|(stated, _)| self.is_new(&stated.address, stated.origin))).then_some(())?;
        let provider = declared.provider.as_ref()?;
        let client = match self.accounts.networks(provider, declared.id.name()).await {
            Ok(client) => client,
            Err(error) => return Some(Err((address, error.into()))),
        };
        let (source, peers, prefixes) = (Source::Create, BTreeSet::new(), declared.blocks.iter().copied().collect());
        let spec = NetworkSpec { owner: Uuid::nil(), source, prefixes, subnets: BTreeMap::new(), peers, ingress: None };
        let taken = declared.origin.id().filter(|_| is_first).map(|id| Declaration { id, changes: vec![&spec] }).into_iter().collect::<Vec<_>>();
        let parts = subnets.iter().filter(|(stated, _)| self.is_new(&stated.address, stated.origin));
        let parts = parts.filter_map(|(stated, subnet)| Some(Declaration { id: stated.origin.id()?, changes: vec![Part { network: "", prefix: subnet.cidr, location: subnet.location.as_deref() }] }));
        let parts = parts.collect::<Vec<_>>();
        let (networks, segments) = join((&*client as &dyn Supplier<Network>).survey(records, &taken), (&*client as &dyn Supplier<Subnet>).survey(records, &parts)).await;
        let segmented = subnets.into_iter().map(|(stated, _)| stated).filter(|stated| self.is_new(&stated.address, stated.origin));
        let conflicts = conflicts(Some(&networks), is_first.then_some(Stated { address, origin: &declared.origin })).into_iter().chain(conflicts(Some(&segments), segmented)).collect();
        let account = client.location().region.iter().fold(client.provider().to_string(), |name, region| format!("{name} in {region}"));
        Some(Ok((Holdings { account, held: Held::Networks { networks, subnets: segments } }, conflicts)))
    }

    async fn database(&self, records: &Records, address: &Address, provider: &'plan zirbana::provider::digitalocean::Postgres) -> Option<Surveyed> {
        let instance = self.named.instances.iter().find(|instance| Address::from(&instance.id) == *address)?;
        self.is_new(&address.child(Segment::Runtime), &instance.origin).then_some(())?;
        let surveyed = hosted::survey(self.accounts, instance.id.name(), (provider, instance.origin.id()?), records).await;
        Some(surveyed.map_err(|error| (address.clone(), error)).map(|held| {
            let conflicts = conflicts(Some(&held), [Stated { address: address.clone(), origin: &instance.origin }]);
            (Holdings { account: provider.region.clone(), held: Held::Databases(held) }, conflicts)
        }))
    }

    async fn zone(&self, records: &Records, stated: Stated<'plan>, zone: &'plan zirbana::provider::DnsZone) -> Option<Surveyed> {
        self.is_new(&stated.address, stated.origin).then_some(())?;
        let id = stated.origin.id()?;
        let survey = async {
            let bound = self.accounts.zone_client(zone).await?;
            let zones: &dyn Supplier<Zone> = bound.managed()?;
            Ok::<_, DeploymentError>(zones.survey(records, &[Declaration { id, changes: Vec::new() }]).await)
        };
        Some(match survey.await {
            Ok(held) => {
                let conflicts = conflicts(Some(&held), [stated]);
                Ok((Holdings { account: zone.id().domain.to_string(), held: Held::Zones(held) }, conflicts))
            }
            Err(error) => Err((stated.address, error)),
        })
    }
}

fn conflicts<'plan, T: Resource>(survey: Option<&Survey<T>>, stated: impl IntoIterator<Item = Stated<'plan>>) -> Vec<DeploymentError> {
    let resources = survey.into_iter().flat_map(|survey| &survey.resources).collect::<Vec<_>>();
    let taken = stated.into_iter().filter(|stated| matches!(stated.origin, Origin::Adopt(_)));
    let refusals = taken.filter_map(|Stated { address, origin }| {
        let found = resources.iter().find(|held| Some(held.found.identity.id.as_str()) == origin.id())?;
        let (_, refusal) = found.conflicts().find(|(_, refusal)| *refusal == Refusal::Foreign)?;
        Some(refused(&address, format!("cannot be adopted, as {refusal}: {}", found.holder)).at(address))
    });
    refusals.collect()
}
