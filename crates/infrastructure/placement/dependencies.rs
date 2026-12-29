use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::Itertools;
use serde::Serialize;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::values::{ProgramValue, app_name};
use zirbana::{app::App, errors::grouped, hosting::ServiceKind};
use zirbana::{resource::Request, resource::queue::Role};

use crate::catalog::{Routing, interface};
use crate::connection::source;
use crate::{
    resources::Resources,
    scheduling::Evidence,
    selection::Change,
    services::{DeliveryMode, MessageBinding, Share},
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum Relation {
    Runs,
    Needs,
    Configures,
    Uses,
    #[display("runs on")]
    RunsOn,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("{from} {relation} {to}")]
pub struct Link {
    pub from: Address,
    pub relation: Relation,
    pub to: Address,
}

impl Link {
    pub(crate) fn new(from: impl Into<Address>, relation: Relation, to: impl Into<Address>) -> Self { Self { from: from.into(), relation, to: to.into() } }

    pub(crate) fn message(owner: &Address, message: &MessageBinding) -> Option<Self> {
        (message.name != *owner).then(|| match message.delivery {
            DeliveryMode::Stored { .. } => Self::new(message.name.clone(), Relation::Needs, owner.clone()),
            DeliveryMode::Forwarded(_) => Self::new(owner.clone(), Relation::Uses, message.name.clone()),
        })
    }

    pub(crate) const fn holds(&self) -> bool { matches!(self.relation, Relation::Runs | Relation::Needs | Relation::Configures) }

    pub(crate) const fn consumes(&self) -> bool { matches!(self.relation, Relation::Needs | Relation::Configures | Relation::Uses) }

    pub(crate) fn requires(&self) -> bool { self.relation != Relation::Runs && self.to.kind() != Kind::Route }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependencies {
    pub(crate) roots: BTreeSet<Address>,
    pub(crate) links: BTreeSet<Link>,
    pub(crate) retained: BTreeSet<Address>,
    readers: Box<[(Address, Address)]>,
}

impl Dependencies {
    pub(crate) fn new<'app, M, P>(apps: impl IntoIterator<Item = &'app App> + Clone, resources: &Resources<M, P>, local: bool) -> Self {
        let Resources { containers, daemons, instances, volumes } = resources;
        let available = apps.clone().into_iter().map(|app| (app.id.name(), app)).collect::<BTreeMap<_, _>>();
        let target = |owner: &Address, value: &ProgramValue| match value {
            ProgramValue::ConnectionField { app, key, .. } => {
                let app = available.get(app_name(owner, app.as_ref())?)?;
                Some(source(app, key, app.resources.get(key)?))
            }
            ProgramValue::MachineAddress { machine, .. } if !local => Some(Address::from(machine)),
            _ => None,
        };
        let stated = apps.clone().into_iter().flat_map(|app| {
            let runs = app.processes().flat_map(|(name, process)| {
                let run = Address::from(&ProcessReference { app: app.id.clone(), process: name.clone() });
                let mounts = process.mounts.values().map(|volume| Link::new(run.clone(), Relation::Needs, volume));
                mounts.chain([Link::new(&app.id, Relation::Runs, run.clone())]).collect_vec()
            });
            let requests = app.resources.iter().map(|(key, request)| {
                let to = source(app, key, request);
                let relation = match (request, request.queue_role()) {
                    (Request::Process(_), _) | (_, Some(Role::Sender)) if to.kind() != Kind::Database => Relation::Uses,
                    _ => Relation::Needs,
                };
                Link::new(&app.id, relation, to)
            });
            runs.chain(requests)
        });
        let app_values = available.values().copied().flat_map(|app| {
            app.processes().flat_map(|(name, process)| {
                let source = Address::from(&ProcessReference { app: app.id.clone(), process: name.clone() });
                app.environment(Some(process)).map(move |(_, value)| (source.clone(), value))
            })
        });
        let container_values = containers.iter().flat_map(|container| container.env.values().map(move |value| (Address::from(&container.id), value)));
        let daemon_values = daemons.iter().flat_map(|daemon| daemon.env.values().map(move |value| (Address::from(&daemon.id), value)));
        let supplied = app_values.chain(container_values).chain(daemon_values).flat_map(|(source, value)| {
            let target = &target;
            value.parts().filter_map(move |value| {
                let to = target(&source, value)?;
                (source != to).then(|| Link::new(source.clone(), Relation::Uses, to))
            })
        });
        let ordered = daemons.iter().flat_map(|daemon| daemon.after.iter().map(|prior| Link::new(&daemon.id, Relation::Uses, prior)));
        let served = instances.iter().flat_map(|instance| {
            instance.shares.iter().flat_map(|share| {
                let messages = share.kind.messages().filter_map(|message| Link::message(&share.owner, message));
                messages.chain([Link::new(share.owner.clone(), Relation::Needs, instance.address())])
            })
        });
        let readers = instances.iter().filter(|instance| instance.shares.iter().any(Share::is_read)).flat_map(|instance| {
            let owners = instance.shares.iter().filter(|share| !share.is_read()).map(|share| (share.object(), share)).collect::<HashMap<_, _>>();
            instance.shares.iter().filter(|share| share.is_read()).filter_map(move |reader| Some((owners.get(reader.object())?.owner.clone(), reader.owner.clone())))
        });
        let fronted = instances.iter().filter(|instance| interface(instance.category).routing == Routing::Proxied);
        let proxies = instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy);
        let routed = fronted.cartesian_product(proxies).map(|(instance, proxy)| Link::new(instance.address(), Relation::Configures, proxy.address()));

        let stored = instances.iter().filter(|instance| instance.volume.is_some() || interface(instance.category).keeps_data).flat_map(|instance| {
            let shares = instance.shares.iter().flat_map(|share| share.kind.messages().map(|message| &message.name).chain([&share.owner]));
            shares.cloned().chain(instance.declared.as_ref().map(Address::from))
        });
        let programs = containers.iter().map(|container| Address::from(&container.id)).chain(daemons.iter().map(|daemon| Address::from(&daemon.id)));
        let servers = instances.iter().filter_map(|instance| instance.declared.as_ref()).map(Address::from);
        let mounted = containers.iter().flat_map(|container| container.mounts.values().map(|volume| Link::new(&container.id, Relation::Needs, volume)));
        let data = instances.iter().filter_map(|instance| Some(Link::new(instance.address(), Relation::Needs, instance.volume.as_ref()?)));
        let volumes = volumes.iter().map(|volume| Address::from(&volume.id));
        Self {
            roots: apps.into_iter().map(|app| Address::from(&app.id)).chain(programs).chain(servers).chain(volumes.clone()).collect(),
            links: stated.chain(supplied).chain(ordered).chain(served).chain(routed).chain(mounted).chain(data).collect(),
            retained: stored.chain(volumes).collect(),
            readers: readers.collect(),
        }
    }

    #[must_use]
    pub const fn links(&self) -> &BTreeSet<Link> { &self.links }

    pub fn readers(&self) -> impl Iterator<Item = (&Address, &Address)> { self.readers.iter().map(|(owner, reader)| (owner, reader)) }

    pub fn inputs<'held>(&'held self, program: &'held Address) -> impl Iterator<Item = &'held Address> {
        self.links.iter().filter(|link| link.from == *program && link.relation == Relation::Uses).map(|link| &link.to)
    }

    pub fn connections(&self) -> impl Iterator<Item = (&Address, &Address)> {
        self.links
            .iter()
            .filter(|link| matches!(link.relation, Relation::Needs | Relation::Uses) && matches!(link.from.kind(), Kind::App | Kind::Process | Kind::Container | Kind::Daemon))
            .map(|link| (&link.from, &link.to))
    }

    pub(crate) fn indexed(&self, end: fn(&Link) -> &Address) -> LinkIndex<'_> { LinkIndex(grouped(self.links.iter().map(|link| (end(link), [link])))) }

    fn addresses(&self) -> impl Iterator<Item = &Address> { self.links.iter().flat_map(|link| [&link.from, &link.to]).chain(&self.roots) }

    pub fn declared(&self) -> impl Iterator<Item = &Address> { self.links.iter().filter(|link| link.relation != Relation::RunsOn).flat_map(|link| [&link.from, &link.to]).chain(&self.roots) }

    #[must_use]
    pub fn declares(&self, address: &Address) -> bool { self.declared().any(|declared| declared == address) }

    pub(crate) fn units(&self, change: &Change) -> BTreeSet<Address> {
        let everything = || self.roots.iter().filter(|root| !change.removed || !self.retained.contains(*root)).cloned().collect();
        change.chosen.as_ref().map_or_else(everything, |chosen| chosen.iter().cloned().collect())
    }

    pub(crate) fn present(&self, evidence: &Evidence) -> BTreeSet<&Address> {
        let links = self.indexed(|link| &link.from);
        let runs = |address| links.of(address).any(|link| link.relation == Relation::Runs && evidence.lists(&link.to));
        let listed = self.addresses().filter(|&address| evidence.lists(address) || runs(address));
        reachable(listed, |_, address| links.of(address).filter(|link| link.relation == Relation::Needs && !matches!(link.to.kind(), Kind::Instance | Kind::Volume)).map(|link| &link.to).collect())
    }

    #[must_use]
    pub fn producers(&self, app: &Id<{ Kind::App }>) -> Vec<ProcessReference> {
        let caller = Address::from(app);
        let used = self.links.iter().filter(|link| link.relation == Relation::Uses && link.from == caller);
        used.filter_map(|link| ProcessReference::try_from(&link.to).ok()).filter(|called| called.app != *app).collect()
    }

    #[must_use]
    pub fn waves(&self) -> Vec<Vec<Id<{ Kind::App }>>> {
        let links = self.indexed(|link| &link.from);
        let apps = self.roots.iter().filter(|root| root.kind() == Kind::App);
        let calls = |app| links.of(app).filter(|link| link.relation == Relation::Uses).filter_map(|link| self.roots.get(&link.to.parent()?));
        let called = apps.map(|app| (app, reachable([app], |_, app| calls(app).collect()))).collect::<BTreeMap<_, _>>();
        let ranked = reachable(called.keys().map(|&app| (app, 0_usize)), |_, (producer, wave)| {
            let callers = called.iter().filter(|(_, reached)| reached.contains(producer) && called.get(producer) != Some(*reached));
            callers.map(|(&caller, _)| (caller, wave + 1)).collect()
        });
        let last = ranked.iter().filter(|&&(app, wave)| !ranked.contains(&(app, wave + 1)));
        grouped::<_, _, Vec<_>>(last.filter_map(|&(app, wave)| Some((wave, [app.try_into().ok()?])))).into_values().collect()
    }

    #[must_use]
    pub fn command_resources(&self, app: &App, apps: &[App]) -> BTreeSet<&Address> {
        let owner = Address::from(&app.id);
        let specified = app.env.values().flat_map(ProgramValue::connections).filter_map(|(stated, key, _)| {
            let name = app_name(&owner, stated)?;
            let referenced = apps.iter().find(|candidate| candidate.id.name() == name)?;
            Some(source(referenced, key, referenced.resources.get(key)?))
        });
        let choices = app.resources.iter().map(|(key, request)| source(app, key, request)).chain(specified).collect::<BTreeSet<_>>();
        let links = self.indexed(|link| &link.from);
        reachable(self.addresses().filter(|address| choices.contains(*address)), |_, address| match address.kind() {
            Kind::Process => Vec::new(),
            _ => links.of(address).map(|link| &link.to).collect(),
        })
    }
}

pub(crate) struct LinkIndex<'link>(BTreeMap<&'link Address, Vec<&'link Link>>);

impl<'link> LinkIndex<'link> {
    pub(crate) fn of(&self, address: &Address) -> impl Iterator<Item = &'link Link> { self.0.get(address).into_iter().flatten().copied() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn reachable<Fact: Copy + Ord>(from: impl IntoIterator<Item = Fact>, next: impl Fn(&BTreeSet<Fact>, Fact) -> Vec<Fact>) -> BTreeSet<Fact> {
    let mut reached = from.into_iter().collect::<BTreeSet<_>>();
    let mut pending = reached.iter().copied().collect_vec();
    while let Some(fact) = pending.pop() {
        pending.extend(next(&reached, fact).into_iter().filter(|&found| reached.insert(found)));
    }
    reached
}
