use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::Serialize;
use zirbana::app::App;
use zirbana::daemon::OUTBOX_RELAY;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::resource::Request;
use zirbana::resource::queue::Role;

use crate::catalog::{Routing, interface};
use crate::resources::Resources;
use crate::scheduling::Evidence;
use crate::selection::Change;
use crate::services::{DeliveryMode, Instance, ServicePlacement};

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependencies {
    pub(crate) roots: BTreeSet<Address>,
    pub(crate) links: BTreeSet<Link>,
    pub(crate) retained: BTreeSet<Address>,
}

impl Dependencies {
    pub(crate) fn new<'app, M, P: ServicePlacement>(apps: impl IntoIterator<Item = &'app App> + Clone, resources: &Resources<M, P>) -> Self {
        let Resources { containers, daemons, instances } = resources;
        let declared = instances.iter().filter(|instance| instance.declared.is_some()).map(Instance::address).collect_vec();
        let stored = instances.iter().filter(|instance| instance.category != ServiceKind::Cache).flat_map(|instance| &instance.shares);
        let stored = stored.flat_map(|share| share.kind.messages().map(|message| &message.name).chain([&share.owner])).cloned();

        let runs = apps.clone().into_iter().flat_map(|app| app.processes().map(|(name, _)| Link::new(&app.id, Relation::Runs, &ProcessReference { app: app.id.clone(), process: name.clone() })));
        let requests = apps.clone().into_iter().flat_map(|app| {
            app.resources.iter().map(|(key, request)| match (request, request.queue_role()) {
                (Request::Process(called), _) => Link::new(&app.id, Relation::Uses, called),
                (_, Some(Role::Sender)) => Link::new(&app.id, Relation::Uses, request.address(&app.id, key)),
                _ => Link::new(&app.id, Relation::Needs, request.address(&app.id, key)),
            })
        });
        let ordered = daemons.iter().flat_map(|daemon| daemon.after.iter().map(|prior| Link::new(&daemon.id, Relation::Uses, prior)));
        let served = instances.iter().flat_map(|instance| {
            instance.shares.iter().flat_map(|share| {
                let messages = share.kind.messages().filter(|message| message.name != share.owner).map(|message| match message.delivery {
                    DeliveryMode::Stored { .. } => Link::new(message.name.clone(), Relation::Needs, share.owner.clone()),
                    DeliveryMode::Forwarded(_) => Link::new(share.owner.clone(), Relation::Uses, message.name.clone()),
                });
                let relayed = share.kind.messages().next().filter(|_| instance.placed.engine().is_some());
                let relay = relayed.and_then(|_| Id::<{ Kind::Daemon }>::parse_name(OUTBOX_RELAY).ok()).map(|relay| Link::new(share.owner.clone(), Relation::Configures, &relay));
                messages.chain(relay).chain([Link::new(share.owner.clone(), Relation::Needs, instance.address())])
            })
        });
        let fronted = instances.iter().filter(|instance| interface(instance.category).routing == Routing::Proxied);
        let proxies = instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy);
        let routed = fronted.cartesian_product(proxies).map(|(instance, proxy)| Link::new(instance.address(), Relation::Configures, proxy.address()));

        let programs = containers.iter().map(|container| Address::from(&container.id)).chain(daemons.iter().map(|daemon| Address::from(&daemon.id)));
        Self {
            roots: apps.into_iter().map(|app| Address::from(&app.id)).chain(programs).chain(declared.iter().cloned()).collect(),
            links: runs.chain(requests).chain(ordered).chain(served).chain(routed).collect(),
            retained: stored.chain(declared).collect(),
        }
    }

    #[must_use]
    pub const fn links(&self) -> &BTreeSet<Link> { &self.links }

    pub(crate) fn addresses(&self) -> impl Iterator<Item = &Address> { self.links.iter().flat_map(|link| [&link.from, &link.to]).chain(&self.roots) }

    pub fn declared(&self) -> impl Iterator<Item = &Address> { self.links.iter().filter(|link| link.relation != Relation::RunsOn).flat_map(|link| [&link.from, &link.to]).chain(&self.roots) }

    #[must_use]
    pub fn declares(&self, address: &Address) -> bool { self.declared().any(|declared| declared == address) }

    pub(crate) fn units(&self, change: &Change) -> BTreeSet<Address> {
        let everything = || self.roots.iter().filter(|root| !change.removed || !self.retained.contains(*root)).cloned().collect();
        change.chosen.as_ref().map_or_else(everything, |chosen| chosen.iter().cloned().collect())
    }

    pub(crate) fn present(&self, evidence: &Evidence) -> BTreeSet<&Address> {
        let mut present = self.addresses().filter(|address| evidence.lists(address)).collect::<BTreeSet<_>>();
        present.extend(self.links.iter().filter(|link| link.relation == Relation::Runs && evidence.lists(&link.to)).map(|link| &link.from));
        let needs = self.links.iter().filter(|link| link.relation == Relation::Needs && link.to.kind() != Kind::Instance).map(|link| (&link.from, [link]));
        let held = reach(&grouped(needs), present.iter().copied().filter(|address| address.kind() == Kind::App), |link| Some(&link.to));
        present.extend(held);
        present
    }

    fn calls(&self, app: &Address) -> impl Iterator<Item = &Address> {
        self.links.iter().filter(move |link| link.relation == Relation::Uses && link.from == *app && link.to.kind() == Kind::Process && !app.contains(&link.to)).map(|link| &link.to)
    }

    #[must_use]
    pub fn producers(&self, app: &Id<{ Kind::App }>) -> Vec<ProcessReference> { self.calls(&app.into()).filter_map(|called| called.try_into().ok()).collect() }

    #[must_use]
    pub fn waves(&self) -> Vec<Vec<Id<{ Kind::App }>>> {
        let mut waiting = self.roots.iter().filter(|root| root.kind() == Kind::App).collect::<BTreeSet<_>>();
        let waves = iter::from_fn(|| {
            let ready = waiting.iter().copied().filter(|app| !self.calls(app).any(|called| waiting.iter().any(|producer| producer.contains(called)))).collect::<BTreeSet<_>>();
            let wave = if ready.is_empty() { waiting.clone() } else { ready };
            waiting.retain(|app| !wave.contains(app));
            (!wave.is_empty()).then(|| wave.into_iter().filter_map(|app| app.try_into().ok()).collect())
        });
        waves.collect()
    }

    #[must_use]
    pub fn needed(&self, app: &Id<{ Kind::App }>) -> BTreeSet<&Address> {
        let root = self.roots.get(&app.into());
        reach(&grouped(self.links.iter().map(|link| (&link.from, [link]))), root, |link| Some(&link.to))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn reach<'link>(
    links: &BTreeMap<&'link Address, Vec<&'link Link>>,
    from: impl IntoIterator<Item = &'link Address>,
    next: impl Fn(&'link Link) -> Option<&'link Address>,
) -> BTreeSet<&'link Address> {
    let mut reached = from.into_iter().collect::<BTreeSet<_>>();
    let mut pending = reached.iter().copied().collect_vec();
    while let Some(address) = pending.pop() {
        pending.extend(links.get(address).into_iter().flatten().filter_map(|link| next(link)).filter(|address| reached.insert(address)));
    }
    reached
}
