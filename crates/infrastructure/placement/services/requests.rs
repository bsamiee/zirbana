use core::{convert::identity, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use zirbana::View;
use zirbana::names::Name;
use zirbana::program::{Program, ProgramKind};
use zirbana::reference::{Address, Origin};
use zirbana::resource::connection::Connection;
use zirbana::resource::queue::{Queue, Receive, Received};
use zirbana::resource::stream::Stream;
use zirbana::{app::App, app::process::AppProcess, app::source::Source, errors::grouped, hosting::ServiceKind};
use zirbana::{resource::Request, resource::bucket::Bucket, resource::postgres::Limits, resource::postgres::Postgres};

use super::{BucketPolicy, DatabaseShare, Delivery, DirectSender, MessageBinding, NativeNames, Share, ShareKind};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct RequestedShare {
    pub(super) category: ServiceKind,
    pub(super) address: Address,
    pub(super) apps: Vec<Address>,
    pub(super) share: Share,
}

struct ResolvedRequest<'app> {
    resource: Connection<'app>,
    origin: Origin,
    replicas: usize,
}

impl ResolvedRequest<'_> {
    fn messages(&self, senders: &[&Self], native: &NativeNames) -> Vec<(Address, [MessageBinding; 1])> {
        let (resource, name, home) = (self.resource, self.resource.address(), self.resource.principal());
        let binding = |delivery| [MessageBinding { name: name.clone(), native_name: native.resource(&name, resource.request.into()), delivery }];
        let (outboxes, direct): (Vec<_>, Vec<_>) = senders.iter().partition_map(|sender| sender.resource.database().map_or(Either::Right(*sender), |database| Either::Left(database.address())));
        let direct = || {
            let senders = direct.into_iter().map(|sender| {
                let owner = sender.resource.owner();
                let role = native.resource(&owner, ServiceKind::from(sender.resource.request).server());
                (owner, DirectSender { role, replicas: sender.replicas })
            });
            senders.collect()
        };
        let Some(delivery) = delivery(resource.request, direct) else { return Vec::new() };
        let forwarded = outboxes.into_iter().filter(|outbox| *outbox != home).map(|outbox| (outbox, binding(Delivery::Forwarded(resource.app.id.clone()))));
        iter::chain([(home.clone(), binding(delivery))], forwarded).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn requested(view: &View<'_>, native: &NativeNames, copies: impl Fn(&Name, &Name) -> usize) -> Vec<RequestedShare> {
    let programs = view.programs();
    let clients = grouped::<_, _, Vec<_>>(programs.iter().flat_map(|program| clients(program, &copies)));
    let requests = view.apps().flat_map(App::connections).filter_map(|resource| {
        let clients = clients.get(&resource.principal()).into_iter().flatten().copied();
        let (tasks, copies): (Vec<_>, Vec<usize>) = clients.partition_map(identity);
        let replicas = tasks.into_iter().unique().count() + copies.into_iter().sum::<usize>();
        Some(ResolvedRequest { resource, origin: view.origin(resource)?, replicas })
    });
    let requests = requests.collect_vec();
    let senders = grouped::<_, _, Vec<_>>(requests.iter().filter(|request| publishes(request.resource)).map(|request| (request.resource.address(), [request])));
    let messages = requests.iter().flat_map(|request| request.messages(senders.get(&request.resource.address()).map_or_default(Vec::as_slice), native));
    let mut messages = grouped::<_, _, BTreeSet<_>>(messages);
    let shares = grouped::<_, _, Vec<_>>(requests.iter().map(|request| ((ServiceKind::from(request.resource.request), request.resource.owner()), [request])));
    let shares = shares.into_iter().filter_map(|((category, owner), requests)| {
        let (resource, replicas) = requests.first().map(|request| (request.resource, request.replicas))?;
        let origin = requests.iter().map(|request| &request.origin).find(|origin| **origin != Origin::Create).cloned().unwrap_or_default();
        let kind = share_kind(resource, &origin, messages.remove(&owner))?;
        let native_name = match &origin {
            Origin::Adopt { id, .. } => id.clone(),
            Origin::Existing(id) => native.reader(&owner, category.server(), id),
            Origin::Create => native.resource(&owner, category.server()),
        };
        let apps = requests.iter().map(|request| Address::from(&request.resource.app.id)).collect();
        Some(RequestedShare { category, address: resource.address(), apps, share: Share { owner, native_name, origin, kind, replicas } })
    });
    shares.collect()
}

fn clients<'document>(program: &Program<'document>, copies: impl Fn(&Name, &Name) -> usize) -> impl Iterator<Item = (Address, [Either<&'document Name, usize>; 1])> {
    let (client, requested) = match program.kind {
        ProgramKind::Process(AppProcess { app: App { source: Source::Files(_), .. }, .. }) | ProgramKind::Command(_) | ProgramKind::Build(_) => (None, None),
        ProgramKind::Process(AppProcess { app, process, .. }) if process.run.is_preparation() => (Some(Either::Left(app.id.name())), Some(app)),
        ProgramKind::Process(AppProcess { app, name, .. }) => (Some(Either::Right(copies(app.id.name(), name))), Some(app)),
        ProgramKind::Container(_) | ProgramKind::Daemon(_) => (Some(Either::Right(1)), None),
    };
    let logins = requested.into_iter().flat_map(App::connections).chain(program.connections()).map(Connection::principal).unique().collect_vec();
    client.into_iter().cartesian_product(logins).map(|(client, login)| (login, [client]))
}

fn publishes(resource: Connection<'_>) -> bool { resource.sends() || matches!(resource.request, Request::Stream(_)) && resource.database().is_some() }

fn delivery(request: &Request, senders: impl FnOnce() -> BTreeMap<Address, DirectSender>) -> Option<Delivery> {
    match request {
        Request::Stream(Stream { keep, entries_per_partition, size, .. }) => Some(Delivery::Stream { retention: *keep, partition: *entries_per_partition, size: *size }),
        Request::Queue(Queue { name: None, keep, .. }) | Request::Receive(Receive { queue: Received { keep, .. }, .. }) => Some(Delivery::Queue { retention: *keep, senders: senders() }),
        Request::Queue(_) | Request::Postgres(_) | Request::Bucket(_) | Request::Cache(_) | Request::Kv(_) | Request::Identity(_) | Request::Process(_) => None,
    }
}

fn share_kind(Connection { app, request, .. }: Connection<'_>, origin: &Origin, messages: Option<BTreeSet<MessageBinding>>) -> Option<ShareKind> {
    let database = |messages, ordered| Some(ShareKind::Database(DatabaseShare { messages, ..ordered }));
    match request {
        Request::Postgres(Postgres { limits, max_staleness, .. }) if matches!(origin, Origin::Existing(_)) =>
            database(messages.unwrap_or_default(), DatabaseShare { max_staleness: *max_staleness, limits: Limits { reserved_connections: limits.reserved_connections, .. }, .. }),
        Request::Postgres(postgres) => database(messages.unwrap_or_default(), DatabaseShare::ordered(app, postgres)),
        Request::Stream(_) | Request::Queue(_) | Request::Receive(_) => database(messages?, DatabaseShare { .. }),
        Request::Bucket(Bucket { public, expire, lock, origins, .. }) => Some(ShareKind::Bucket(BucketPolicy { public: *public, expire: *expire, lock: *lock, origins: origins.clone() })),
        Request::Cache(_) | Request::Kv(_) => Some(ShareKind::Prefix),
        Request::Identity(identity) => Some(ShareKind::Identity(identity.clone())),
        Request::Process(_) => None,
    }
}
