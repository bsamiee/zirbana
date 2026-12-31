use core::{convert::identity, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use zirbana::names::{Key, Name};
use zirbana::program::{Program, ProgramKind};
use zirbana::reference::{Address, Origin, Segment};
use zirbana::resource::queue::{Queue, Receive, Received, Role};
use zirbana::resource::stream::Stream;
use zirbana::values::View;
use zirbana::{app::App, app::source::Source, errors::grouped, hosting::ResourceKind, hosting::ServiceKind};
use zirbana::{resource::Request, resource::bucket::Bucket, resource::postgres::Limits, resource::postgres::Postgres};

use super::{BucketPolicy, Delivery, DirectSender, MessageBinding, NativeNames, Share, ShareKind};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct ResourceRequest<'app> {
    pub(crate) app: &'app App,
    pub(crate) key: &'app Key,
    pub(crate) request: &'app Request,
}

impl<'app> ResourceRequest<'app> {
    pub(crate) fn all(app: &'app App) -> impl Iterator<Item = Self> { app.resources.iter().map(move |(key, request)| Self { app, key, request }) }

    pub(crate) fn address(self) -> Address { self.request.address(&self.app.id, self.key) }

    pub(crate) fn message(self) -> Option<Address> { matches!(ServiceKind::from(self.request), ServiceKind::Queue | ServiceKind::Resource(ResourceKind::Stream)).then(|| self.address()) }

    pub(crate) fn sends(self) -> bool { self.request.queue_role() == Some(Role::Sender) }

    pub(crate) fn source(self) -> Address { self.database().filter(|_| self.sends()).unwrap_or_else(|| self.address()) }

    pub(crate) fn principal(self) -> Address { self.database().filter(|_| self.request.queue_role().is_some()).unwrap_or_else(|| self.owner()) }

    fn owner(self) -> Address {
        let queue = || Address::from(&self.app.id).child(Segment::Queue(self.key.into()));
        self.request.queue_role().map_or_else(|| self.address(), |_| queue())
    }

    fn database(self) -> Option<Address> { self.app.address(self.app.publishing_database(self.key)?) }

    fn publishes(self) -> bool { self.sends() || matches!(self.request, Request::Stream(_)) && self.database().is_some() }

    fn delivery(self, senders: impl FnOnce() -> BTreeMap<Address, DirectSender>) -> Option<Delivery> {
        match self.request {
            Request::Stream(Stream { keep, entries_per_partition, size, .. }) => Some(Delivery::Stream { retention: *keep, partition: *entries_per_partition, size: *size }),
            Request::Queue(Queue { name: None, keep, .. }) | Request::Receive(Receive { queue: Received { keep, .. }, .. }) => Some(Delivery::Queue { retention: *keep, senders: senders() }),
            Request::Queue(_) | Request::Postgres(_) | Request::Bucket(_) | Request::Cache(_) | Request::Kv(_) | Request::Identity(_) | Request::Process(_) => None,
        }
    }

    fn share_kind(self, origin: &Origin, messages: Option<BTreeSet<MessageBinding>>) -> Option<ShareKind> {
        let database = |postgres: &Postgres, limits: Limits, messages| ShareKind::Database {
            extensions: postgres.extensions.clone(),
            settings: postgres.settings.clone(),
            structure: self.app.structure(postgres),
            limits,
            messages,
        };
        match self.request {
            Request::Postgres(Postgres { limits, .. }) if matches!(origin, Origin::Existing(_)) =>
                Some(database(&Postgres { .. }, Limits { reserved_connections: limits.reserved_connections, .. }, messages.unwrap_or_default())),
            Request::Postgres(postgres) => Some(database(postgres, postgres.limits, messages.unwrap_or_default())),
            Request::Stream(_) | Request::Queue(_) | Request::Receive(_) => Some(database(&Postgres { .. }, Limits { .. }, messages?)),
            Request::Bucket(Bucket { public, expire, lock, origins, .. }) => Some(ShareKind::Bucket(BucketPolicy { public: *public, expire: *expire, lock: *lock, origins: origins.clone() })),
            Request::Cache(_) | Request::Kv(_) => Some(ShareKind::Prefix),
            Request::Identity(identity) => Some(ShareKind::Identity(identity.clone())),
            Request::Process(_) => None,
        }
    }
}

struct ResolvedRequest<'app> {
    resource: ResourceRequest<'app>,
    origin: Origin,
    replicas: usize,
}

