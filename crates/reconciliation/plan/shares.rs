use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use zirbana_document::postgres::{Extension, MAX_IDENTIFIER_LENGTH, Postgres, Structure};
use zirbana_document::{App, By, Category, Duration, Field, Id, Key, Kind, Named, Objects, Owner, Queue, Receive, Refusal, Request, Stream, Subject, folder, grouped, interface};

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
        structure: Option<Structure>,
        queues: BTreeSet<Work> = BTreeSet::new(),
        streams: BTreeSet<Work> = BTreeSet::new(),
    },
    Bucket {
        lock: bool,
    },
    Prefix,
    Project,
}

impl ShareKind {
    pub(crate) fn homed(&self) -> impl Iterator<Item = (&Owner, &BTreeSet<Owner>)> {
        let queues = match self {
            Self::Database { extensions: _, structure: _, queues, streams: _ } => Some(queues),
            Self::Bucket { lock: _ } | Self::Prefix | Self::Project => None,
        };
        queues.into_iter().flatten().filter_map(|work| match &work.home {
            Home::Here { retention: _, senders } => Some((&work.name, senders)),
            Home::There(_) => None,
        })
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Work {
    pub name: Owner,
    pub home: Home,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Home {
    Here { retention: Duration, senders: BTreeSet<Owner> },
    There(Id<{ Kind::App }>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn spelled(owner: &Owner, category: Category) -> String {
    let dot = interface(category).dot;
    owner.to_string().chars().map(|character| if character == '.' { dot } else { character.to_ascii_lowercase() }).collect()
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
    let needs = apps.into_iter().flat_map(|app| app.needs.iter().map(move |(key, request)| (app, key, request)));
    let walked = needs.fold(Walked::default(), |mut walked, (app, key, request)| {
        let (owner, category, replicas) = (Owner::App { app: app.id.clone(), key: key.clone() }, Category::from(request), weight(app));
        let listed = walked.entries.entry(&app.id).or_default();
        match request {
            Request::Postgres(Postgres { extensions, structure: stated }) => {
                let structure = match stated {
                    Some(Structure { folder: written, allow }) if let Some(root) = folder(&app.source) => Some(Structure { folder: root.join(written), allow: allow.clone() }),
                    other => other.clone(),
                };
                walked.databases.entry(&app.id).or_default().push(Held { owner, extensions, structure, replicas });
            }
            Request::Bucket(Objects { name, public: _, expire: _, lock }) => {
                let holding = name.as_ref().map_or(owner, |shared| Owner::Backend { name: shared.clone() });
                walked.direct.entry((category, holding)).or_insert((ShareKind::Bucket { lock: *lock }, 0)).1 += replicas;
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
                walked.sends.entry(Owner::Backend { name: name.clone() }).or_default().push(Sender { app: &app.id, owner: owner.clone() });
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
    let sends = sends.into_iter().map(|(name, senders)| (name, senders.into_iter().filter(|sender| !databases.contains_key(sender.app)).map(|sender| sender.owner).collect::<BTreeSet<_>>()));
    let sends = &sends.collect::<BTreeMap<_, _>>();
    let here = |name: &Owner, retention: Duration| Home::Here { retention, senders: sends.get(name).cloned().unwrap_or_default() };
    let alone = homes.iter().filter(|(_, homed)| homed.own).map(|(name, homed)| {
        let mut work = grouped::<_, _, BTreeSet<_>>([(homed.category, [Work { name: Owner::clone(name), home: here(name, homed.retention) }])]);
        let (queues, streams) = (work.remove(&Category::Queue).unwrap_or_default(), work.remove(&Category::Stream).unwrap_or_default());
        share(Category::RelationalDatabase, homed.home.clone(), ShareKind::Database { extensions: BTreeSet::new(), structure: None, queues, streams }, homed.replicas)
    });
    let databases = databases.into_iter().flat_map(|(app, held)| {
        let listed = entries.get(app).map_or_default(Vec::as_slice);
        held.into_iter().map(move |database| (database, listed))
    });
    let postgres = databases.map(|(Held { owner, extensions, structure, replicas }, listed)| {
        let reached = listed.iter().filter_map(|entry| Some((entry, homes.get(&entry.name)?)));
        let work = reached.map(|(entry, homed)| {
            let home = if homed.home == owner { here(&entry.name, homed.retention) } else { Home::There(homed.receiver.clone()) };
            (entry.category, [Work { name: entry.name.clone(), home }])
        });
        let mut work = grouped::<_, _, BTreeSet<_>>(work);
        let (queues, streams) = (work.remove(&Category::Queue).unwrap_or_default(), work.remove(&Category::Stream).unwrap_or_default());
        share(Category::RelationalDatabase, owner, ShareKind::Database { extensions: extensions.clone(), structure, queues, streams }, replicas)
    });
    let direct = direct.into_iter().map(|((category, owner), (kind, replicas))| share(category, owner, kind, replicas));
    let shares = iter::chain(direct, alone).chain(postgres).collect::<BTreeSet<_>>();
    let forced = shares.iter().flat_map(|(category, Share { owner, kind, spelling, replicas: _ })| {
        let senders = kind.homed().flat_map(|(_, senders)| senders);
        let stated = interface(*category);
        let past = stated.limit.filter(|&limit| spelling.len() > limit).map(|limit| (owner, Field::Name, By::Limit(limit)));
        let unspelled = stated.endings.iter().any(|ending| spelling.ends_with(ending)).then_some((owner, Field::Name, By::Spelling));
        let roles = senders.filter(|sender| sender.to_string().len() > MAX_IDENTIFIER_LENGTH).map(|sender| (sender, Field::Name, By::Limit(MAX_IDENTIFIER_LENGTH)));
        iter::chain(past, unspelled).chain(roles).map(|(subject, field, by)| Refusal::Unhonored { subject: Subject::Owner(subject.clone()).into(), field, by, within: within.clone().into() })
    });
    let refused = forced.collect();
    (shares, refused)
}
