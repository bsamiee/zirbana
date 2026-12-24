use std::collections::BTreeSet;

use itertools::Itertools;
use serde::{Serialize, Serializer};
use zirbana::app::App;
use zirbana::daemon::OUTBOX_RELAY;
use zirbana::hosting::ServiceKind;
use zirbana::names::{Domain, Name};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, Owner, ProcessReference};
use zirbana::resource::{Request, queue};
use zirbana::route::Visibility;

use crate::catalog::{Routing, interface};
use crate::placement::{AddressedRoute, Hosts, Placement};
use crate::resources::Resources;
use crate::scheduling::Workload;
use crate::services::{DeliveryMode, Instance, ServicePlacement, requested_owner};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ADDRESSES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display, derive_more::From)]
pub enum Address {
    App(Id<{ Kind::App }>),
    Workload(Workload),
    Resource(Owner),
    #[display("{visibility} route {host}{path}")]
    #[from(ignore)]
    Route {
        visibility: Visibility,
        host: Domain,
        path: String,
    },
    Machine(Id<{ Kind::Machine }>),
}

impl From<ProcessReference> for Address {
    fn from(value: ProcessReference) -> Self { Workload::Process(value).into() }
}

impl From<&Name> for Address {
    fn from(value: &Name) -> Self { Workload::Instance(value.clone()).into() }
}

impl From<&AddressedRoute> for Address {
    fn from(AddressedRoute { address, route }: &AddressedRoute) -> Self {
        Self::Route { visibility: route.visibility, host: address.fqdn.clone(), path: route.path.as_ref().map_or_else(|| "/".to_owned(), ToString::to_string) }
    }
}

impl Serialize for Address {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(self) }
}

// --- [LINKS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Relation {
    #[display("declares")]
    Declares,
    #[display("runs once")]
    RunsOnce,
    #[display("requests")]
    Requests,
    #[display("calls")]
    Calls,
    #[display("sends to")]
    SendsTo,
    #[display("publishes to")]
    PublishesTo,
    #[display("forwards to")]
    ForwardsTo,
    #[display("is stored in")]
    StoredIn,
    #[display("is served by")]
    ServedBy,
    #[display("is delivered by")]
    DeliveredBy,
    #[display("is proxied by")]
    ProxiedBy,
    #[display("starts after")]
    StartsAfter,
    #[display("answers at")]
    AnswersAt,
    #[display("enters at")]
    EntersAt,
    #[display("runs on")]
    RunsOn,
    #[display("can run on")]
    CanRunOn,
}

impl Relation {
    pub(crate) const fn holds(self) -> bool { !matches!(self, Self::Calls | Self::SendsTo | Self::PublishesTo | Self::ForwardsTo | Self::StartsAfter) }

    pub(crate) const fn needs(self) -> bool { !matches!(self, Self::Declares | Self::RunsOnce | Self::AnswersAt) }

