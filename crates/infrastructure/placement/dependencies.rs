use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::Itertools;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::filesystem::Server;
use zirbana::hosting::ServiceKind;
use zirbana::program::{Program, ProgramKind};
use zirbana::reference::{Address, Kind};
use zirbana::resource::{Request, connection::Property};
use zirbana::values::{Field, Supplier, View};
use zirbana::volume::Volume;

use crate::candidates::Stage;
use crate::catalog::interface;
use crate::inventory::Evidence;
use crate::links::Effect;
use crate::resources::Resources;
use crate::services::{Delivery, Instance, MessageBinding, ResourceRequest};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LINKS]

impl Link {
    pub(crate) fn message(owner: &Address, message: &MessageBinding) -> Option<Self> {
        (message.name != *owner).then(|| match message.delivery {
            Delivery::Queue { .. } | Delivery::Stream { .. } => Self::new(message.name.clone(), Relation::Needs, owner.clone()),
            Delivery::Forwarded(_) => Self::new(owner.clone(), Relation::Uses, message.name.clone()),
        })
    }

    fn field(view: View<'_>, program: &Address, Field { output, supplier, .. }: Field<'_>) -> Option<Self> {
        let (relation, producer) = match supplier {
            Supplier::Connection { app, key, request } => view.origin(app, key).is_some().then(|| (Relation::Uses, ResourceRequest { app, key, request }.source()))?,
            Supplier::Machine(address) => view.environment.map(|_| (Relation::Uses, address.clone()))?,
            Supplier::Container(address) if program.kind() == Kind::Daemon && view.environment.is_none() => (Relation::Uses, address.clone()),
            Supplier::Process(address) | Supplier::Container(address) if output.field != Property::PublicUrl => (Relation::Calls, address.clone()),
            Supplier::Process(address) | Supplier::Container(address) | Supplier::Route(address) => (Relation::References, address.clone()),
            Supplier::Granted(_) => return None,
        };
        (*program != producer).then(|| Self::new(program.clone(), relation, producer))
    }

    fn program<'program>(view: View<'program>, program: &'program Program<'_>) -> impl Iterator<Item = Self> {
        let app = if let ProgramKind::Process(app, ..) = program.kind { Some(app) } else { None };
        let run = app.map(|app| Self::new(&app.id, Relation::Runs, program.address.clone()));
        let mounted = program.mounts().map(|(_, volume)| Self::new(program.address.clone(), Relation::Needs, volume));
        run.into_iter().chain(mounted).chain(program.fields().filter_map(move |field| Self::field(view, &program.address, field)))
    }

    fn requests(view: View<'_>, app: &App) -> impl Iterator<Item = Self> {
        ResourceRequest::all(app).filter(move |requested| view.origin(app, requested.key).is_some()).map(move |requested| {
            let to = requested.source();
            let is_borrowed = requested.sends() || matches!(requested.request, Request::Process(_));
            Self::new(&app.id, if is_borrowed && to.kind() != Kind::Database { Relation::Uses } else { Relation::Needs }, to)
        })
    }

    fn servers<H>(instances: &[Instance<H>]) -> impl Iterator<Item = Self> {
        let shares = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
        let served = shares.flat_map(|(instance, share)| {
            let messages = share.kind.messages().filter_map(|message| Self::message(&share.owner, message));
            messages.chain([Self::new(share.owner.clone(), Relation::Needs, instance.address())])
        });
        let mounted = instances.iter().filter_map(|instance| Some(Self::new(instance.address(), Relation::Needs, instance.volume.as_ref()?)));
        let proxied = instances.iter().filter(|instance| interface(instance.category).is_proxied);
        let proxies = instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy);
        served.chain(mounted).chain(proxied.cartesian_product(proxies).map(|(instance, proxy)| Self::new(instance.address(), Relation::Configures, proxy.address())))
    }

    fn storage<M>(volumes: &[Volume<M>], environment: Option<&Environment>) -> impl Iterator<Item = Self> {
        let held = volumes.iter().filter_map(|volume| Some(Self::new(&volume.id, Relation::Uses, volume.shared_filesystem()?)));
        let filesystems = environment.into_iter().flat_map(|environment| environment.shared_filesystems.iter().map(move |filesystem| (&filesystem.id, environment.filesystem_server(&filesystem.id))));
        held.chain(filesystems.filter_map(|(filesystem, server)| match server? {
            Server::Machine(machine) => Some(Self::new(filesystem, Relation::RunsOn, machine)),
            Server::External(_) | Server::Supplier(_) => None,
        }))
    }
}

pub(crate) struct LinkIndex<'link>(BTreeMap<&'link Address, Vec<&'link Link>>);

