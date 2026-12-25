use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::Serialize;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::resource::Request;
use zirbana::resource::queue::Role;

use crate::catalog::{Routing, interface};
use crate::resources::Resources;
use crate::scheduling::Evidence;
use crate::selection::Change;
use crate::services::DeliveryMode;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[display("{from} {relation} {to}")]
pub struct Link {
    pub from: Address,
    pub relation: Relation,
    pub to: Address,
}

impl Link {
    pub(crate) fn new(from: impl Into<Address>, relation: Relation, to: impl Into<Address>) -> Self { Self { from: from.into(), relation, to: to.into() } }

    pub(crate) const fn holds(&self) -> bool { matches!(self.relation, Relation::Runs | Relation::Needs | Relation::Configures) }

    pub(crate) const fn consumes(&self) -> bool { matches!(self.relation, Relation::Needs | Relation::Configures | Relation::Uses) }

    pub(crate) fn requires(&self) -> bool { self.relation != Relation::Runs && self.to.kind() != Kind::Route }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependencies {
    pub(crate) roots: BTreeSet<Address>,
    pub(crate) links: BTreeSet<Link>,
    pub(crate) retained: BTreeSet<Address>,
}

impl Dependencies {
    pub(crate) fn new<'app, M, P>(apps: impl IntoIterator<Item = &'app App> + Clone, resources: &Resources<M, P>) -> Self {
        let Resources { containers, daemons, instances } = resources;
        let stated = apps.clone().into_iter().flat_map(|app| {
            let runs = app.processes().map(|(name, _)| Link::new(&app.id, Relation::Runs, &ProcessReference { app: app.id.clone(), process: name.clone() }));
            let requests = app.resources.iter().map(|(key, request)| {
                let relation = match (request, request.queue_role()) {
                    (Request::Process(_), _) | (_, Some(Role::Sender)) => Relation::Uses,
                    _ => Relation::Needs,
                };
                Link::new(&app.id, relation, request.address(&app.id, key))
            });
            runs.chain(requests)
        });
        let ordered = daemons.iter().flat_map(|daemon| daemon.after.iter().map(|prior| Link::new(&daemon.id, Relation::Uses, prior)));
        let served = instances.iter().flat_map(|instance| {
            instance.shares.iter().flat_map(|share| {
                let messages = share.kind.messages().filter(|message| message.name != share.owner).map(|message| match message.delivery {
                    DeliveryMode::Stored { .. } => Link::new(message.name.clone(), Relation::Needs, share.owner.clone()),
                    DeliveryMode::Forwarded(_) => Link::new(share.owner.clone(), Relation::Uses, message.name.clone()),
                });
                messages.chain([Link::new(share.owner.clone(), Relation::Needs, instance.address())])
            })
        });
        let fronted = instances.iter().filter(|instance| interface(instance.category).routing == Routing::Proxied);
        let proxies = instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy);
        let routed = fronted.cartesian_product(proxies).map(|(instance, proxy)| Link::new(instance.address(), Relation::Configures, proxy.address()));

        let stored = instances.iter().filter(|instance| instance.category != ServiceKind::Resource(ResourceKind::Cache)).flat_map(|instance| {
            let shares = instance.shares.iter().flat_map(|share| share.kind.messages().map(|message| &message.name).chain([&share.owner]));
            shares.cloned().chain(instance.declared.as_ref().map(Address::from))
        });
        let programs = containers.iter().map(|container| Address::from(&container.id)).chain(daemons.iter().map(|daemon| Address::from(&daemon.id)));
        let servers = instances.iter().filter_map(|instance| instance.declared.as_ref()).map(Address::from);
        Self {
            roots: apps.into_iter().map(|app| Address::from(&app.id)).chain(programs).chain(servers).collect(),
            links: stated.chain(ordered).chain(served).chain(routed).collect(),
            retained: stored.collect(),
        }
    }

    #[must_use]
    pub const fn links(&self) -> &BTreeSet<Link> { &self.links }

    pub(crate) fn indexed(&self, end: fn(&Link) -> &Address) -> Links<'_> { Links(grouped(self.links.iter().map(|link| (end(link), [link])))) }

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
        reach(listed, |_, address| links.of(address).filter(|link| link.relation == Relation::Needs && link.to.kind() != Kind::Instance).map(|link| &link.to).collect())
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
        let called = apps.map(|app| (app, reach([app], |_, app| calls(app).collect()))).collect::<BTreeMap<_, _>>();
        let ranked = reach(called.keys().map(|&app| (app, 0_usize)), |_, (producer, wave)| {
            let callers = called.iter().filter(|(_, reached)| reached.contains(producer) && called.get(producer) != Some(*reached));
            callers.map(|(&caller, _)| (caller, wave + 1)).collect()
        });
        let last = ranked.iter().filter(|&&(app, wave)| !ranked.contains(&(app, wave + 1)));
        grouped::<_, _, Vec<_>>(last.filter_map(|&(app, wave)| Some((wave, [app.try_into().ok()?])))).into_values().collect()
    }

    #[must_use]
    pub fn needed(&self, app: &Id<{ Kind::App }>) -> BTreeSet<&Address> {
        let links = self.indexed(|link| &link.from);
        reach(self.roots.get(&app.into()), |_, address| links.of(address).map(|link| &link.to).collect())
    }
}

pub(crate) struct Links<'link>(BTreeMap<&'link Address, Vec<&'link Link>>);

impl<'link> Links<'link> {
    pub(crate) fn of(&self, address: &Address) -> impl Iterator<Item = &'link Link> { self.0.get(address).into_iter().flatten().copied() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn reach<Fact: Copy + Ord>(from: impl IntoIterator<Item = Fact>, next: impl Fn(&BTreeSet<Fact>, Fact) -> Vec<Fact>) -> BTreeSet<Fact> {
    let mut reached = from.into_iter().collect::<BTreeSet<_>>();
    let mut pending = reached.iter().copied().collect_vec();
    while let Some(fact) = pending.pop() {
        pending.extend(next(&reached, fact).into_iter().filter(|&found| reached.insert(found)));
    }
    reached
}