    pub(crate) const fn consumes(self) -> bool { matches!(self, Self::Requests | Self::Calls | Self::SendsTo | Self::PublishesTo | Self::StoredIn | Self::ServedBy | Self::ProxiedBy) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[display("{from} {relation} {to}")]
pub struct Link {
    pub from: Address,
    pub relation: Relation,
    pub to: Address,
}

impl Link {
    fn new(from: impl Into<Address>, relation: Relation, to: impl Into<Address>) -> Self { Self { from: from.into(), relation, to: to.into() } }

    fn hosted<On: Hosts>(from: impl Into<Address>, on: &On) -> impl Iterator<Item = Self> {
        let from = from.into();
        on.machines().map(move |machine| Self::new(from.clone(), On::RELATION, machine.clone()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependencies {
    links: BTreeSet<Link>,
    retained: BTreeSet<Address>,
}

impl Dependencies {
    fn new<On: Hosts, P: ServicePlacement + Hosts>(document: &Document, resources: &Resources<On, P>, runs: impl Iterator<Item = Link>) -> Self {
        let runs = runs.collect::<BTreeSet<_>>();
        let running = runs.iter().filter(|link| !link.relation.needs()).map(|link| &link.from).collect::<BTreeSet<_>>();
        let requests = document.apps.iter().filter(|app| running.contains(&Address::App(app.id.clone()))).flat_map(requests);
        let containers = resources.containers.iter().flat_map(|container| Link::hosted(Workload::Container(container.id.clone()), &container.on));
        let daemons = resources.daemons.iter().flat_map(|daemon| {
            let after = daemon.after.iter().map(|prior| Link::new(Workload::Daemon(daemon.id.clone()), Relation::StartsAfter, Workload::Daemon(prior.clone())));
            Link::hosted(Workload::Daemon(daemon.id.clone()), &daemon.on).chain(after)
        });
        let services = resources.instances.iter().flat_map(|instance| services(&resources.instances, instance));
        let declared = resources.instances.iter().filter(|instance| instance.declared().is_some()).map(|instance| instance.name().into());
        let stored = resources.instances.iter().filter(|instance| instance.category != ServiceKind::Cache).flat_map(|instance| &instance.shares);
        let stored = stored.flat_map(|share| share.kind.messages().map(|message| &message.name).chain([&share.owner])).map(|owner| owner.clone().into());
        let retained = declared.chain(stored).collect();
        Self { links: requests.chain(containers).chain(daemons).chain(services).chain(runs.iter().cloned()).collect(), retained }
    }

    #[must_use]
    pub const fn links(&self) -> &BTreeSet<Link> { &self.links }

    #[must_use]
    pub fn retains(&self, address: &Address) -> bool { self.retained.contains(address) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Resources {
    #[must_use]
    pub fn dependencies(&self, document: &Document) -> Dependencies {
        let runs = document.apps.iter().flat_map(|app| {
            app.processes().map(|(name, process)| {
                let relation = if process.once.is_task() { Relation::RunsOnce } else { Relation::Declares };
                Link::new(app.id.clone(), relation, ProcessReference { app: app.id.clone(), process: name.clone() })
            })
        });
        Dependencies::new(document, self, runs)
    }
}

impl<Machines: Hosts, Processes: Hosts> Placement<Machines, Processes> {
    #[must_use]
    pub fn dependencies(&self, document: &Document) -> Dependencies {
        let runs = self.processes.iter().flat_map(|run| {
            let relation = if run.once.is_task() { Relation::RunsOnce } else { Relation::Declares };
            Link::hosted(run.process.clone(), &run.on).chain([Link::new(run.process.app.clone(), relation, run.process.clone())])
        });
        let routes = self.routes.iter().filter_map(|routed| {
            let (workload, route) = (Workload::routed(&routed.route.target)?, Address::from(routed));
            let ingress = self.ingress.as_ref().map(|machine| Link::new(route.clone(), Relation::EntersAt, machine.clone()));
            Some(ingress.into_iter().chain([Link::new(workload, Relation::AnswersAt, route)]))
        });
        Dependencies::new(document, &self.resources, runs.chain(routes.flatten()))
    }
}

fn requests(app: &App) -> impl Iterator<Item = Link> {
    app.resources.iter().filter_map(|(key, request)| {
        let sends = || if app.publishing_database(key).is_ok_and(|database| database.is_some()) { Relation::PublishesTo } else { Relation::SendsTo };
        let relation = match (request, request.queue_role()) {
            (Request::Process(called), _) => return (called.app != app.id).then(|| Link::new(app.id.clone(), Relation::Calls, called.clone())),
            (_, Some(queue::Role::Sender)) => sends(),
            _ => Relation::Requests,
        };
        Some(Link::new(app.id.clone(), relation, requested_owner(app, key, request)))
    })
}

fn services<P: ServicePlacement + Hosts>(instances: &[Instance<P>], instance: &Instance<P>) -> Vec<Link> {
    let server = Address::from(instance.name());
    let fronted = matches!(interface(instance.category).routing, Routing::Proxied);
    let proxies = instances.iter().filter(|proxy| fronted && proxy.category == ServiceKind::ReverseProxy && proxy.placed.shares_host(&instance.placed));
    let shares = instance.shares.iter().flat_map(|share| {
        let stored = Address::from(share.owner.clone());
        let messages = share.kind.messages().filter(|message| message.name != share.owner).map(|message| match message.delivery {
            DeliveryMode::Stored { .. } => Link::new(message.name.clone(), Relation::StoredIn, stored.clone()),
            DeliveryMode::Forwarded(_) => Link::new(server.clone(), Relation::ForwardsTo, message.name.clone()),
        });
        let relay = Id::parse_name(OUTBOX_RELAY).ok().filter(|_| share.kind.messages().next().is_some()).map(Workload::Daemon);
        let delivered =
            relay.into_iter().flat_map(|relay| Link::hosted(relay.clone(), &instance.placed).flat_map(move |on| [Link::new(share.owner.clone(), Relation::DeliveredBy, relay.clone()), on]));
        messages.chain(delivered).chain([Link::new(stored.clone(), Relation::ServedBy, server.clone())]).collect_vec()
    });
    shares.chain(proxies.map(|proxy| Link::new(server.clone(), Relation::ProxiedBy, proxy.name()))).chain(Link::hosted(server.clone(), &instance.placed)).collect()
}
