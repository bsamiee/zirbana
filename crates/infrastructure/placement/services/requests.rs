use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use zirbana::app::process::Trigger;
use zirbana::app::source::Source;
use zirbana::app::{App, check_sharing};
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::ServiceKind;
use zirbana::names::{Key, Label};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::resource::Request;
use zirbana::resource::bucket::Bucket;
use zirbana::resource::postgres::Postgres;
use zirbana::resource::queue::{Queue, Receive, Role};
use zirbana::resource::stream::Stream;
use zirbana_postgres::server::MAX_IDENTIFIER_LENGTH;

use super::{BucketPolicy, DeliveryMode, MessageBinding, NativeNames, Share, ShareKind, sender_role};
use crate::catalog::interface;

// --- [TYPES] ---------------------------------------------------------------------------

struct Need<'app> {
    app: &'app App,
    request: &'app Request,
    address: Address,
    owner: Address,
    database: Option<Address>,
    replicas: usize,
}

impl Need<'_> {
    fn deliveries(&self, sending: &BTreeMap<&Address, Vec<&Self>>) -> Option<BTreeMap<Address, DeliveryMode>> {
        let Self { app, request, address, owner, database, .. } = self;
        let (home, outboxes, stored) = match request {
            Request::Stream(Stream { retention, partition, size, .. }) =>
                Some((owner, database.iter().collect_vec(), DeliveryMode::Stored { retention: *retention, partition: *partition, size: *size, senders: BTreeMap::new() })),
            Request::Queue(Queue { name: None, retention, .. }) | Request::Receive(Receive { queue: Queue { retention, .. }, .. }) => {
                let (outboxes, senders) = sending.get(address).into_iter().flatten().partition_map(|sender| match &sender.database {
                    Some(outbox) => Either::Left(outbox),
                    None => Either::Right((sender.owner.clone(), sender.replicas)),
                });
                Some((database.as_ref().unwrap_or(owner), outboxes, DeliveryMode::Stored { retention: *retention, partition: None, size: None, senders }))
            }
            Request::Queue(_) | Request::Postgres(_) | Request::Bucket(_) | Request::Cache(_) | Request::Kv(_) | Request::Identity(_) | Request::Process(_) => None,
        }?;
        let forwarded = outboxes.into_iter().map(|outbox| (outbox.clone(), DeliveryMode::Forwarded(app.id.clone())));
        Some(forwarded.chain([(home.clone(), stored)]).collect())
    }

    fn holding(&self, messages: Option<BTreeSet<MessageBinding>>) -> Option<ShareKind> {
        let database = |postgres: &Postgres, held: BTreeSet<MessageBinding>| {
            let (streams, queues) = held.into_iter().partition(|message| message.name.kind() == Kind::Stream);
            let (extensions, settings) = (postgres.extensions.clone(), postgres.settings.clone());
            ShareKind::Database { extensions, settings, structure: self.app.structure(postgres), limits: postgres.limits, queues, streams }
        };
        match (self.request, messages) {
            (Request::Postgres(postgres), messages) => Some(database(postgres, messages.unwrap_or_default())),
            (Request::Stream(_) | Request::Queue(_) | Request::Receive(_), messages) => messages.map(|messages| database(&Postgres { .. }, messages)),
            (Request::Bucket(Bucket { public, expire, lock, .. }), _) => Some(ShareKind::Bucket(BucketPolicy { public: *public, expire: *expire, lock: *lock })),
            (Request::Cache(_) | Request::Kv(_), _) => Some(ShareKind::Prefix),
            (Request::Identity(identity), _) => Some(ShareKind::Identity(identity.clone())),
            (Request::Process(_), _) => None,
        }
    }
}

pub(super) struct RequestedShare<'app> {
    pub(super) kind: ServiceKind,
    pub(super) share: Share,
    pub(super) consumers: Vec<&'app Id<{ Kind::App }>>,
}

impl RequestedShare<'_> {
    pub(super) fn standalone_queue(&self) -> Option<&Address> { self.share.kind.messages().map(|message| &message.name).find(|name| self.kind == ServiceKind::Queue && name.parent().is_none()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn connection_copies<'run>(runs: impl IntoIterator<Item = (&'run Trigger, usize)>) -> usize {
    let (tasks, continuous) = runs.into_iter().partition::<Vec<_>, _>(|(trigger, _)| trigger.is_task());
    continuous.into_iter().map(|(_, copies)| copies).sum::<usize>() + usize::from(tasks.iter().any(|(_, copies)| *copies > 0))
}

