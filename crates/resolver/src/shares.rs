use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use zirbana_catalog::{MAX_IDENTIFIER_LENGTH, Postgres, Structure, creatable, interface};
use zirbana_document::{App, Named, Queue, Receive, Request, Stream, folder};
use zirbana_types::{By, Category, Duration, Field, Folder, Id, Key, Kind, Owner, Refusal, Subject, grouped};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Share {
    pub owner: Owner,
    pub kind: ShareKind,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ShareKind {
    Database {
        extensions: BTreeSet<String>,
        structure: Option<Structure>,
        queues: BTreeSet<Work> = BTreeSet::new(),
        streams: BTreeSet<Work> = BTreeSet::new(),
    },
    Bucket,
    Prefix,
    Project,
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

pub(crate) fn requested<'app>(apps: impl IntoIterator<Item = &'app App>) -> (BTreeSet<(Category, Share)>, Vec<Refusal>) {
    #[derive(Clone, Copy)]
    enum Homing<'need> {
        Own { retention: Duration },
        Received { database: Option<&'need Key>, retention: Duration },
        Sent,
    }
    struct Held<'need> {
        owner: Owner,
        extensions: &'need BTreeSet<String>,
        structure: Option<Structure>,
    }
    struct Entry<'need> {
        owner: Owner,
        name: Owner,
        category: Category,
        homing: Homing<'need>,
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
    }
    #[derive(Default)]
    struct Walked<'need> {
        databases: BTreeMap<&'need Id<{ Kind::App }>, Vec<Held<'need>>>,
        entries: BTreeMap<&'need Id<{ Kind::App }>, Vec<Entry<'need>>>,
        sends: BTreeMap<Owner, Vec<Sender<'need>>>,
        direct: Vec<(Category, Share)>,
        unjoined: Vec<Refusal>,
    }
    let needs = apps.into_iter().flat_map(|app| app.needs.iter().map(move |(key, request)| (app, key, request)));
    let walked = needs.fold(Walked::default(), |mut walked, (app, key, request)| {
        let (owner, category, listed) = (Owner::App { app: app.id.clone(), key: key.clone() }, Category::from(request), walked.entries.entry(&app.id).or_default());
        match request {
            Request::Postgres(Postgres { extensions, structure: stated }) => {
                let within = stated.as_ref().map(|written| (folder(&app.source).map_or_else(|| written.folder.to_path_buf(), |root| root.join(&*written.folder)), &written.allow));
                let joined = within.map(|(path, allow)| Folder::try_from(path).map(|inside| Structure { folder: inside, allow: allow.clone() }));
                let (structure, refused) = joined.transpose().map_or_else(|refused| (None, Some(refused)), |structure| (structure, None));
                walked.unjoined.extend(refused);
                walked.databases.entry(&app.id).or_default().push(Held { owner, extensions, structure });
            }
            Request::Bucket(_) => walked.direct.push((category, Share { owner, kind: ShareKind::Bucket })),
            Request::Cache | Request::Kv => walked.direct.push((category, Share { owner, kind: ShareKind::Prefix })),
            Request::Identity(_) => walked.direct.push((category, Share { owner, kind: ShareKind::Project })),
            Request::Stream(Stream { retention }) => listed.push(Entry { owner: owner.clone(), name: owner, category, homing: Homing::Own { retention: *retention } }),
            Request::Queue(Queue { name: None, retention, database }) => {
                let homing = Homing::Received { database: database.as_ref(), retention: *retention };
                listed.push(Entry { owner: owner.clone(), name: owner, category, homing });
            }
            Request::Receive(Receive { queue: Named { name, retention }, database }) => {
                let homing = Homing::Received { database: database.as_ref(), retention: *retention };
                listed.push(Entry { owner, name: Owner::Backend { name: name.clone() }, category, homing });
            }
            Request::Queue(Queue { name: Some(name), retention: _, database: _ }) => {
                walked.sends.entry(Owner::Backend { name: name.clone() }).or_default().push(Sender { app: &app.id, owner: owner.clone() });
                listed.push(Entry { owner, name: Owner::Backend { name: name.clone() }, category, homing: Homing::Sent });
            }
        }
        walked
    });
    let Walked { databases, entries, sends, direct, unjoined } = walked;
    let homes = entries.iter().flat_map(|(app, listed)| {
        let held = databases.get(app).map_or_default(Vec::as_slice);
        listed.iter().filter_map(move |entry| {
            let (home, retention) = match (entry.homing, held) {
                (Homing::Sent, _) | (Homing::Received { database: None, retention: _ }, [_, _, ..]) => return None,
                (Homing::Own { retention }, _) | (Homing::Received { database: None, retention }, []) => (entry.owner.clone(), retention),
                (Homing::Received { database: None, retention }, [only]) => (only.owner.clone(), retention),
                (Homing::Received { database: Some(key), retention }, _) => (Owner::App { app: Id::clone(app), key: key.clone() }, retention),
            };
            Some((&entry.name, Homed { own: entry.owner == home, home, receiver: app, retention, category: entry.category }))
        })
    });
    let homes = &homes.collect::<BTreeMap<_, _>>();
    let sends = sends.into_iter().map(|(name, senders)| (name, senders.into_iter().filter(|sender| !databases.contains_key(sender.app)).map(|sender| sender.owner).collect::<BTreeSet<_>>()));
    let sends = &sends.collect::<BTreeMap<_, _>>();
    let here = |name: &Owner, retention: Duration| Home::Here { retention, senders: sends.get(name).cloned().unwrap_or_default() };
    let alone = homes.iter().filter(|(_, homed)| homed.own).map(|(name, homed)| {
        let mut work = grouped::<_, _, BTreeSet<_>>([(homed.category, [Work { name: Owner::clone(name), home: here(name, homed.retention) }])]);
        let (queues, streams) = (work.remove(&Category::Queue).unwrap_or_default(), work.remove(&Category::Stream).unwrap_or_default());
        (Category::RelationalDatabase, Share { owner: homed.home.clone(), kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None, queues, streams } })
    });
    let postgres = databases.into_iter().flat_map(|(app, held)| {
        let listed = entries.get(app).map_or_default(Vec::as_slice);
        held.into_iter().map(move |Held { owner, extensions, structure }| {
            let reached = listed.iter().filter_map(|entry| homes.get(&entry.name).map(|homed| (entry, homed)));
            let work = reached.map(|(entry, homed)| {
                let home = (homed.home != owner).then(|| Id::clone(homed.receiver)).map_or_else(|| here(&entry.name, homed.retention), Home::There);
                (entry.category, [Work { name: entry.name.clone(), home }])
            });
            let mut work = grouped::<_, _, BTreeSet<_>>(work);
            let (queues, streams) = (work.remove(&Category::Queue).unwrap_or_default(), work.remove(&Category::Stream).unwrap_or_default());
            (Category::RelationalDatabase, Share { owner, kind: ShareKind::Database { extensions: extensions.clone(), structure, queues, streams } })
        })
    });
    let shares = iter::chain(direct, alone).chain(postgres).collect::<BTreeSet<_>>();
    let forced = shares.iter().flat_map(|(category, Share { owner, kind })| {
        let (extensions, queues) = match kind {
            ShareKind::Database { extensions, structure: _, queues, streams: _ } => (Some(extensions), Some(queues)),
            ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => (None, None),
        };
        let senders = queues.into_iter().flatten().filter_map(|queue| match &queue.home {
            Home::Here { retention: _, senders } => Some(senders),
            Home::There(_) => None,
        });
        let senders = senders.flatten();
        let (stated, spelling) = (interface(*category), spelled(owner, *category));
        let uninstallable = extensions.into_iter().flatten().filter(|extension| !creatable(extension));
        let uninstallable = uninstallable.map(move |extension| (owner, Field::Entry(Box::new(("extensions", extension.clone()))), By::Member("postgres")));
        let past = stated.limit.filter(|limit| owner.to_string().len() > *limit).map(|limit| (owner, Field::Name, By::Limit(limit)));
        let unspelled = stated.endings.iter().any(|ending| spelling.ends_with(ending)).then_some((owner, Field::Name, By::Spelling));
        let roles = senders.filter(|sender| sender.to_string().len() > MAX_IDENTIFIER_LENGTH).map(|sender| (sender, Field::Name, By::Limit(MAX_IDENTIFIER_LENGTH)));
        uninstallable.chain(past).chain(unspelled).chain(roles).map(|(subject, field, by)| Refusal::Unhonored { subject: Subject::Owner(subject.clone()), field, by })
    });
    let refused = iter::chain(unjoined, forced).collect();
    (shares, refused)
}
