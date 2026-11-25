//! The share each request of an app derives, the instance each share lands on, the form each instance of a named environment takes, and the
//! host ports its parts publish.

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use nonempty_collections::{NEBTreeSet, NonEmptyIterator as _};
use zirbana_catalog::{Base, Category, Crate, Files, MAX_IDENTIFIER_LENGTH, Member, Package, Postgres, Structure, creatable, interface, major, ports};
use zirbana_document::{App, Document, Environment, Named, On, Place, Queue, Receive, Request, Serve, Source, Stream, offered, shared};
use zirbana_types::Supervisor::Docker;
use zirbana_types::{By, Duration, Field, Folder, Id, Key, Kind, Owner, Refusal, Restart, Start, Subject, Thing, grouped};

use crate::processes::Run;
use crate::rules::unhonored_by;
use crate::{Keep, keep, landed_on, row, serving, split};

/// A running part, one per category and member the requests of the apps derive where no writer states one, holding each share placed on it.
///
/// `local` is `'machine'` (DESIGN 07.3), so `P` is the member whose `machine` form runs each of its instances on this computer, and a named
/// environment's `P` holds the instance a writer states and the form it takes there.
#[derive(Debug, PartialEq, Eq)]
pub struct Instance<P = Member> {
    pub category: Category,
    pub shares: Vec<Share>,
    pub placed: P,
}

/// What one request receives inside an instance: a share its owner holds, of the share kind of its category.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Share {
    pub owner: Owner,
    pub kind: ShareKind,
}

/// What a share is in its instance, by its category (DESIGN 06.2).
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ShareKind {
    /// A database: a request's, creating its own extensions, and its structure with the folder read from its app's folder, or one of a stream's
    /// own or of a queue's own whose app holds no PostgreSQL request (decisions 559 and 572); the work schema's row of each queue and stream its
    /// app names, none where it names none (decision 560); and each sender holding no PostgreSQL request whose login role is granted `send` and
    /// `emit` alone in it, by that sender's owner (decision 283).
    Database {
        extensions: BTreeSet<String>,
        structure: Option<Structure>,
        work: BTreeSet<Work> = BTreeSet::new(),
        senders: BTreeSet<Owner> = BTreeSet::new(),
    },
    Bucket,
    /// A key prefix of a cache, or of kept key-value data.
    Prefix,
    /// A project of the directory, its app's audience, holding its clients (decision 626).
    Project,
}

/// A queue or a stream as one database's work schema holds it, by its owner: a named queue by its name, and a private queue or a stream by its
/// app and key (decisions 559, 560, and 572).
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Work {
    pub name: Owner,
    pub stream: bool,
    pub home: Home,
}

/// Where a queue or a stream of a database's row commits: in that database, kept for its retention, or in the database of this owner, the row an
/// outbox the mover takes from (decision 562).
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Home {
    Here(Duration),
    There(Owner),
}

/// An instance of a named environment: its writer's, by its identity, or the one its requests derive, and the form it takes.
#[derive(Debug, PartialEq, Eq)]
pub struct Placed {
    pub id: Option<Id<{ Kind::Instance }>>,
    pub form: Form,
}

/// The form an instance takes (DESIGN 05): its member's image in a container on a machine, kept as a part is, or a vendor's service, which serves
/// its category in place of a member (decision 169).
#[derive(Debug, PartialEq, Eq)]
pub enum Form {
    Machine { member: Member, on: Id<{ Kind::Machine }>, keep: Keep },
    Vendor(zirbana_types::Form),
}

