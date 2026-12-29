use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use zirbana::names::{Key, Label, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Adoption, Id, Kind, Origin, Segment};
use zirbana::resource::connection::Property;
use zirbana::resource::queue::{Queue, Receive, Received, Role};
use zirbana::resource::stream::Stream;
use zirbana::values::ProgramValue;
use zirbana::{app::App, app::source::Source, environment::Environment, errors::grouped, hosting::ServiceKind};
use zirbana::{resource::Request, resource::bucket::Bucket, resource::postgres::Postgres};

use super::{BucketPolicy, DeliveryMode, DirectSender, MessageBinding, NativeNames, Share, ShareKind};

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
    fn deliveries<'needs>(&'needs self, publishing: &BTreeMap<&Address, Vec<&'needs Self>>, native: &NativeNames) -> Option<BTreeMap<&'needs Address, DeliveryMode>> {
        let (home, retention, partition, size) = match self.request {
            Request::Stream(Stream { retention, entries_per_partition, size, .. }) => Some((&self.owner, *retention, *entries_per_partition, *size)),
            Request::Queue(Queue { name: None, retention, .. }) | Request::Receive(Receive { queue: Received { retention, .. }, .. }) =>
                Some((self.database.as_ref().unwrap_or(&self.owner), *retention, None, None)),
            _ => None,
        }?;
        let (outboxes, senders): (Vec<_>, _) = publishing.get(&self.address).into_iter().flatten().partition_map(|sender| match &sender.database {
            Some(outbox) => Either::Left((outbox, DeliveryMode::Forwarded(self.app.id.clone()))),
            None => {
                let role = native.resource(&sender.owner, ServiceKind::from(sender.request).server());
                Either::Right((sender.owner.clone(), DirectSender { role, replicas: sender.replicas }))
            }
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

pub(crate) fn owned(app: &App, key: &Key, request: &Request) -> Address {
    request.queue_role().map_or_else(|| request.address(&app.id, key), |_| Address::from(&app.id).child(Segment::Queue(Label::from(key))))
}

pub(super) fn requested(document: &Document, environment: Option<&Environment>, native: &NativeNames, copies: impl Fn(&Name, &Name) -> usize) -> Vec<RequestedShare> {
    let apps = document.apps.iter().filter(|app| environment.is_none_or(|named| named.runs(&app.id)));
    let projected = |(app, key, _): (Option<&Id<{ Kind::App }>>, &Key, Property)| {
        let app = document.app(app?.name())?;
        let (key, request) = app.resources.get_key_value(key)?;
        let login = request.queue_role().and_then(|_| app.publishing_database(key)).unwrap_or(key);
        Some((app.id.name(), login))
    };
    let callers = apps.clone().filter(|app| !matches!(app.source, Source::Files(_))).flat_map(|app| {
        let copies = &copies;
        app.processes().flat_map(move |(name, process)| {
            let using = app.environment(Some(process)).flat_map(|(_, value)| value.connections()).filter_map(projected);
            let own = app.resources.keys().map(move |key| (app.id.name(), key));
            let serial = process.run.is_task() && !process.run.is_deferred();
            let count = (serial.then_some(app.id.name()), copies(app.id.name(), name));
            own.chain(using).unique().map(move |login| (login, [count]))
        })
    });
    let (containers, daemons) = environment.map_or((&document.local.containers, &document.local.daemons), |named| (&named.containers, &named.daemons));
    let containers = containers.iter().flat_map(|container| container.env.values().flat_map(ProgramValue::connections).filter_map(projected).unique());
    let daemons = daemons.iter().flat_map(|daemon| daemon.env.values().flat_map(ProgramValue::connections).filter_map(projected).unique());
    let demand = grouped::<_, _, Vec<_>>(callers.chain(containers.chain(daemons).map(|login| (login, [(None, 1)]))));
    let needs = apps.flat_map(|app| {
        let stated = environment.and_then(|named| named.overrides.iter().find(|row| row.app == app.id));
        let demand = &demand;
        app.resources.iter().map(move |(key, request)| {
            let clients = demand.get(&(app.id.name(), key)).into_iter().flatten();
            let tasks = clients.clone().filter_map(|(task, _)| *task).unique().count();
            let replicas = tasks + clients.filter_map(|(task, count)| task.is_none().then_some(*count)).sum::<usize>();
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
        need.deliveries(&publishing, native).into_iter().flatten().map(move |(database, delivery)| (database, [bound(delivery)]))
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