impl<'link> LinkIndex<'link> {
    pub(crate) fn of(&self, address: &Address) -> impl Iterator<Item = &'link Link> { self.0.get(address).into_iter().flatten().copied() }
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
    pub(crate) fn new<On: Stage>(view: View<'_>, Resources { instances, volumes, .. }: &Resources<On>) -> Self {
        let programs = view.programs();
        let (commands, running): (Vec<_>, Vec<_>) =
            programs.iter().filter(|program| !matches!(program.kind, ProgramKind::Build(_))).partition(|program| matches!(program.kind, ProgramKind::Command(_)));
        let services = running.iter().filter(|program| !matches!(program.kind, ProgramKind::Process(..))).map(|program| program.address.clone());
        let ordered = view.waits().into_iter().map(|(program, earlier)| Link::new(program, Relation::Follows, earlier));
        let requested = view.apps().flat_map(|app| Link::requests(view, app));
        let links = requested.chain(running.iter().flat_map(|program| Link::program(view, program))).chain(ordered).chain(Link::servers(instances)).chain(Link::storage(volumes, view.environment));

        let persistent = |instance: &Instance<On::Server>| {
            let is_kept = instance.declared.is_some() || instance.shares.is_empty() && instance.category != ServiceKind::ReverseProxy;
            is_kept.then(|| instance.address())
        };
        let filesystems = view.environment.map_or_default(|environment| environment.shared_filesystems.as_slice());
        let storage = volumes.iter().map(|volume| Address::from(&volume.id)).chain(filesystems.iter().map(|filesystem| Address::from(&filesystem.id)));
        let stored = instances.iter().filter(|instance| instance.volume.is_some() || interface(instance.category).keeps_data).flat_map(|instance| {
            let shares = instance.shares.iter().flat_map(|share| share.kind.messages().map(|message| &message.name).chain([&share.owner]));
            shares.cloned().chain(persistent(instance))
        });
        Self {
            roots: view.apps().map(|app| Address::from(&app.id)).chain(services).chain(instances.iter().filter_map(persistent)).chain(storage.clone()).collect(),
            links: links.collect(),
            commands: commands.iter().flat_map(|program| program.fields().filter_map(|field| Link::field(view, &program.address, field))).collect(),
            retained: stored.chain(storage).collect(),
            readers: instances.iter().flat_map(readers).collect(),
        }
    }

    // --- [ADDRESSES]

    pub const fn links(&self) -> &BTreeSet<Link> { &self.links }

    pub(crate) fn indexed(&self, end: fn(&Link) -> &Address) -> LinkIndex<'_> { LinkIndex(grouped(self.links.iter().map(|link| (end(link), [link])))) }

    fn addresses(&self) -> impl Iterator<Item = &Address> { self.links.iter().flat_map(|link| [&link.from, &link.to]).chain(&self.roots) }

    pub fn declared(&self) -> impl Iterator<Item = &Address> { self.links.iter().filter(|link| link.relation != Relation::RunsOn).flat_map(|link| [&link.from, &link.to]).chain(&self.roots) }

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

    pub(crate) fn runs(&self) -> BTreeMap<&Address, Vec<&Address>> { grouped(self.links.iter().filter(|link| link.relation == Relation::Runs).map(|link| (&link.from, [&link.to]))) }

    pub(crate) fn consumers(&self) -> impl Iterator<Item = (&Address, &Address)> {
        let runs = self.runs();
        self.connections().flat_map(move |(program, resource)| runs.get(program).cloned().unwrap_or_else(|| vec![program]).into_iter().map(move |program| (program, resource)))
    }

    pub fn calls(&self) -> impl Iterator<Item = (&Address, &Address)> {
        self.consumers().filter(|(caller, called)| called.kind() == Kind::Process && caller != called).map(|(caller, called)| (called, caller))
    }

    pub fn callers(&self, called: &Address) -> BTreeSet<&Address> { self.calls().filter(|(process, _)| *process == called).map(|(_, caller)| caller).collect() }

    pub fn called_by(&self, caller: &Address) -> BTreeSet<&Address> { self.calls().filter(|(_, program)| *program == caller).map(|(called, _)| called).collect() }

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

    pub fn command_resources(&self, app: &App) -> BTreeSet<&Address> {
        let (owner, links) = (Address::from(&app.id), self.indexed(|link| &link.from));
        let read = self.commands.iter().filter(|link| link.from == owner).chain(links.of(&owner)).filter(|link| link.relation.has(Effect::Brings));
        reachable(read.map(|link| &link.to).collect_vec(), |_, address| match address.kind() {
            Kind::Process => Vec::new(),
            _ => links.of(address).filter(|link| link.relation.has(Effect::Brings)).map(|link| &link.to).collect(),
        })
    }

    pub fn readers(&self) -> impl Iterator<Item = (&Address, &Address)> { self.readers.iter().map(|(owner, reader)| (owner, reader)) }

    // --- [EVIDENCE]

    pub(crate) fn present(&self, evidence: &Evidence) -> BTreeSet<&Address> {
        let links = self.indexed(|link| &link.from);
        let runs = |address| links.of(address).any(|link| link.relation == Relation::Runs && evidence.lists(&link.to));
        let listed = self.addresses().filter(|&address| evidence.lists(address) || runs(address));
        reachable(listed, |_, address| links.of(address).filter(|link| link.relation == Relation::Needs && !matches!(link.to.kind(), Kind::Instance | Kind::Volume)).map(|link| &link.to).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn readers<H>(instance: &Instance<H>) -> Vec<(Address, Address)> {
    let (readers, owners): (Vec<_>, Vec<_>) = instance.shares.iter().partition(|share| share.is_read());
    let owners = owners.into_iter().map(|share| (share.object(), &share.owner)).collect::<HashMap<_, _>>();
    readers.into_iter().filter_map(|reader| Some(((*owners.get(reader.object())?).clone(), reader.owner.clone()))).collect()
}

pub(crate) fn reachable<Fact: Copy + Ord>(from: impl IntoIterator<Item = Fact>, next: impl Fn(&BTreeSet<Fact>, Fact) -> Vec<Fact>) -> BTreeSet<Fact> {
    let from = from.into_iter().collect::<BTreeSet<_>>();
    let steps = iter::successors(Some((from.clone(), from)), |(reached, latest)| {
        let found = latest.iter().flat_map(|&fact| next(reached, fact)).filter(|fact| !reached.contains(fact)).collect::<BTreeSet<_>>();
        (!found.is_empty()).then(|| (reached | &found, found))
    });
    steps.last().map_or_default(|(reached, _)| reached)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::links::{Link, Relation};