/// Each instance of a named environment in its form, beside each refusal of its shares or of its form, a writer's named by its identity and a
/// derived one by each request it holds.
///
/// An instance takes the form its place row's `on` names, its member's own where that row names machines, else its category's value of the
/// environment's `forms`, else of the backend's, else its member's own (decisions 620 and 623). A vendor's form serves no `major` its vendor does
/// not, refused as stated (decision 638), and a self-hosted instance runs in a container of its member on the machine its place row puts it on,
/// kept at boot, always (DESIGN 08.2 kept thing 05), at the major its member's pin names.
pub(crate) fn instances(document: &Document, environment: &Environment, shares: BTreeSet<(Category, Share)>) -> (Vec<Instance<Placed>>, Vec<Refusal>) {
    let (found, served) = landed(shares, &environment.members, &environment.instances);
    let instances = found.map(|((category, member), stated, held)| {
        let subjects = stated.map_or_else(|| held.iter().map(|share| Subject::Owner(share.owner.clone())).collect(), |instance| vec![Subject::from(&instance.id)]);
        // The place row of a writer's instance by its identity, and of a derived one by its part's word (decision 623).
        let placing = row(environment, |thing| match (thing, stated) {
            (Thing::Instance(id), Some(instance)) => *id == instance.id,
            (Thing::Part(part), None) => zirbana_document::category(*part) == category,
            (Thing::Instance(_), None) | (Thing::Part(_), Some(_)) | (Thing::Process(_) | Thing::Container(_) | Thing::Daemon(_), _) => false,
        });
        // A row's form, or none where its row names machines, a hard constraint that holds it self-hosted, else its category's form of the
        // environment's `forms` or the backend's.
        let stated_form = |forms: &[zirbana_types::Form]| forms.iter().find(|form| offered(**form) == Some(category)).copied();
        let vendor = match placing {
            Some(Place { thing: _, on: Some(On::Form(form)), replicas: _ }) => Some(*form),
            Some(Place { thing: _, on: Some(On::Machines(_)), replicas: _ }) => None,
            Some(Place { thing: _, on: None, replicas: _ }) | None => stated_form(&environment.forms).or_else(|| stated_form(&document.forms)),
        };
        let raised = stated.and_then(|instance| instance.major);
        let (form, faults) = if let Some(vendor) = vendor {
            (Some(Form::Vendor(vendor)), raised.map(|_| (Field::Major, By::Form(vendor))).into_iter().collect())
        } else {
            let keep = keep(zirbana_types::Keep::default(), Start::Boot, Restart::Always);
            let (landed, unplaced) = landed_on(environment, placing).map_or_else(|fault| (None, fault), |on| (Some(on), None));
            let older = raised.filter(|raised| !major(member).is_ok_and(|major| major == *raised)).map(|_| (Field::Major, By::Catalog));
            let faults = iter::chain(older, unhonored_by(Docker, &keep, None)).chain(unplaced).collect::<Vec<_>>();
            (landed.map(|on| Form::Machine { member, on, keep }), faults)
        };
        let refused = subjects.iter().flat_map(|subject| faults.iter().map(|(field, by)| Refusal::Unhonored { subject: subject.clone(), field: field.clone(), by: *by })).collect();
        (form.map(|form| Instance { category, shares: held, placed: Placed { id: stated.map(|instance| instance.id.clone()), form } }), refused)
    });
    let (instances, placing) = split(instances);
    (instances, iter::chain(served, placing).collect())
}

/// Each host port two holders take on one machine, refused as that port by both (decision 528): an app process publishes none, and a part that a
/// process on another machine reads, through a share of its app or as a sender its database admits, publishes each port of its member on its own
/// machine's private address (decision 258), named by its identity or, where derived, by each share it holds.
pub(crate) fn collided(instances: &[Instance<Placed>], processes: &[Run]) -> impl Iterator<Item = Refusal> {
    let reads = |share: &Share, run: &Run| {
        let senders = match &share.kind {
            ShareKind::Database { extensions: _, structure: _, work: _, senders } => Some(senders),
            ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => None,
        };
        iter::once(&share.owner).chain(senders.into_iter().flatten()).any(|owner| match owner {
            Owner::App { app, key: _ } => run.process.app == *app,
            Owner::Backend { name: _ } => false,
        })
    };
    let held = instances.iter().filter_map(|instance| match &instance.placed.form {
        Form::Machine { member, on, keep: _ } => {
            let reached = instance.shares.iter().any(|share| processes.iter().any(|run| reads(share, run) && run.on.keys().any(|machine| machine != on)));
            reached.then(|| ports(*member).iter().map(move |port| ((on, *port), [instance])))
        }
        Form::Vendor(_) => None,
    });
    let holders = grouped::<_, _, Vec<_>>(held.flatten()).into_iter().filter(|(_, holders)| holders.len() > 1);
    holders.filter_map(|((_, port), holders)| {
        let by = holders.into_iter().flat_map(|Instance { category: _, shares, placed: Placed { id, form: _ } }| match id {
            Some(id) => vec![Subject::from(id)],
            None => shares.iter().map(|share| Subject::Owner(share.owner.clone())).collect(),
        });
        NEBTreeSet::try_from_set(by.collect()).map(|by| Refusal::Duplicate { subject: Subject::Port(port), by })
    })
}

