use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::Itertools;
use serde::Serialize;
use zirbana::program::ProgramKind;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::resource::connection::Property;
use zirbana::values::{Field, Supplier, View};
use zirbana::{app::App, errors::grouped, hosting::ServiceKind};
use zirbana::{resource::Request, resource::queue::Role};

use crate::catalog::{Routing, interface};
use crate::connection::source;
use crate::{
    resources::Resources,
    scheduling::Evidence,
    selection::Change,
    services::{DeliveryMode, Instance, MessageBinding, Share},
};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LINKS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum Relation {
    Runs,
    Needs,
    Configures,
    Serves,
    Uses,
    Calls,
    References,
    #[display("starts after")]
    Follows,
    #[display("runs on")]
    RunsOn,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effect {
    Owns,
    Brings,
    Keeps,
    Notifies,
    Waits,
    Connects,
}

impl Relation {
    const fn effects(self) -> &'static [Effect] {
        use Effect::{Brings, Connects, Keeps, Notifies, Owns, Waits};

        match self {
            Self::Runs => &[Owns],
            Self::Needs => &[Owns, Brings, Keeps, Notifies, Waits, Connects],
            Self::Configures => &[Owns, Brings, Keeps, Notifies],
            Self::Serves => &[Owns, Notifies],
            Self::Uses => &[Brings, Keeps, Notifies, Waits, Connects],
            Self::Calls => &[Brings, Keeps, Notifies, Connects],
            Self::References => &[Keeps, Notifies],
            Self::Follows => &[Waits],
            Self::RunsOn => &[Brings, Keeps],
        }
    }

    pub(crate) fn has(self, effect: Effect) -> bool { self.effects().contains(&effect) }

    pub(crate) const fn is_use(self) -> bool { matches!(self, Self::Uses | Self::Calls | Self::References) }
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

    fn field(view: View<'_>, program: &Address, Field { output, supplier, .. }: Field<'_>) -> Option<Self> {
        let (relation, producer) = match supplier {
            Supplier::Connection { app, key, request } => view.origin(app, key).is_some().then(|| (Relation::Uses, source(app, key, request)))?,
            Supplier::Machine(address) => view.environment.map(|_| (Relation::Uses, address.clone()))?,
            Supplier::Container(address) if program.kind() == Kind::Daemon && view.environment.is_none() => (Relation::Uses, address.clone()),
            Supplier::Process(address) | Supplier::Container(address) if output.field != Property::PublicUrl => (Relation::Calls, address.clone()),
            Supplier::Process(address) | Supplier::Container(address) | Supplier::Route(address) => (Relation::References, address.clone()),
            Supplier::Granted(_) => return None,
        };
        (*program != producer).then(|| Self::new(program.clone(), relation, producer))
    }
}

pub(crate) struct LinkIndex<'link>(BTreeMap<&'link Address, Vec<&'link Link>>);

impl<'link> LinkIndex<'link> {
    pub(crate) fn of(&self, address: &Address) -> impl Iterator<Item = &'link Link> { self.0.get(address).into_iter().flatten().copied() }
}

// --- [CONSUMERS]

#[derive(Debug)]
pub struct Consumers<'link>(BTreeMap<&'link Address, BTreeMap<&'link Address, Relation>>);

impl<'link> FromIterator<(&'link Address, Relation, &'link Address)> for Consumers<'link> {
    fn from_iter<T: IntoIterator<Item = (&'link Address, Relation, &'link Address)>>(uses: T) -> Self {
        let strongest = uses.into_iter().map(|(object, relation, consumer)| ((object, consumer), relation)).into_grouping_map().min();
        Self(grouped(strongest.into_iter().map(|((object, consumer), relation)| (object, [(consumer, relation)]))))
    }
}

