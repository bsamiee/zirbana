use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use zirbana::names::{Key, Label};
use zirbana::reference::{Address, Adoption, Kind, Origin, Segment};
use zirbana::resource::queue::{Queue, Receive, Received, Role};
use zirbana::resource::stream::Stream;
use zirbana::{app::App, app::process::Trigger, app::source::Source, environment::Override, errors::grouped, hosting::ServiceKind};
use zirbana::{resource::Request, resource::bucket::Bucket, resource::postgres::Postgres};

use super::{BucketPolicy, DeliveryMode, MessageBinding, NativeNames, Share, ShareKind};

// --- [TYPES] ---------------------------------------------------------------------------

struct ResourceRequest<'app> {
    app: &'app App,
    request: &'app Request,
    address: Address,
    owner: Address,
    database: Option<Address>,
    origin: Option<&'app Origin>,
    replicas: usize,
}

impl ResourceRequest<'_> {
    fn deliveries<'needs>(&'needs self, publishing: &BTreeMap<&Address, Vec<&'needs Self>>) -> Option<BTreeMap<&'needs Address, DeliveryMode>> {
        let (home, retention, partition, size) = match self.request {
            Request::Stream(Stream { retention, entries_per_partition, size, .. }) => Some((&self.owner, *retention, *entries_per_partition, *size)),
            Request::Queue(Queue { name: None, retention, .. }) | Request::Receive(Receive { queue: Received { retention, .. }, .. }) =>
                Some((self.database.as_ref().unwrap_or(&self.owner), *retention, None, None)),
            _ => None,
        }?;
        let (outboxes, senders): (Vec<_>, _) = publishing.get(&self.address).into_iter().flatten().partition_map(|sender| match &sender.database {
            Some(outbox) => Either::Left((outbox, DeliveryMode::Forwarded(self.app.id.clone()))),
            None => Either::Right((sender.owner.clone(), sender.replicas)),
        });
        Some(outboxes.into_iter().chain([(home, DeliveryMode::Stored { retention, partition, size, senders })]).collect())
    }

    fn share_kind(&self, messages: Option<BTreeSet<MessageBinding>>) -> Option<ShareKind> {
        let database = |postgres: &Postgres, held: BTreeSet<MessageBinding>| {
            let (streams, queues) = held.into_iter().partition(|message| message.name.kind() == Kind::Stream);
            let (extensions, settings) = (postgres.extensions.clone(), postgres.settings.clone());
            ShareKind::Database { extensions, settings, structure: self.app.structure(postgres), limits: postgres.limits, queues, streams }
        };
        match self.request {
            Request::Postgres(postgres) => Some(database(postgres, messages.unwrap_or_default())),
            Request::Stream(_) | Request::Queue(_) | Request::Receive(_) => Some(database(&Postgres { .. }, messages?)),
            Request::Bucket(Bucket { public, expire, lock, origins, .. }) => Some(ShareKind::Bucket(BucketPolicy { public: *public, expire: *expire, lock: *lock, origins: origins.clone() })),
            Request::Cache(_) | Request::Kv(_) => Some(ShareKind::Prefix),
            Request::Identity(identity) => Some(ShareKind::Identity(identity.clone())),
            Request::Process(_) => None,
        }
    }
}

pub(super) struct RequestedShare {
    pub(super) kind: ServiceKind,
    pub(super) address: Address,
    pub(super) apps: Vec<Address>,
    pub(super) share: Share,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn connection_copies<'run>(runs: impl IntoIterator<Item = (&'run Trigger, usize)>) -> usize {
    let (continuous, has_task) = runs.into_iter().fold((0, false), |(continuous, has_task), (trigger, copies)| match trigger {
        Trigger::Continuous => (continuous + copies, has_task),
        Trigger::Release | Trigger::Seed(_) => (continuous, true),
    });
    continuous + usize::from(has_task)
}

pub(crate) fn owned(app: &App, key: &Key, request: &Request) -> Address {
    request.queue_role().map_or_else(|| request.address(&app.id, key), |_| Address::from(&app.id).child(Segment::Queue(Label::from(key))))
}

pub(super) fn requested<'app>(apps: impl IntoIterator<Item = &'app App>, native: &NativeNames, overrides: &'app [Override], weight: impl Fn(&App) -> usize) -> Vec<RequestedShare> {
    let needs = apps.into_iter().flat_map(|app| {
        let replicas = if matches!(app.source, Source::Files(_)) { 0 } else { weight(app) };
        let stated = overrides.iter().find(|row| row.app == app.id);
        app.resources.iter().map(move |(key, request)| {
            let database = app.publishing_database(key).and_then(|database| app.address(database));
            let origin = stated.and_then(|row| row.resources.get(key));
            ResourceRequest { app, request, address: request.address(&app.id, key), owner: owned(app, key, request), database, origin, replicas }
        })
    });
    let needs = needs.collect_vec();
    let publishing = needs.iter().filter(|need| match need.request {
        Request::Stream(_) => need.database.is_some(),
        request => request.queue_role() == Some(Role::Sender),
    });
    let publishing = grouped::<_, _, Vec<_>>(publishing.map(|need| (&need.address, [need])));
    let messages = needs.iter().flat_map(|need| {
        let bound = move |delivery| MessageBinding { name: need.address.clone(), native_name: native.resource(&need.address, need.request.into()), delivery };
        need.deliveries(&publishing).into_iter().flatten().map(move |(database, delivery)| (database, [bound(delivery)]))
    });
    let mut messages = grouped::<_, _, BTreeSet<_>>(messages);
    let held = grouped::<_, _, Vec<_>>(needs.iter().map(|need| ((ServiceKind::from(need.request), &need.owner), [need])));
    let shares = held.into_iter().filter_map(|((category, owner), requests)| {
        let first = requests.first()?;
        let kind = first.share_kind(messages.remove(owner))?;
        let origin = requests.iter().find_map(|need| need.origin).cloned().unwrap_or_default();
        let native_name = match &origin {
            Origin::Adopt(Adoption { id, .. }) => id.clone(),
            Origin::Create | Origin::Existing(_) => native.resource(owner, category.server()),
        };
        let share = Share { owner: owner.clone(), kind, native_name, origin, replicas: requests.iter().map(|need| need.replicas).sum() };
        Some(RequestedShare { kind: category, address: first.address.clone(), apps: requests.iter().map(|need| Address::from(&need.app.id)).collect(), share })
    });
    shares.collect()
}