impl ResolvedRequest<'_> {
    fn messages(&self, senders: &[&Self], native: &NativeNames) -> Vec<(Address, [MessageBinding; 1])> {
        let (resource, name, home) = (self.resource, self.resource.address(), self.resource.principal());
        let binding = |delivery| [MessageBinding { name: name.clone(), native_name: native.resource(&name, resource.request.into()), delivery }];
        let (outboxes, direct): (Vec<_>, Vec<_>) = senders.iter().partition_map(|sender| sender.resource.database().map_or(Either::Right(*sender), Either::Left));
        let direct = || {
            let senders = direct.into_iter().map(|sender| {
                let owner = sender.resource.owner();
                let role = native.resource(&owner, ServiceKind::from(sender.resource.request).server());
                (owner, DirectSender { role, replicas: sender.replicas })
            });
            senders.collect()
        };
        let Some(delivery) = resource.delivery(direct) else { return Vec::new() };
        let forwarded = outboxes.into_iter().filter(|outbox| *outbox != home).map(|outbox| (outbox, binding(Delivery::Forwarded(resource.app.id.clone()))));
        iter::chain([(home.clone(), binding(delivery))], forwarded).collect()
    }
}

pub(super) struct RequestedShare {
    pub(super) category: ServiceKind,
    pub(super) address: Address,
    pub(super) apps: Vec<Address>,
    pub(super) share: Share,
}

impl RequestedShare {
    fn new(category: ServiceKind, owner: Address, requests: &[&ResolvedRequest<'_>], messages: Option<BTreeSet<MessageBinding>>, native: &NativeNames) -> Option<Self> {
        let first = requests.first()?;
        let origin = requests.iter().map(|request| &request.origin).find(|origin| **origin != Origin::Create).cloned().unwrap_or_default();
        let kind = first.resource.share_kind(&origin, messages)?;
        let native_name = match &origin {
            Origin::Adopt { id, .. } => id.clone(),
            Origin::Existing(id) => native.reader(&owner, category.server(), id),
            Origin::Create => native.resource(&owner, category.server()),
        };
        let share = Share { owner, native_name, origin, kind, replicas: first.replicas };
        Some(Self { category, address: first.resource.address(), apps: requests.iter().map(|request| Address::from(&request.resource.app.id)).collect(), share })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn clients<'document>(program: &Program<'document>, copies: impl Fn(&Name, &Name) -> usize) -> impl Iterator<Item = (Address, [Either<&'document Name, usize>; 1])> {
    let (client, requested) = match program.kind {
        ProgramKind::Process(App { source: Source::Files(_), .. }, ..) | ProgramKind::Command(_) | ProgramKind::Build(_) => (None, None),
        ProgramKind::Process(app, _, process) if process.run.is_task() && !process.run.is_deferred() => (Some(Either::Left(app.id.name())), Some(app)),
        ProgramKind::Process(app, name, _) => (Some(Either::Right(copies(app.id.name(), name))), Some(app)),
        ProgramKind::Container(_) | ProgramKind::Daemon(_) => (Some(Either::Right(1)), None),
    };
    let read = program.connections().filter_map(|(app, key)| Some(ResourceRequest { app, key, request: app.resources.get(key)? }));
    let logins = requested.into_iter().flat_map(ResourceRequest::all).chain(read).map(ResourceRequest::principal).unique().collect_vec();
    client.into_iter().cartesian_product(logins).map(|(client, login)| (login, [client]))
}

pub(super) fn requested(view: View<'_>, native: &NativeNames, copies: impl Fn(&Name, &Name) -> usize) -> Vec<RequestedShare> {
    let programs = view.programs();
    let clients = grouped::<_, _, Vec<_>>(programs.iter().flat_map(|program| clients(program, &copies)));
    let requests = view.apps().flat_map(ResourceRequest::all).filter_map(|resource| {
        let clients = clients.get(&resource.principal()).into_iter().flatten().copied();
        let (tasks, copies): (Vec<_>, Vec<usize>) = clients.partition_map(identity);
        let replicas = tasks.into_iter().unique().count() + copies.into_iter().sum::<usize>();
        Some(ResolvedRequest { resource, origin: view.origin(resource.app, resource.key)?, replicas })
    });
    let requests = requests.collect_vec();
    let senders = grouped::<_, _, Vec<_>>(requests.iter().filter(|request| request.resource.publishes()).map(|request| (request.resource.address(), [request])));
    let messages = requests.iter().flat_map(|request| request.messages(senders.get(&request.resource.address()).map_or_default(Vec::as_slice), native));
    let mut messages = grouped::<_, _, BTreeSet<_>>(messages);
    let shares = grouped::<_, _, Vec<_>>(requests.iter().map(|request| ((ServiceKind::from(request.resource.request), request.resource.owner()), [request])));
    shares
        .into_iter()
        .filter_map(|((category, owner), requests)| {
            let messages = messages.remove(&owner);
            RequestedShare::new(category, owner, &requests, messages, native)
        })
        .collect()
}
