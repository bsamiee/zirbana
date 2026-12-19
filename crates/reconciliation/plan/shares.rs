use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use zirbana_document::postgres::{Extension, MAX_IDENTIFIER_LENGTH, Postgres, Setting, Structure};
use zirbana_document::{
    App, By, Category, Days, Duration, Field, Id, Key, Kind, Named, Objects, Owner, Queue, Receive, Refusal, Request, Stream, Subject, folder, grouped, interface, sharing_refusals,
};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Share {
    pub owner: Owner,
    pub kind: ShareKind,
    pub spelling: String,
    pub replicas: usize,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ShareKind {
    Database {
        extensions: BTreeSet<Extension>,
        settings: BTreeMap<String, Setting> = BTreeMap::new(),
        structure: Option<Structure>,
        queues: BTreeSet<Work> = BTreeSet::new(),
        streams: BTreeSet<Work> = BTreeSet::new(),
    },
    Bucket(BucketPolicy),
    Prefix,
    Project,
}

impl ShareKind {
    pub fn work(&self) -> impl Iterator<Item = &Work> {
        match self {
            Self::Database { queues, streams, .. } => Some(queues.iter().chain(streams)),
            Self::Bucket(_) | Self::Prefix | Self::Project => None,
        }
        .into_iter()
        .flatten()
    }

    pub(crate) fn homed(&self) -> impl Iterator<Item = (&Owner, &BTreeMap<Owner, usize>)> {
        let queues = match self {
            Self::Database { queues, .. } => Some(queues),
            Self::Bucket(_) | Self::Prefix | Self::Project => None,
        };
        queues.into_iter().flatten().filter_map(|work| match &work.home {
            Home::Here { retention: _, senders } => Some((&work.name, senders)),
            Home::There(_) => None,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct BucketPolicy {
    pub public: bool,
    pub expire: Option<Days>,
    pub lock: bool,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Work {
    pub name: Owner,
    pub home: Home,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Home {
    Here { retention: Duration, senders: BTreeMap<Owner, usize> },
    There(Id<{ Kind::App }>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn spelled(owner: &Owner, category: Category) -> String {
    let dot = interface(category).dot;
    let spelling = owner.to_string().chars().map(|character| if character == '.' { dot } else { character.to_ascii_lowercase() }).collect::<String>();
    match (category, spelling.strip_prefix("pg_")) {
        (Category::RelationalDatabase | Category::Stream, Some(name)) => format!("_pg{name}"),
        _ => spelling,
    }
}

pub(crate) fn requested<'app>(apps: impl IntoIterator<Item = &'app App>, within: &Subject, weight: impl Fn(&App) -> usize) -> (BTreeSet<(Category, Share)>, Vec<Refusal>) {
    #[derive(Clone, Copy)]
    enum Homing<'need> {
        Own { retention: Duration },
        Received { database: Option<&'need Key>, retention: Duration },
        Sent,
    }
    struct Held<'need> {
        owner: Owner,
        extensions: &'need BTreeSet<Extension>,
        settings: &'need BTreeMap<String, Setting>,
        structure: Option<Structure>,
        replicas: usize,
    }
    struct Entry<'need> {
        owner: Owner,
        name: Owner,
        category: Category,
        homing: Homing<'need>,
        replicas: usize,
    }
    struct Sender<'need> {
        app: &'need Id<{ Kind::App }>,
        owner: Owner,
        replicas: usize,
    }
    struct Homed<'need> {
        own: bool,
        home: Owner,
        receiver: &'need Id<{ Kind::App }>,
        retention: Duration,
        category: Category,
        replicas: usize,
    }
    #[derive(Default)]
    struct Walked<'need> {
        databases: BTreeMap<&'need Id<{ Kind::App }>, Vec<Held<'need>>>,
        entries: BTreeMap<&'need Id<{ Kind::App }>, Vec<Entry<'need>>>,
        sends: BTreeMap<Owner, Vec<Sender<'need>>>,
        direct: BTreeMap<(Category, Owner), (ShareKind, usize)>,
    }
    let share = |category, owner: Owner, kind, replicas| {
        let spelling = spelled(&owner, category);
        (category, Share { owner, kind, spelling, replicas })
    };
    let apps = apps.into_iter().collect::<Vec<_>>();
    let conflicts = sharing_refusals(apps.iter().copied(), within);
    let needs = apps.into_iter().flat_map(|app| app.needs.iter().map(move |(key, request)| (app, key, request)));
    let walked = needs.fold(Walked::default(), |mut walked, (app, key, request)| {
        let (owner, category, replicas) = (Owner::App { app: app.id.clone(), key: key.clone() }, Category::from(request), weight(app));
        let listed = walked.entries.entry(&app.id).or_default();
        match request {
            Request::Postgres(Postgres { extensions, settings, structure: stated }) => {
                let structure = match stated {
                    Some(Structure { folder: written, allow }) if let Some(root) = folder(&app.source) => Some(Structure { folder: root.join(written), allow: allow.clone() }),
                    other => other.clone(),
                };
                walked.databases.entry(&app.id).or_default().push(Held { owner, extensions, settings, structure, replicas });
            }
            Request::Bucket(Objects { name, public, expire, lock }) => {
                let holding = name.as_ref().map_or(owner, |shared| Owner::Backend { name: shared.clone() });
                let policy = BucketPolicy { public: *public, expire: *expire, lock: *lock };
                walked.direct.entry((category, holding)).or_insert((ShareKind::Bucket(policy), 0)).1 += replicas;
            }
            Request::Cache | Request::Kv => walked.direct.entry((category, owner)).or_insert((ShareKind::Prefix, 0)).1 += replicas,
            Request::Identity(_) => walked.direct.entry((category, owner)).or_insert((ShareKind::Project, 0)).1 += replicas,
            Request::Stream(Stream { retention }) => listed.push(Entry { owner: owner.clone(), name: owner, category, homing: Homing::Own { retention: *retention }, replicas }),
            Request::Queue(Queue { name: None, retention, database }) => {
                let homing = Homing::Received { database: database.as_ref(), retention: *retention };
                listed.push(Entry { owner: owner.clone(), name: owner, category, homing, replicas });
            }
            Request::Receive(Receive { queue: Named { name, retention }, database }) => {
                let homing = Homing::Received { database: database.as_ref(), retention: *retention };
                listed.push(Entry { owner, name: Owner::Backend { name: name.clone() }, category, homing, replicas });
            }
            Request::Queue(Queue { name: Some(name), retention: _, database: _ }) => {
                walked.sends.entry(Owner::Backend { name: name.clone() }).or_default().push(Sender { app: &app.id, owner: owner.clone(), replicas });
                listed.push(Entry { owner, name: Owner::Backend { name: name.clone() }, category, homing: Homing::Sent, replicas });
            }
        }
        walked
    });
    let Walked { databases, entries, sends, direct } = walked;
    let homes = entries.iter().flat_map(|(&app, listed)| {
        let held = databases.get(app).map_or_default(Vec::as_slice);
        listed.iter().filter_map(move |entry| {
            let (home, retention) = match (entry.homing, held) {
                (Homing::Sent, _) | (Homing::Received { database: None, retention: _ }, [_, _, ..]) => None,
                (Homing::Own { retention }, _) | (Homing::Received { database: None, retention }, []) => Some((entry.owner.clone(), retention)),
                (Homing::Received { database: None, retention }, [only]) => Some((only.owner.clone(), retention)),
                (Homing::Received { database: Some(key), retention }, _) => Some((Owner::App { app: app.clone(), key: key.clone() }, retention)),
            }?;
            Some((&entry.name, Homed { own: entry.owner == home, home, receiver: app, retention, category: entry.category, replicas: entry.replicas }))
        })
    });
    let homes = &homes.collect::<BTreeMap<_, _>>();
    let (sends, unresolved): (BTreeMap<_, BTreeMap<_, _>>, Vec<_>) = sends.into_iter().partition_map(|(name, senders)| match homes.get(&name) {
        Some(_) => Either::Left((name, senders.into_iter().filter(|sender| !databases.contains_key(sender.app)).map(|sender| (sender.owner, sender.replicas)).collect())),
        None => Either::Right(Refusal::Unhonored { subject: Subject::Owner(name).into(), field: Field::Name, by: By::Unreceived, within: within.clone().into() }),
    });
    let sends = &sends;
    let here = |name: &Owner, retention: Duration| Home::Here { retention, senders: sends.get(name).cloned().unwrap_or_default() };
    let alone = homes.iter().filter(|(_, homed)| homed.own).map(|(name, homed)| {
        let mut work = grouped::<_, _, BTreeSet<_>>([(homed.category, [Work { name: Owner::clone(name), home: here(name, homed.retention) }])]);
        let (queues, streams) = (work.remove(&Category::Queue).unwrap_or_default(), work.remove(&Category::Stream).unwrap_or_default());
        share(Category::RelationalDatabase, homed.home.clone(), ShareKind::Database { extensions: BTreeSet::new(), structure: None, queues, streams, .. }, homed.replicas)
    });
    let databases = databases.into_iter().flat_map(|(app, held)| {
        let listed = entries.get(app).map_or_default(Vec::as_slice);
        held.into_iter().map(move |database| (database, listed))
    });
    let postgres = databases.map(|(Held { owner, extensions, settings, structure, replicas }, listed)| {
        let work = listed.iter().filter_map(|entry| {
            let location = homes.get(&entry.name)?;
            let home = match (location.home == owner, entry.homing) {
                (true, _) => Some(here(&entry.name, location.retention)),
                (false, Homing::Own { .. } | Homing::Sent) => Some(Home::There(location.receiver.clone())),
                (false, Homing::Received { .. }) => None,
            }?;
            Some((entry.category, [Work { name: entry.name.clone(), home }]))
        });
        let mut work = grouped::<_, _, BTreeSet<_>>(work);
        let (queues, streams) = (work.remove(&Category::Queue).unwrap_or_default(), work.remove(&Category::Stream).unwrap_or_default());
        share(Category::RelationalDatabase, owner, ShareKind::Database { extensions: extensions.clone(), settings: settings.clone(), structure, queues, streams }, replicas)
    });
    let direct = direct.into_iter().map(|((category, owner), (kind, replicas))| share(category, owner, kind, replicas));
    let shares = iter::chain(direct, alone).chain(postgres).collect::<BTreeSet<_>>();
    let forced = shares.iter().flat_map(|(category, Share { owner, kind, spelling, replicas: _ })| {
        let senders = kind.homed().flat_map(|(_, senders)| senders.keys());
        let stated = interface(*category);
        let past = stated.limit.filter(|&limit| spelling.len() > limit).map(|limit| (owner, Field::Name, By::Limit(limit)));
        let unspelled = stated.endings.iter().any(|ending| spelling.ends_with(ending)).then_some((owner, Field::Name, By::Spelling));
        let roles = senders.filter(|sender| spelled(sender, Category::RelationalDatabase).len() > MAX_IDENTIFIER_LENGTH).map(|sender| (sender, Field::Name, By::Limit(MAX_IDENTIFIER_LENGTH)));
        iter::chain(past, unspelled).chain(roles).map(|(subject, field, by)| Refusal::Unhonored { subject: Subject::Owner(subject.clone()).into(), field, by, within: within.clone().into() })
    });
    let missing = unresolved.into_iter().filter(|refusal| !conflicts.contains(refusal)).collect::<Vec<_>>();
    let refused = conflicts.into_iter().chain(missing).chain(forced).collect();
    (shares, refused)
}