impl<'link> Consumers<'link> {
    pub fn of(&self, object: &Address) -> impl Iterator<Item = (&'link Address, Relation)> { self.0.get(object).into_iter().flatten().map(|(&consumer, &relation)| (consumer, relation)) }

    #[must_use]
    pub fn reached(&self, objects: impl IntoIterator<Item = &'link Address>) -> BTreeSet<&'link Address> { reachable(objects, |_, object| self.of(object).map(|(consumer, _)| consumer).collect()) }
}

// --- [DEPENDENCIES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependencies {
    pub(crate) roots: BTreeSet<Address>,
    pub(crate) links: BTreeSet<Link>,
    pub(crate) commands: BTreeSet<Link>,
    pub(crate) retained: BTreeSet<Address>,
    readers: BTreeSet<(Address, Address)>,
}

impl Dependencies {
    pub(crate) fn new<M, P>(view: View<'_>, resources: &Resources<M, P>) -> Self {
        let Resources { instances, volumes, .. } = resources;

        // --- [PROGRAMS]

        let programs = view.programs();
        let processes = programs.iter().filter_map(|program| if let ProgramKind::Process(app, ..) = program.kind { Some((app, program)) } else { None });
        let services = programs.iter().filter(|program| matches!(program.kind, ProgramKind::Container(_) | ProgramKind::Daemon(_)));
        let running = || programs.iter().filter(|program| program.is_run());
        let run = processes.map(|(app, program)| Link::new(&app.id, Relation::Runs, program.address.clone()));
        let mounted = running().flat_map(|program| program.mounts().map(|(_, volume)| Link::new(program.address.clone(), Relation::Needs, volume)));
        let requested = view.apps().flat_map(|app| {
            app.resources.iter().filter(|(key, _)| view.origin(app, key).is_some()).map(|(key, request)| {
                let to = source(app, key, request);
                let relation = match (request, request.queue_role()) {
                    (Request::Process(_), _) | (_, Some(Role::Sender)) if to.kind() != Kind::Database => Relation::Uses,
                    _ => Relation::Needs,
                };
                Link::new(&app.id, relation, to)
            })
        });
        let fields = running().flat_map(|program| program.fields().filter_map(|field| Link::field(view, &program.address, field)));
        let ordered = view.waits().into_iter().map(|(program, earlier)| Link::new(program, Relation::Follows, earlier));
        let commands = programs.iter().filter(|program| matches!(program.kind, ProgramKind::Command(_)));
        let commands = commands.flat_map(|program| program.fields().filter_map(|field| Link::field(view, &program.address, field)));

        // --- [SERVERS]

        let served = instances.iter().flat_map(|instance| {
            instance.shares.iter().flat_map(|share| {
                let messages = share.kind.messages().filter_map(|message| Link::message(&share.owner, message));
                messages.chain([Link::new(share.owner.clone(), Relation::Needs, instance.address())])
            })
        });
        let data = instances.iter().filter_map(|instance| Some(Link::new(instance.address(), Relation::Needs, instance.volume.as_ref()?)));
        let fronted = instances.iter().filter(|instance| interface(instance.category).routing == Routing::Proxied);
        let proxies = instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy);
        let routed = fronted.cartesian_product(proxies).map(|(instance, proxy)| Link::new(instance.address(), Relation::Configures, proxy.address()));
        let readers = instances.iter().filter(|instance| instance.shares.iter().any(Share::is_read)).flat_map(|instance| {
            let owners = instance.shares.iter().filter(|share| !share.is_read()).map(|share| (share.object(), share)).collect::<HashMap<_, _>>();
            instance.shares.iter().filter(|share| share.is_read()).filter_map(move |reader| Some((owners.get(reader.object())?.owner.clone(), reader.owner.clone())))
        });

        // --- [ROOTS]

        let standing = |instance: &Instance<P>| (instance.declared.is_some() || instance.shares.is_empty() && instance.category != ServiceKind::ReverseProxy).then(|| instance.address());
        let stored = instances.iter().filter(|instance| instance.volume.is_some() || interface(instance.category).keeps_data).flat_map(|instance| {
            let shares = instance.shares.iter().flat_map(|share| share.kind.messages().map(|message| &message.name).chain([&share.owner]));
            shares.cloned().chain(standing(instance))
        });
        let servers = instances.iter().filter_map(standing);
        let volumes = volumes.iter().map(|volume| Address::from(&volume.id));
        Self {
            roots: view.apps().map(|app| Address::from(&app.id)).chain(services.map(|program| program.address.clone())).chain(servers).chain(volumes.clone()).collect(),
            links: run.chain(mounted).chain(requested).chain(fields).chain(ordered).chain(served).chain(data).chain(routed).collect(),
            commands: commands.collect(),
            retained: stored.chain(volumes).collect(),
            readers: readers.collect(),
        }
    }

    // --- [ADDRESSES]