/// Each share on the instance that holds it, in order of category and member with every writer's instance beside them: the writer's instance of
/// its category and member whose `serves` names its app, else the first that states no `serves`, else the instance its requests derive, one per
/// category and member (decisions 109, 153, and 154), so a queue sits wherever its home database does (decision 559).
///
/// A share two of a writer's instances take alike is refused by them, and so is a second instance of one member that states no `serves`, since
/// only a second instance states it (SHAPE 03.2), and a `serves` naming a queue, whose home its receiving app's database decides (decision 153).
pub(crate) fn landed<'environment>(
    shares: BTreeSet<(Category, Share)>,
    members: &[zirbana_document::Member],
    written: &'environment [zirbana_document::Instance],
) -> (impl Iterator<Item = ((Category, Member), Option<&'environment zirbana_document::Instance>, Vec<Share>)>, Vec<Refusal>) {
    let written = written.iter().map(|instance| (serving(members, zirbana_document::category(instance.part)), instance)).collect::<Vec<_>>();
    let unserved = |index: usize| written.iter().take(index).filter(|(_, instance)| instance.serves.is_none());
    let second = written.iter().enumerate().filter(|(index, (key, instance))| instance.serves.is_none() && unserved(*index).any(|(earlier, _)| earlier == key));
    let second = second.map(|(_, (_, instance))| Refusal::Unhonored { subject: Subject::from(&instance.id), field: Field::Serves, by: By::Second });
    let queued = written.iter().filter(|(_, instance)| instance.serves.iter().flatten().any(|serve| matches!(serve, Serve::Shared(_))));
    let queued = queued.map(|(_, instance)| Refusal::Unhonored { subject: Subject::from(&instance.id), field: Field::Serves, by: By::Homed });
    // Whether a writer's instance names the app of a share in `serves`.
    let named = |instance: &zirbana_document::Instance, owner: &Owner| {
        instance.serves.iter().flatten().any(|serve| match (serve, owner) {
            (Serve::App(app), Owner::App { app: of, key: _ }) => app == of,
            (Serve::App(_), Owner::Backend { name: _ }) | (Serve::Shared(_), Owner::App { app: _, key: _ } | Owner::Backend { name: _ }) => false,
        })
    };
    let seeded = written.iter().map(|(key, instance)| ((*key, Some(&instance.id)), (Some(*instance), Vec::new()))).collect::<BTreeMap<_, _>>();
    let (held, refused) = shares.into_iter().fold((seeded, second.chain(queued).collect::<Vec<_>>()), |(mut held, mut refused), (category, share)| {
        let at = serving(members, interface(category).instance.0);
        let of = written.iter().filter(|(key, _)| *key == at).map(|(_, instance)| *instance);
        let taking = of.clone().filter(|instance| named(instance, &share.owner)).collect::<Vec<_>>();
        match &taking {
            [_, _, ..] => {
                let by = taking.iter().map(|instance| Subject::from(&instance.id)).collect();
                refused.extend(NEBTreeSet::try_from_set(by).map(|by| Refusal::Duplicate { subject: Subject::Owner(share.owner), by }));
            }
            chosen => {
                let chosen = chosen.first().copied().or_else(|| of.clone().find(|instance| instance.serves.is_none()));
                held.entry((at, chosen.map(|instance| &instance.id))).or_insert_with(|| (chosen, Vec::new())).1.push(share);
            }
        }
        (held, refused)
    });
    (held.into_iter().map(|((key, _), (row, placed))| (key, row, placed)), refused)
}

/// The spelling of a share inside each member of its category (decisions 271 and 446).
///
/// It is its owner's text in lower case, with `.` written as its category writes it, so `portfolio.uploadQueue` is `portfolio_uploadqueue` and
/// bucket `portfolio-files`.
#[must_use]
pub fn spelled(owner: &Owner, category: Category) -> String {
    let dot = interface(category).dot;
    owner.to_string().chars().map(|character| if character == '.' { dot } else { character.to_ascii_lowercase() }).collect()
}

/// Each request of `apps` as the category of its share and that share, beside each refusal a share forces: a structure folder its app's folder
/// takes outside itself, an extension the member's image does not hold, a name past its member's limit, a spelling a member of its category
/// refuses, and a sender's login role spelled from its own owner text past PostgreSQL's limit (decisions 111, 273, 274, 283, 446 to 448, and 549).
///
/// A queue is no share of its own but a row of the work schema in each database of each app naming it, homed in the database of decision 559:
/// the request `database` names, else its receiving or holding app's one PostgreSQL request, else a database of the queue's own where that app
/// holds none, none where it holds several and names none, which check refuses. A stream is a database of its own, its row homed there and an
/// outbox row in each PostgreSQL request of its app (decision 572), and a sender holding no PostgreSQL request takes a role in the queue's home
/// (decision 283).
pub(crate) fn requested<'app>(apps: impl IntoIterator<Item = &'app App>) -> (BTreeSet<(Category, Share)>, Vec<Refusal>) {
    /// The key of each PostgreSQL request of an app.
    fn databases(app: &App) -> Vec<&Key> { app.needs.iter().filter(|(_, request)| matches!(request, Request::Postgres(_))).map(|(key, _)| key).collect() }
    let apps = apps.into_iter().collect::<Vec<_>>();
    let of = |app: &App, key: &Key| Owner::App { app: app.id.clone(), key: key.clone() };
    // The home database of each queue an app holds or receives, by the queue's owner, with its retention.
    let homes = apps
        .iter()
        .flat_map(|app| {
            let held = databases(app);
            app.needs.iter().filter_map(move |(key, request)| {
                let (queue, retention, database) = match request {
                    Request::Queue(Queue { name: None, retention, database }) => (of(app, key), retention, database),
                    Request::Receive(Receive { queue: Named { name, retention }, database }) => (Owner::Backend { name: name.clone() }, retention, database),
                    Request::Queue(Queue { name: Some(_), retention: _, database: _ })
                    | Request::Postgres(_)
                    | Request::Bucket(_)
                    | Request::Cache
                    | Request::Kv
                    | Request::Stream(_)
                    | Request::Identity(_) => return None,
                };
                let home = match (database.as_ref(), held.as_slice()) {
                    (Some(database), _) | (None, &[database]) => of(app, database),
                    (None, []) => of(app, key),
                    (None, [_, _, ..]) => return None,
                };
                Some((queue, (home, *retention)))
            })
        })
        .collect::<BTreeMap<_, _>>();
    // Each sender holding no PostgreSQL request, by the home of the named queue it sends to.
    let senders = apps.iter().filter(|app| databases(app).is_empty()).flat_map(|app| {
        app.needs.iter().filter_map(|(key, request)| match request {
            Request::Queue(Queue { name: Some(name), retention: _, database: _ }) => homes.get(&Owner::Backend { name: name.clone() }).map(|(home, _)| (home.clone(), [of(app, key)])),
            Request::Queue(Queue { name: None, retention: _, database: _ })
            | Request::Receive(_)
            | Request::Postgres(_)
            | Request::Bucket(_)
            | Request::Cache
            | Request::Kv
            | Request::Stream(_)
            | Request::Identity(_) => None,
        })
    });
    let senders = grouped::<_, _, BTreeSet<_>>(senders);
    // The row in the database `database` of each queue and stream `app` names: homed there, or an outbox row of its home.
    let rows = |app: &App, database: &Owner| {
        app.needs
            .iter()
            .filter_map(|(key, request)| {
                let (name, stream) = match request {
                    Request::Queue(Queue { name: None, retention: _, database: _ }) => (of(app, key), false),
                    Request::Queue(Queue { name: Some(name), retention: _, database: _ }) | Request::Receive(Receive { queue: Named { name, retention: _ }, database: _ }) =>
                        (Owner::Backend { name: name.clone() }, false),
                    Request::Stream(_) => return Some(Work { name: of(app, key), stream: true, home: Home::There(of(app, key)) }),
                    Request::Postgres(_) | Request::Bucket(_) | Request::Cache | Request::Kv | Request::Identity(_) => return None,
                };
                let home = homes.get(&name).map(|(home, retention)| if home == database { Home::Here(*retention) } else { Home::There(home.clone()) })?;
                Some(Work { name, stream, home })
            })
            .collect::<BTreeSet<_>>()
    };
    let admitted = |database: &Owner| senders.get(database).cloned().unwrap_or_default();
    // A database of the owner's own holding one row homed in it.
    let own = |owner: &Owner, work: Work| ShareKind::Database { extensions: BTreeSet::new(), structure: None, work: BTreeSet::from([work]), senders: admitted(owner) };
    let (homes, rows, own) = (&homes, &rows, &own);
    let (placed, escaped) = split(apps.iter().flat_map(|app| {
        // The folder a request's `structure` is read from: its app's own where its source names one, and else the definition file's, as
        // decision 420 reads `file(...)`, for an image and a .NET project, which name no folder.
        let based = match &app.source {
            Source::Base(
                Base::Node(Package { folder, build: _, cache: _, env: _ })
                | Base::Python(Package { folder, build: _, cache: _, env: _ })
                | Base::Rust(Crate { folder, bin: _, build: _, cache: _, env: _ }),
            )
            | Source::Files(
                Files {
                    folder: _,
                    from:
                        Some(
                            Base::Node(Package { folder, build: _, cache: _, env: _ })
                            | Base::Python(Package { folder, build: _, cache: _, env: _ })
                            | Base::Rust(Crate { folder, bin: _, build: _, cache: _, env: _ }),
                        ),
                }
                | Files { folder, from: None },
            ) => Path::new(folder),
            Source::Base(Base::Dotnet(_)) | Source::Files(Files { folder: _, from: Some(Base::Dotnet(_)) }) | Source::Image(_) => Path::new(""),
        };
        app.needs.iter().map(move |(key, request)| {
            let owner = of(app, key);
            let relational = Category::RelationalDatabase;
            let kind = match request {
                Request::Postgres(Postgres { extensions, structure }) => {
                    let structure = structure.as_ref().map(|stated| Folder::try_from(based.join(&*stated.folder)).map(|folder| Structure { folder, allow: stated.allow.clone() }));
                    let (work, admits) = (rows(app, &owner), admitted(&owner));
                    let extensions = extensions.iter().cloned().collect();
                    structure.transpose().map(|structure| Some((relational, ShareKind::Database { extensions, structure, work, senders: admits })))
                }
                Request::Bucket(_) => Ok(Some((Category::from(request), ShareKind::Bucket))),
                Request::Cache | Request::Kv => Ok(Some((Category::from(request), ShareKind::Prefix))),
                Request::Identity(_) => Ok(Some((Category::from(request), ShareKind::Project))),
                Request::Stream(Stream { retention }) => Ok(Some((relational, own(&owner, Work { name: owner.clone(), stream: true, home: Home::Here(*retention) })))),
                Request::Queue(Queue { name: None, retention: _, database: _ }) | Request::Receive(_) => {
                    let name = shared(request).map_or_else(|| owner.clone(), |name| Owner::Backend { name: name.clone() });
                    let kept = homes.get(&name).filter(|(home, _)| *home == owner);
                    Ok(kept.map(|(_, retention)| (relational, own(&owner, Work { name: name.clone(), stream: false, home: Home::Here(*retention) }))))
                }
                Request::Queue(Queue { name: Some(_), retention: _, database: _ }) => Ok(None),
            };
            kind.map_or_else(|refused| (None, vec![refused]), |kind| (kind.map(|(category, kind)| (category, Share { owner, kind })), Vec::new()))
        })
    }));
    let placed = placed.into_iter().collect::<BTreeSet<_>>();
    let roles = senders.values().flatten().filter(|owner| owner.to_string().len() > MAX_IDENTIFIER_LENGTH);
    let roles = roles.map(|owner| Refusal::Unhonored { subject: Subject::Owner(owner.clone()), field: Field::Name, by: By::Limit(MAX_IDENTIFIER_LENGTH) });
    let forced = placed.iter().flat_map(|(category, Share { owner, kind })| {
        let extensions = match kind {
            ShareKind::Database { extensions, structure: _, work: _, senders: _ } => Some(extensions),
            ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => None,
        };
        let uninstallable = extensions.into_iter().flatten().filter(|extension| !creatable(extension));
        let uninstallable = uninstallable.map(|extension| (Field::Extension(extension.clone()), By::Postgres));
        let stated = interface(*category);
        let past = stated.limit.filter(|limit| owner.to_string().len() > *limit).map(|limit| (Field::Name, By::Limit(limit)));
        let spelling = spelled(owner, *category);
        let unspelled = stated.endings.iter().any(|ending| spelling.ends_with(ending)).then_some((Field::Name, By::Spelling));
        uninstallable.chain(past).chain(unspelled).map(|(field, by)| Refusal::Unhonored { subject: Subject::Owner(owner.clone()), field, by })
    });
    let refused = iter::chain(escaped, forced).chain(roles).collect();
    (placed, refused)
}
