use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use zirbana::app::process::Trigger;
use zirbana::app::source::Source;
use zirbana::app::{App, check_sharing};
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::ServiceKind;
use zirbana::names::{Key, Label};
use zirbana::quantities::{Duration, Size};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::resource::Request;
use zirbana::resource::bucket::Bucket;
use zirbana::resource::postgres::Postgres;
use zirbana::resource::queue::Receive;

use super::{BucketPolicy, DeliveryMode, MessageBinding, NativeNames, Share, ShareKind, sender_role};
use crate::catalog::interface;
use crate::postgres::MAX_IDENTIFIER_LENGTH;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Need<'app> {
    app: &'app App,
    key: &'app Key,
    request: &'app Request,
    replicas: usize,
}

impl Need<'_> {
    fn owner(&self) -> Address { owned(self.app, self.key, self.request) }
}

struct Posting<'app> {
    need: Need<'app>,
    database: Option<Address>,
    kept: Option<(Duration, Option<NonZero<u32>>, Option<Size>)>,
}

pub(super) struct RequestedShare<'app> {
    pub(super) kind: ServiceKind,
    pub(super) share: Share,
    pub(super) consumers: Vec<&'app Id<{ Kind::App }>>,
}

impl RequestedShare<'_> {
    pub(super) fn standalone_queue(&self) -> Option<&Address> {
        (self.kind == ServiceKind::Queue).then_some(())?;
        self.share.kind.received_queues().map(|(queue, _)| queue).find(|queue| queue.parent().is_none())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn connection_copies<'run>(runs: impl IntoIterator<Item = (&'run Trigger, usize)>) -> usize {
    let (continuous, tasks) = runs.into_iter().fold((0_usize, false), |(continuous, tasks), (trigger, copies)| match trigger {
        Trigger::Continuous => (continuous.saturating_add(copies), tasks),
        Trigger::Release | Trigger::Seed(_) => (continuous, tasks || copies > 0),
    });
    continuous.saturating_add(usize::from(tasks))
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
        app.resources.iter().map(move |(key, request)| Need { app, key, request, replicas })
    });
    let postings = needs.clone().filter_map(|need @ Need { app, key, request, .. }| {
        let kept = match request {
            Request::Stream(stream) => Some((stream.retention, stream.partition, stream.size)),
            Request::Queue(queue) => queue.name.is_none().then_some((queue.retention, None, None)),
            Request::Receive(Receive { queue, .. }) => Some((queue.retention, None, None)),
            Request::Postgres(_) | Request::Bucket(_) | Request::Cache(_) | Request::Kv(_) | Request::Identity(_) | Request::Process(_) => return None,
        };
        let database = app.publishing_database(key).map(|selected| selected.and_then(|database| app.address(database)));
        Some(database.map(|database| (request.address(&app.id, key), [Posting { need, database, kept }])))
    });
    let (postings, unpublished): (Vec<_>, Vec<_>) = postings.partition_result();
    let messages = grouped::<_, _, Vec<_>>(postings).into_iter().filter_map(|(name, postings)| {
        let (receiver, (retention, partition, size)) = postings.iter().find_map(|posting| Some((posting, posting.kept?)))?;
        let (need, stream) = (receiver.need, matches!(receiver.need.request, Request::Stream(_)));
        let home = receiver.database.clone().filter(|_| !stream).unwrap_or_else(|| need.owner());
        let senders = postings.iter().filter(|posting| posting.database.is_none() && posting.kept.is_none()).map(|posting| (posting.need.owner(), posting.need.replicas)).collect();
        let outboxes =
            postings.iter().filter(|posting| posting.kept.is_none() || stream).filter_map(|posting| posting.database.clone()).filter(|outbox| *outbox != home).unique_by(ToString::to_string);
        let native_name = native.resource(&name, ServiceKind::from(need.request));
        let outboxes = outboxes.map(|outbox| (outbox, DeliveryMode::Forwarded(need.app.id.clone()))).collect_vec();
        let deliveries = iter::once((home, DeliveryMode::Stored { retention, partition, size, senders })).chain(outboxes);
        Some(deliveries.map(|(database, delivery)| (database, [(need, MessageBinding { name: name.clone(), native_name: native_name.clone(), delivery })])).collect_vec())
    });
    let mut messages = grouped::<_, _, Vec<_>>(messages.flatten());
    let declared = needs.clone().filter_map(|need| match need.request {
        Request::Postgres(postgres) => Some((need.owner(), need, Some(postgres))),
        _ => None,
    });
    let declared = declared.map(|(owner, need, postgres)| (messages.remove(&owner).unwrap_or_default(), owner, need, postgres)).collect_vec();
    let standalone = messages.into_iter().filter_map(|(owner, attached)| {
        let need = attached.first()?.0;
        Some((attached, owner, need, None))
    });
    let databases = declared.into_iter().chain(standalone).map(|(attached, owner, need, postgres)| {
        let (streams, queues) = attached.into_iter().partition_map(|(receiver, message)| if matches!(receiver.request, Request::Stream(_)) { Either::Left(message) } else { Either::Right(message) });
        let kind = match postgres {
            Some(postgres @ Postgres { extensions, settings, limits, .. }) =>
                ShareKind::Database { extensions: extensions.clone(), settings: settings.clone(), structure: need.app.structure(postgres), limits: *limits, queues, streams },
            None => ShareKind::Database { extensions: BTreeSet::new(), structure: None, queues, streams, .. },
        };
        (ServiceKind::from(need.request), owner, kind, need.replicas, vec![&need.app.id])
    });
    let direct = needs.filter_map(|Need { app, key, request, replicas }| {
        let kind = match request {
            Request::Bucket(Bucket { public, expire, lock, .. }) => ShareKind::Bucket(BucketPolicy { public: *public, expire: *expire, lock: *lock }),
            Request::Cache(_) | Request::Kv(_) => ShareKind::Prefix,
            Request::Identity(identity) => ShareKind::Identity(identity.clone()),
            Request::Postgres(_) | Request::Queue(_) | Request::Receive(_) | Request::Stream(_) | Request::Process(_) => return None,
        };
        Some(((ServiceKind::from(request), request.address(&app.id, key)), [(kind, replicas, &app.id)]))
    });
    let direct = grouped::<_, _, Vec<_>>(direct).into_iter().filter_map(|((category, owner), requests)| {
        let (replicas, consumers): (Vec<_>, Vec<_>) = requests.iter().map(|(_, replicas, app)| (*replicas, *app)).unzip();
        Some((category, owner, requests.into_iter().next()?.0, replicas.into_iter().fold(0, usize::saturating_add), consumers))
    });
    let shares = direct.chain(databases).map(|(kind, owner, share, replicas, consumers)| {
        let origin = origins.get(&owner).cloned().unwrap_or_default();
        let native_name = if let Origin::Adopt(id) = &origin { id.clone() } else { native.resource(&owner, kind.server()) };
        RequestedShare { kind, share: Share { owner, kind: share, native_name, origin, replicas }, consumers }
    });
    let shares = shares.sorted_by(|left, right| (left.kind, &left.share.owner).cmp(&(right.kind, &right.share.owner))).collect_vec();
    let long = shares.iter().flat_map(|RequestedShare { kind: category, share: stated @ Share { owner, kind, native_name, .. }, .. }| {
        let share_reads = stated.is_read() && kind.messages().next().is_some();
        let refuse = |named: &Address, limit| Site::from(named.clone()).refuse(format!("its name at the server passes {limit} characters"));
        let lengths = interface(category.server()).lengths;
        let share = match native_name.len() {
            length if length > *lengths.end() => Some(refuse(owner, *lengths.end())),
            length if length < *lengths.start() => Some(Site::from(owner.clone()).refuse(format!("its name at the server, `{native_name}`, is shorter than {} characters", lengths.start()))),
            _ => None,
        };
        let senders = kind.received_queues().flat_map(|(_, senders)| senders.keys()).filter(|sender| sender_role(sender).len() > MAX_IDENTIFIER_LENGTH);
        let posted = share_reads.then(|| Site::from(owner.clone()).refuse("queues and streams need tables of their own, and `existing` never changes a database. `adopt` takes it over"));
        share.into_iter().chain(posted).chain(senders.map(|sender| refuse(sender, MAX_IDENTIFIER_LENGTH))).collect_vec()
    });
    let refused = check_sharing(apps.iter().copied(), within).into_iter().chain(unpublished).chain(long).collect();
    (shares, refused)
}
