use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use zirbana::names::{Key, Name};
use zirbana::overrides::Binding;
use zirbana::program::ProgramKind;
use zirbana::reference::{Address, Adoption, Kind, Origin, Segment};
use zirbana::resource::queue::{Queue, Receive, Received, Role};
use zirbana::resource::stream::Stream;
use zirbana::values::{Field, Supplier, View};
use zirbana::{app::App, app::source::Source, errors::Refusal, errors::grouped, hosting::ServiceKind};
use zirbana::{resource::Request, resource::bucket::Bucket, resource::postgres::Limits, resource::postgres::Postgres};

use super::{BucketPolicy, DeliveryMode, DirectSender, MessageBinding, NativeNames, Share, ShareKind};

// --- [TYPES] ---------------------------------------------------------------------------

struct ResourceRequest<'app> {
    app: &'app App,
    request: &'app Request,
    address: Address,
    owner: Address,
    database: Option<Address>,
    origin: Origin,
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

    fn share_kind(&self, origin: &Origin, messages: Option<BTreeSet<MessageBinding>>) -> Option<ShareKind> {
        let database = |postgres: &Postgres, held: BTreeSet<MessageBinding>| {
            let (streams, queues) = held.into_iter().partition(|message| message.name.kind() == Kind::Stream);
            let (extensions, settings) = (postgres.extensions.clone(), postgres.settings.clone());
            ShareKind::Database { extensions, settings, structure: self.app.structure(postgres), limits: postgres.limits, queues, streams }
        };
        match self.request {
            Request::Postgres(postgres) if matches!(origin, Origin::Existing(_)) => {
                let limits = Limits { temp_file_percent: None, ..postgres.limits };
                Some(database(&Postgres { limits, .. }, messages.unwrap_or_default()))
            }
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
    request.queue_role().map_or_else(|| request.address(&app.id, key), |_| Address::from(&app.id).child(Segment::Queue(key.into())))
}

fn login(field: Field<'_>) -> Option<(&Name, &Key)> {
    let Supplier::Connection { app, key, request } = field.supplier else { return None };
    Some((app.id.name(), request.queue_role().and_then(|_| app.publishing_database(key)).unwrap_or(key)))
}

pub(crate) fn unresolved(view: View<'_>) -> impl Iterator<Item = Refusal> {
    let bound = view.apps().flat_map(move |app| app.resources.keys().filter_map(move |key| view.binding(app, key)));
    let unconnected = bound.filter(|(_, binding)| matches!(binding, Binding::Granted(contract) if contract.address.kind() != Kind::Database));
    unconnected.map(|(at, _)| at.key("granted").refuse("names an object of another backend that is no database, and no deployment can connect to one yet"))
}

pub(super) fn requested(view: View<'_>, native: &NativeNames, copies: impl Fn(&Name, &Name) -> usize) -> Vec<RequestedShare> {
    let programs = view.programs();
    let callers = programs.iter().flat_map(|program| {
        let using = program.fields().filter_map(login);
        match program.kind {
            ProgramKind::Process(app, name, process) if !matches!(app.source, Source::Files(_)) => {
                let serial = process.run.is_task() && !process.run.is_deferred();
                let count = (serial.then_some(app.id.name()), copies(app.id.name(), name));
                app.resources.keys().map(|key| (app.id.name(), key)).chain(using).unique().map(|login| (login, [count])).collect_vec()
            }
            ProgramKind::Container(_) | ProgramKind::Daemon(_) => using.unique().map(|login| (login, [(None, 1)])).collect(),
            ProgramKind::Process(..) | ProgramKind::Command(_) | ProgramKind::Build(_) => Vec::new(),
        }
    });
    let demand = grouped::<_, _, Vec<_>>(callers);
    let needs = view.apps().flat_map(|app| {
        let demand = &demand;
        app.resources.iter().filter_map(move |(key, request)| {
            let origin = view.origin(app, key)?;
            let clients = demand.get(&(app.id.name(), key)).into_iter().flatten();
            let tasks = clients.clone().filter_map(|(task, _)| *task).unique().count();
            let replicas = tasks + clients.filter_map(|(task, count)| task.is_none().then_some(*count)).sum::<usize>();
            let database = app.publishing_database(key).and_then(|database| app.address(database));
            Some(ResourceRequest { app, request, address: request.address(&app.id, key), owner: owned(app, key, request), database, origin, replicas })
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
        let origin = requests.iter().map(|need| &need.origin).find(|origin| **origin != Origin::Create).cloned().unwrap_or_default();
        let kind = first.share_kind(&origin, messages.remove(owner))?;
        let native_name = match &origin {
            Origin::Adopt(Adoption { id, .. }) => id.clone(),
            Origin::Create | Origin::Existing(_) => native.resource(owner, category.server()),
        };
        let share = Share { owner: owner.clone(), kind, native_name, origin, replicas: requests.iter().map(|need| need.replicas).sum() };
        Some(RequestedShare { kind: category, address: first.address.clone(), apps: requests.iter().map(|need| Address::from(&need.app.id)).collect(), share })
    });
    shares.collect()
}