pub(crate) fn owned(app: &App, key: &Key, request: &Request) -> Address {
    request.queue_role().map_or_else(|| request.address(&app.id, key), |_| Address::from(&app.id).child(Segment::Queue(Label::from(key))))
}

pub(super) fn requested<'app>(
    apps: impl IntoIterator<Item = &'app App>,
    within: &Subject,
    native: &NativeNames,
    origins: &BTreeMap<Address, Origin>,
    weight: impl Fn(&App) -> usize,
) -> (Vec<RequestedShare<'app>>, Vec<Refusal>) {
    let apps = apps.into_iter().collect_vec();
    let needs = apps.iter().flat_map(|&app| {
        let replicas = if matches!(app.source, Source::Files(_)) { 0 } else { weight(app) };
        app.resources.iter().map(move |(key, request)| {
            let database = app.publishing_database(key)?.and_then(|database| app.address(database));
            Ok::<_, Refusal>(Need { app, request, address: request.address(&app.id, key), owner: owned(app, key, request), database, replicas })
        })
    });
    let (needs, unpublished): (Vec<_>, Vec<_>) = needs.partition_result();
    let sending = grouped::<_, _, Vec<_>>(needs.iter().filter(|need| need.request.queue_role() == Some(Role::Sender)).map(|need| (&need.address, [need])));
    let messages = needs.iter().flat_map(|need| {
        let bound = move |delivery| MessageBinding { name: need.address.clone(), native_name: native.resource(&need.address, need.request.into()), delivery };
        need.deliveries(&sending).into_iter().flatten().map(move |(database, delivery)| (database, [bound(delivery)]))
    });
    let mut messages = grouped::<_, _, BTreeSet<_>>(messages);
    let held = needs.iter().filter_map(|need| {
        let kind = need.holding(messages.remove(&need.owner))?;
        Some(((ServiceKind::from(need.request), need.owner.clone()), [(kind, need.replicas, &need.app.id)]))
    });
    let shares = grouped::<_, _, (Vec<ShareKind>, Vec<usize>, Vec<&Id<{ Kind::App }>>)>(held).into_iter().filter_map(|((kind, owner), (held, replicas, consumers))| {
        let origin = origins.get(&owner).cloned().unwrap_or_default();
        let native_name = match &origin {
            Origin::Adopt(id) => id.clone(),
            Origin::Create | Origin::Existing(_) => native.resource(&owner, kind.server()),
        };
        let share = Share { owner, kind: held.into_iter().next()?, native_name, origin, replicas: replicas.into_iter().sum() };
        Some(RequestedShare { kind, share, consumers })
    });
    let shares = shares.collect_vec();
    let unfit = shares.iter().flat_map(|RequestedShare { kind, share, .. }| {
        let object = match &share.kind {
            ShareKind::Bucket(_) => share.object(),
            ShareKind::Database { .. } | ShareKind::Prefix | ShareKind::Identity(_) => share.native_name.as_str(),
        };
        let senders = share.kind.received_queues().flat_map(|(_, senders)| senders.keys()).map(|sender| (sender, sender_role(sender), 1..=MAX_IDENTIFIER_LENGTH));
        let named = iter::once((&share.owner, object.to_owned(), interface(kind.server()).lengths)).chain(senders);
        let misnamed = named.filter(|(_, name, lengths)| !lengths.contains(&name.len())).map(|(owner, name, lengths)| {
            let reason = format!("its name at the server, `{name}`, has {} bytes, where {} to {} fit", name.len(), lengths.start(), lengths.end());
            Site::from(owner.clone()).refuse(reason)
        });
        let posted = share.kind.messages().next().filter(|_| share.is_read());
        let posted = posted.map(|_| Site::from(share.owner.clone()).refuse("queues and streams need tables of their own, and `existing` never changes a database. `adopt` takes it over"));
        misnamed.chain(posted)
    });
    let refused = check_sharing(apps.iter().copied(), within).into_iter().chain(unpublished).chain(unfit).collect();
    (shares, refused)
}
