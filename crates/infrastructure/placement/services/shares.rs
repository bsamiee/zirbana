use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana::app::process::Once;
use zirbana::app::source::Source;
use zirbana::app::{App, check_sharing};
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::ServiceKind;
use zirbana::names::{Key, Name};
use zirbana::quantities::{Days, Duration, Size};
use zirbana::reference::{Id, Kind, Owner};
use zirbana::resource::bucket::Bucket;
use zirbana::resource::identity::Identity;
use zirbana::resource::postgres::{Extension, InvalidSettings, Limits, Postgres, Setting, Structure};
use zirbana::resource::queue::{Named, Queue, Receive};
use zirbana::resource::{Request, shared};

use crate::catalog::interface;
use crate::postgres::{Installation, MAX_IDENTIFIER_LENGTH};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Share {
    #[serde_as(as = "DisplayFromStr")]
    pub owner: Owner,
    #[serde(flatten)]
    pub kind: ShareKind,
    #[serde(rename = "name")]
    pub native_name: String,
    pub replicas: usize,
}

impl Share {
    pub(crate) fn installation(&self) -> Result<Installation, InvalidSettings> {
        match &self.kind {
            ShareKind::Database { extensions, .. } => Installation::requested([(self.native_name.as_str(), extensions)]),
            _ => Ok(Installation::default()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ShareKind {
    Database {
        extensions: BTreeSet<Extension>,
        settings: BTreeMap<String, Setting> = BTreeMap::new(),
        structure: Option<Structure>,
        limits: Limits = Limits { .. },
        queues: BTreeSet<MessageBinding> = BTreeSet::new(),
        streams: BTreeSet<MessageBinding> = BTreeSet::new(),
    },
    Bucket(BucketPolicy),
    Prefix,
    Identity(Identity),
}

impl ShareKind {
    pub fn messages(&self) -> impl Iterator<Item = &MessageBinding> {
        match self {
            Self::Database { queues, streams, .. } => Some(queues.iter().chain(streams)),
            Self::Bucket(_) | Self::Prefix | Self::Identity(_) => None,
        }
        .into_iter()
        .flatten()
    }

    fn received_queues(&self) -> impl Iterator<Item = (&Owner, &BTreeMap<Owner, usize>)> {
        let queues = match self {
            Self::Database { queues, .. } => Some(queues),
            Self::Bucket(_) | Self::Prefix | Self::Identity(_) => None,
        };
        queues.into_iter().flatten().filter_map(|work| match &work.delivery {
            DeliveryMode::Stored { retention: _, partition: _, size: _, senders } => Some((&work.name, senders)),
            DeliveryMode::Forwarded(_) => None,
        })
    }
}

impl fmt::Display for ShareKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database { extensions, settings, structure, limits: Limits { reserved_connections, temp_file_percent }, queues, streams } => {
                if !extensions.is_empty() {
                    let releases =
                        extensions.iter().format_with(", ", |extension, write| write(&extension.version().into_iter().fold(extension.name().to_owned(), |name, version| format!("{name} {version}"))));
                    writeln!(f, "    extensions {releases}")?;
                }
                settings.iter().try_for_each(|(name, value)| writeln!(f, "    PostgreSQL {name} = {value}"))?;
                write!(f, "    direct connections reserved {reserved_connections}")?;
                temp_file_percent.iter().try_for_each(|percent| write!(f, ", temporary files up to {percent}% of the free disk"))?;
                writeln!(f)?;
                structure.iter().try_for_each(|structure| {
                    write!(f, "    structure at {}", structure.folder.display())?;
                    if !structure.allow.is_empty() {
                        write!(f, ", permits {}", structure.allow.iter().format(", "))?;
                    }
                    writeln!(f)
                })?;
                queues.iter().try_for_each(|queue| writeln!(f, "    queue {queue}"))?;
                streams.iter().try_for_each(|stream| writeln!(f, "    stream {stream}"))
            }
            Self::Bucket(BucketPolicy { public, expire, lock }) => {
                write!(f, "    bucket {}, {}", if *public { "public" } else { "private" }, if *lock { "locked" } else { "unlocked" })?;
                expire.iter().try_for_each(|expire| write!(f, ", expires after {expire}"))?;
                writeln!(f)
            }
            Self::Prefix | Self::Identity(_) => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct BucketPolicy {
    pub public: bool,
    pub expire: Option<Days>,
    pub lock: bool,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[display("{name} {delivery}")]
pub struct MessageBinding {
    #[serde_as(as = "DisplayFromStr")]
    pub name: Owner,
    #[serde(flatten)]
    pub delivery: DeliveryMode,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryMode {
    #[display("stays here for {retention}, senders [{}]", senders.keys().format(", "))]
    Stored {
        retention: Duration,
        partition: Option<NonZero<u32>>,
        size: Option<Size>,
        #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
        senders: BTreeMap<Owner, usize>,
    },
    #[display("lives with {}", _0.name())]
    Forwarded(Id<{ Kind::App }>),
}

#[derive(Clone, Copy)]
struct Need<'app> {
    app: &'app App,
    key: &'app Key,
    request: &'app Request,
    replicas: usize,
}

impl Need<'_> {
    fn owner(&self) -> Owner { Owner::App { app: self.app.id.clone(), key: self.key.clone() } }
}

struct Posting<'app> {
    need: Need<'app>,
    database: Option<Owner>,
    kept: Option<(Duration, Option<NonZero<u32>>, Option<Size>)>,
}

pub(super) struct RequestedShare<'app> {
    pub(super) kind: ServiceKind,
    pub(super) share: Share,
    pub(super) consumers: Vec<&'app Id<{ Kind::App }>>,
}

impl RequestedShare<'_> {
    pub(super) fn standalone_queue(&self) -> Option<&Name> {
        (self.kind == ServiceKind::Queue).then_some(())?;
        self.share.kind.received_queues().find_map(|(queue, _)| match queue {
            Owner::Backend { name } => Some(name),
            Owner::App { .. } => None,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn resource_name(owner: &Owner, category: ServiceKind) -> String {
    let native_name = match owner {
        Owner::App { app, key } => {
            let separator = interface(category).dot;
            let suffix = key.as_ref().replace('_', &separator.to_string()).to_ascii_lowercase();
            format!("{}{separator}{suffix}", app.name())
        }
        Owner::Backend { name } => name.to_string(),
    };
    match (category, native_name.strip_prefix("pg_")) {
        (ServiceKind::RelationalDatabase | ServiceKind::Stream, Some(name)) => format!("_pg{name}"),
        _ => native_name,
    }
}

pub(crate) fn connection_copies<'run>(runs: impl IntoIterator<Item = (&'run Once, usize)>) -> usize {
    let (continuous, tasks) = runs.into_iter().fold((0_usize, false), |(continuous, tasks), (once, copies)| match once {
        Once::Continuous => (continuous.saturating_add(copies), tasks),
        Once::Release | Once::Seed { .. } => (continuous, tasks || copies > 0),
    });
    continuous.saturating_add(usize::from(tasks))
}

pub(crate) fn requested_owner(app: &App, key: &Key, request: &Request) -> Owner {
    shared(request).map_or_else(|| Owner::App { app: app.id.clone(), key: key.clone() }, |name| Owner::Backend { name: name.clone() })
}

pub(super) fn requested<'app>(apps: impl IntoIterator<Item = &'app App>, within: &Subject, weight: impl Fn(&App) -> usize) -> (Vec<RequestedShare<'app>>, Vec<Refusal>) {
    let apps = apps.into_iter().collect_vec();
    let needs = apps.iter().flat_map(|&app| {
        let replicas = if matches!(app.source, Source::Files(_)) { 0 } else { weight(app) };
        app.resources.iter().map(move |(key, request)| Need { app, key, request, replicas })
    });
    let postings = needs.clone().filter_map(|need @ Need { app, key, request, .. }| {
        let kept = match request {
            Request::Stream(stream) => Some((stream.retention, stream.partition, stream.size)),
            Request::Queue(Queue::Private { retention, .. }) | Request::Receive(Receive { queue: Named { retention, .. }, .. }) => Some((*retention, None, None)),
            Request::Queue(Queue::Named { .. }) => None,
            Request::Postgres(_) | Request::Bucket(_) | Request::Cache | Request::Kv | Request::Identity(_) | Request::Process(_) => return None,
        };
        let database = app.publishing_database(key).map(|selected| selected.map(|database| Owner::App { app: app.id.clone(), key: database.clone() }));
        Some(database.map(|database| (requested_owner(app, key, request), [Posting { need, database, kept }])))
    });
    let (postings, unpublished): (Vec<_>, Vec<_>) = postings.partition_result();
    let messages = grouped::<_, _, Vec<_>>(postings).into_iter().filter_map(|(name, postings)| {
        let (receiver, (retention, partition, size)) = postings.iter().find_map(|posting| Some((posting, posting.kept?)))?;
        let (need, stream) = (receiver.need, matches!(receiver.need.request, Request::Stream(_)));
        let home = receiver.database.clone().filter(|_| !stream).unwrap_or_else(|| need.owner());
        let senders = postings.iter().filter(|posting| posting.database.is_none() && posting.kept.is_none()).map(|posting| (posting.need.owner(), posting.need.replicas)).collect();
        let outboxes =
            postings.iter().filter(|posting| posting.kept.is_none() || stream).filter_map(|posting| posting.database.clone()).filter(|outbox| *outbox != home).unique_by(ToString::to_string);
        let outboxes = outboxes.map(|outbox| (outbox, DeliveryMode::Forwarded(need.app.id.clone()))).collect_vec();
        let deliveries = iter::once((home, DeliveryMode::Stored { retention, partition, size, senders })).chain(outboxes);
        Some(deliveries.map(|(database, delivery)| (database, [(need, MessageBinding { name: name.clone(), delivery })])).collect_vec())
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
            Request::Bucket(Bucket { name: _, public, expire, lock }) => ShareKind::Bucket(BucketPolicy { public: *public, expire: *expire, lock: *lock }),
            Request::Cache | Request::Kv => ShareKind::Prefix,
            Request::Identity(identity) => ShareKind::Identity(identity.clone()),
            Request::Postgres(_) | Request::Queue(_) | Request::Receive(_) | Request::Stream(_) | Request::Process(_) => return None,
        };
        Some(((ServiceKind::from(request), requested_owner(app, key, request)), [(kind, replicas, &app.id)]))
    });
    let direct = grouped::<_, _, Vec<_>>(direct).into_iter().filter_map(|((category, owner), requests)| {
        let (replicas, consumers): (Vec<_>, Vec<_>) = requests.iter().map(|(_, replicas, app)| (*replicas, *app)).unzip();
        Some((category, owner, requests.into_iter().next()?.0, replicas.into_iter().fold(0, usize::saturating_add), consumers))
    });
    let shares = direct.chain(databases).map(|(kind, owner, share, replicas, consumers)| {
        let native_name = resource_name(&owner, kind.server());
        RequestedShare { kind, share: Share { owner, kind: share, native_name, replicas }, consumers }
    });
    let shares = shares.sorted_by(|left, right| (left.kind, &left.share.owner).cmp(&(right.kind, &right.share.owner))).collect_vec();
    let long = shares.iter().flat_map(|RequestedShare { kind: category, share: Share { owner, kind, native_name, .. }, .. }| {
        let refuse = |named: &Owner, limit| Site::from(Subject::Owner(named.clone())).refuse(format!("its name at the server passes {limit} characters"));
        let share = interface(category.server()).limit.filter(|&limit| native_name.len() > limit).map(|limit| refuse(owner, limit));
        let senders = kind.received_queues().flat_map(|(_, senders)| senders.keys()).filter(|sender| resource_name(sender, ServiceKind::RelationalDatabase).len() > MAX_IDENTIFIER_LENGTH);
        share.into_iter().chain(senders.map(|sender| refuse(sender, MAX_IDENTIFIER_LENGTH))).collect_vec()
    });
    let refused = check_sharing(apps.iter().copied(), within).into_iter().chain(unpublished).chain(long).collect();
    (shares, refused)
}