    #[must_use]
    pub const fn links(&self) -> &BTreeSet<Link> { &self.links }

    pub(crate) fn indexed(&self, end: fn(&Link) -> &Address) -> LinkIndex<'_> { LinkIndex(grouped(self.links.iter().map(|link| (end(link), [link])))) }

    fn addresses(&self) -> impl Iterator<Item = &Address> { self.links.iter().flat_map(|link| [&link.from, &link.to]).chain(&self.roots) }

    pub fn declared(&self) -> impl Iterator<Item = &Address> { self.links.iter().filter(|link| link.relation != Relation::RunsOn).flat_map(|link| [&link.from, &link.to]).chain(&self.roots) }

    #[must_use]
    pub fn declares(&self, address: &Address) -> bool { self.declared().any(|declared| declared == address) }

    pub(crate) fn within(&self, includes: impl Fn(&Address) -> bool) -> Self {
        let joins = |link: &&Link| includes(&link.from) && includes(&link.to);
        Self {
            roots: self.roots.iter().filter(|root| includes(root)).cloned().collect(),
            links: self.links.iter().filter(joins).cloned().collect(),
            commands: self.commands.iter().filter(joins).cloned().collect(),
            retained: self.retained.iter().filter(|address| includes(address)).cloned().collect(),
            readers: self.readers.iter().filter(|(owner, reader)| includes(owner) && includes(reader)).cloned().collect(),
        }
    }

    // --- [PRODUCERS]

    pub fn connections(&self) -> impl Iterator<Item = (&Address, &Address)> {
        let connected = self.links.iter().filter(|link| link.relation.has(Effect::Connects) && link.to.kind() != Kind::Machine);
        connected.filter(|link| matches!(link.from.kind(), Kind::App | Kind::Process | Kind::Container | Kind::Daemon)).map(|link| (&link.from, &link.to))
    }

    fn of_program(&self, program: &Address) -> impl Iterator<Item = &Link> {
        let app = program.parent().filter(|_| program.kind() == Kind::Process);
        let own = self.links.iter().filter(move |link| link.from == *program || Some(&link.from) == app.as_ref());
        own.chain(self.commands.iter().filter(move |link| link.from == *program)).filter(move |link| link.to != *program)
    }

    pub fn awaited(&self, program: &Address) -> impl Iterator<Item = &Address> {
        let is_call = |link: &Link| link.from.kind() == Kind::App && link.to.kind() == Kind::Process;
        self.of_program(program).filter(move |link| link.relation.has(Effect::Waits) && !is_call(link)).map(|link| &link.to)
    }

    pub fn references(&self, program: &Address) -> impl Iterator<Item = &Address> {
        self.of_program(program).filter(|link| matches!(link.relation, Relation::Calls | Relation::References)).map(|link| &link.to)
    }

    #[must_use]
    pub fn command_resources(&self, app: &App) -> BTreeSet<&Address> {
        let (owner, links) = (Address::from(&app.id), self.indexed(|link| &link.from));
        let read = self.commands.iter().filter(|link| link.from == owner).chain(links.of(&owner)).filter(|link| link.relation.has(Effect::Brings));
        reachable(read.map(|link| &link.to).collect_vec(), |_, address| match address.kind() {
            Kind::Process => Vec::new(),
            _ => links.of(address).filter(|link| link.relation.has(Effect::Brings)).map(|link| &link.to).collect(),
        })
    }

    // --- [CONSUMERS]

    pub fn readers(&self) -> impl Iterator<Item = (&Address, &Address)> { self.readers.iter().map(|(owner, reader)| (owner, reader)) }

    #[must_use]
    pub fn consumers<'link>(&'link self, recorded: impl IntoIterator<Item = (&'link Address, Relation, &'link Address)>) -> Consumers<'link> {
        let declared = self.links.iter().filter(|link| link.relation.has(Effect::Notifies)).map(|link| (&link.to, link.relation, &link.from));
        let processes = self.links.iter().filter(|link| link.relation == Relation::Runs).flat_map(|link| [(&link.to, link.relation, &link.from), (&link.from, link.relation, &link.to)]);
        let readers = self.readers().map(|(owner, reader)| (owner, Relation::Uses, reader));
        declared.chain(processes).chain(readers).chain(recorded).collect()
    }

    // --- [EVIDENCE]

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

    // --- [ORDER]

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
