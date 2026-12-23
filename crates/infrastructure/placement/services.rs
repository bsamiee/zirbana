use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use zirbana::app::process::Once;
use zirbana::app::source::Source;
use zirbana::app::{App, check_sharing};
use zirbana::environment::Environment;
use zirbana::errors::{By, Field, Refusal, Subject, grouped, repeated};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::{Days, Duration};
use zirbana::reference::{Id, Kind, Owner};
use zirbana::resource::Request;
use zirbana::resource::bucket::Bucket;
use zirbana::resource::identity::Identity;
use zirbana::resource::postgres::{Extension, Limits, Setting, Structure};
use zirbana::resource::queue::{Queue, Receive};
use zirbana::service::self_hosted::SelfHosted;
use zirbana::service::{Form, Move, On, Place, Serve, Served, ServiceKind, Thing};

use crate::catalog::postgres::installation::Installation;
use crate::catalog::postgres::{InstallationError, MAX_IDENTIFIER_LENGTH};
use crate::catalog::{Member, engines, interface};
use crate::placement::{Candidates, landed_on, serving};

// --- [INSTANCES] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance<P = Member> {
    pub identity: InstanceIdentity,
    pub category: ServiceKind,
    pub shares: Vec<Share>,
    pub placed: P,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceIdentity {
    Declared(Id<{ Kind::Instance }>),
    Derived(Name),
}

impl<P> Instance<P> {
    pub(crate) fn new(id: Option<Id<{ Kind::Instance }>>, category: ServiceKind, shares: Vec<Share>, placed: P) -> Result<Self, Refusal> {
        let identity = match id {
            Some(id) => InstanceIdentity::Declared(id),
            None => InstanceIdentity::Derived(derived(category, shares.first().map(|share| &share.owner))?),
        };
        Ok(Self { identity, category, shares, placed })
    }

    #[must_use]
    pub const fn name(&self) -> &Name {
        match &self.identity {
            InstanceIdentity::Declared(id) => id.name(),
            InstanceIdentity::Derived(name) => name,
        }
    }

    #[must_use]
    pub const fn declared(&self) -> Option<&Id<{ Kind::Instance }>> {
        match &self.identity {
            InstanceIdentity::Declared(id) => Some(id),
            InstanceIdentity::Derived(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed<Machine = Id<{ Kind::Machine }>> {
    pub form: Hosting<Machine>,
    pub major: Option<NonZero<u16>>,
    pub r#move: Option<Move>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hosting<Machine = Id<{ Kind::Machine }>> {
    Machine { member: Member, on: Machine },
    Vendor(Form),
}

pub trait InstanceForm {
    fn member(&self) -> Option<Member>;

    fn vendor(&self) -> Option<&Form>;

    fn shares_host(&self, other: &Self) -> bool;
}

impl InstanceForm for Member {
    fn member(&self) -> Option<Member> { Some(*self) }

    fn vendor(&self) -> Option<&Form> { None }

    fn shares_host(&self, _other: &Self) -> bool { true }
}

impl<Machine: Eq> InstanceForm for Placed<Machine> {
    fn member(&self) -> Option<Member> {
        match self.form {
            Hosting::Machine { member, .. } => Some(member),
            Hosting::Vendor(_) => None,
        }
    }

    fn vendor(&self) -> Option<&Form> {
        match &self.form {
            Hosting::Machine { .. } => None,
            Hosting::Vendor(vendor) => Some(vendor),
        }
    }

    fn shares_host(&self, other: &Self) -> bool { matches!((&self.form, &other.form), (Hosting::Machine { on: left, .. }, Hosting::Machine { on: right, .. }) if left == right) }
}

impl<P: InstanceForm> Instance<P> {
    pub fn postgres_installation(&self) -> Result<Option<Installation>, InstallationError> {
        (self.placed.member() == Some(Member::Postgres))
            .then(|| {
                Installation::requested(self.shares.iter().filter_map(|share| match &share.kind {
                    ShareKind::Database { extensions, .. } => Some((share.spelling.as_str(), extensions)),
                    _ => None,
                }))
            })
            .transpose()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn pooler(category: ServiceKind, name: &str) -> Option<String> { (category == ServiceKind::RelationalDatabase).then(|| format!("{name}-{}", crate::catalog::postgres::POOLER)) }

fn derived(category: ServiceKind, owner: Option<&Owner>) -> Result<Name, Refusal> {
    let service = crate::catalog::instance(category);
    let Some(owner) = owner else { return Ok(service) };
    let claim = match owner {
        Owner::App { app, key } => format!("app-{}-{}", app.name(), key.as_ref().to_ascii_lowercase()),
        Owner::Backend { name } => format!("shared-{name}"),
    };
    Name::derived(&service, &claim, (category == ServiceKind::RelationalDatabase).then_some(crate::catalog::postgres::POOLER))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ShareNamespace<'instance> {
    Instance(&'instance Name),
    AwsObjectStorage,
    DigitaloceanSpaces(&'instance str),
    Vendor(&'instance Form),
}

pub(crate) fn collisions<P: InstanceForm>(instances: &[Instance<P>], within: &Subject) -> impl Iterator<Item = Refusal> {
    let claims = instances.iter().flat_map(|instance| {
        let name = instance.name();
        let subject = instance.declared().map_or_else(|| instance.shares.first().map_or_else(|| within.clone(), |share| Subject::Owner(share.owner.clone())), Subject::from);
        let secondary = pooler(instance.category, name.as_ref()).filter(|_| instance.placed.member().is_some()).map(|name| Name::try_new(name).map(|name| (name, subject.clone())));
        iter::once(Ok((name.clone(), subject))).chain(secondary)
    });
    let (claims, invalid): (Vec<_>, Vec<_>) = claims.partition_result();
    let duplicates = repeated(claims).into_iter().map(|(name, by)| Refusal::Duplicate { subject: Subject::Thing { kind: Kind::Instance, name }, by });
    let spellings = instances.iter().flat_map(|instance| {
        let namespace = match instance.placed.vendor().filter(|_| instance.category == ServiceKind::ObjectStorage) {
            Some(Form::AwsObjectStorage(_)) => ShareNamespace::AwsObjectStorage,
            Some(Form::DigitaloceanSpaces(spaces)) => ShareNamespace::DigitaloceanSpaces(spaces.region.as_str()),
            Some(vendor) => ShareNamespace::Vendor(vendor),
            None => ShareNamespace::Instance(instance.name()),
        };
        instance.shares.iter().map(move |share| ((namespace, &share.spelling), Subject::Owner(share.owner.clone())))
    });
    let duplicate_shares = repeated(spellings).into_iter().map(|((namespace, _), by)| {
        let subject = match namespace {
            ShareNamespace::Instance(name) => Subject::Thing { kind: Kind::Instance, name: name.clone() },
            ShareNamespace::AwsObjectStorage | ShareNamespace::DigitaloceanSpaces(_) | ShareNamespace::Vendor(_) => within.clone(),
        };
        Refusal::Duplicate { subject, by }
    });
    invalid.into_iter().chain(duplicates).chain(duplicate_shares)
}

#[must_use]
pub fn form<'scope>(document: &'scope Document, environment: &'scope Environment, served: Served) -> Option<&'scope Form> {
    iter::chain(&environment.forms, &document.forms).find(|form| form.serves() == served)
}

pub(crate) fn front<P>(machine: Option<&Name>, placed: impl FnOnce(Member) -> P) -> Result<Option<Instance<P>>, Refusal> {
    interface(ServiceKind::ReverseProxy)
        .instance
        .map(|(category, member)| {
            let base = crate::catalog::instance(category);
            let name = machine.map_or_else(|| Ok(base.clone()), |machine| Name::derived(&base, machine.as_ref(), None))?;
            Ok(Instance { identity: InstanceIdentity::Derived(name), category, shares: Vec::new(), placed: placed(member) })
        })
        .transpose()
}

pub(crate) fn landed<'environment>(
    shares: BTreeSet<(ServiceKind, Share)>,
    members: &[SelfHosted],
    written: &'environment [zirbana::service::Instance],
    within: &Subject,
) -> (impl Iterator<Item = ((ServiceKind, Member), ServiceKind, Option<&'environment zirbana::service::Instance>, Vec<Share>)>, Vec<Refusal>) {
    let keyed = move |category: ServiceKind| serving(members, interface(category).instance?.0);
    let written = written.iter().map(|instance| (ServiceKind::from(instance.part), instance)).collect::<Vec<_>>();
    let unserving = grouped::<_, _, Vec<_>>(written.iter().filter(|(_, instance)| instance.serves.is_none()).map(|&(origin, instance)| (origin, [instance])));
    let second = unserving.values().flat_map(|held| held.iter().skip(1)).map(|instance| (Subject::from(&instance.id), By::Second));
    let queue = |origin, share: &Share| {
        (origin == ServiceKind::Queue)
            .then(|| {
                share.kind.homed().find_map(|(queue, _)| match queue {
                    Owner::Backend { name } => Some(name.clone()),
                    Owner::App { .. } => None,
                })
            })
            .flatten()
    };
    let queues = shares.iter().filter_map(|(origin, share)| queue(*origin, share)).collect::<BTreeSet<_>>();
    let served = written.iter().flat_map(|&(origin, instance)| instance.serves.iter().flatten().map(move |serve| (origin, instance, serve)));
    let (applications, queues_by_name): (Vec<_>, Vec<_>) = served.partition_map(|(origin, instance, serve)| match serve {
        Serve::App(app) => itertools::Either::Left(((origin, app), [instance])),
        Serve::Queue(name) => itertools::Either::Right(((origin, name), [instance])),
    });
    let applications = grouped::<_, _, Vec<_>>(applications);
    let queues_by_name = grouped::<_, _, Vec<_>>(queues_by_name);
    let embedded = queues_by_name
        .iter()
        .filter(|((origin, name), _)| *origin != ServiceKind::RelationalDatabase || !queues.contains(*name))
        .flat_map(|(_, instances)| instances.iter().map(|instance| (Subject::from(&instance.id), By::Homed)))
        .sorted_by(|(left, _), (right, _)| left.cmp(right))
        .dedup_by(|(left, _), (right, _)| left == right);
    let unhonored = iter::chain(second, embedded).map(|(subject, by)| Refusal::Unhonored { subject: subject.into(), field: Field::Serves, by, within: within.clone().into() });
    let choices = |origin, share: &Share| {
        let home = queue(origin, share);
        let application = |category| match &share.owner {
            Owner::App { app, .. } => applications.get(&(category, app)),
            Owner::Backend { .. } => None,
        };
        let named = home.as_ref().and_then(|name| queues_by_name.get(&(ServiceKind::RelationalDatabase, name)));
        let default = matches!(origin, ServiceKind::Stream | ServiceKind::Queue).then(|| application(ServiceKind::RelationalDatabase)).flatten();
        iter::chain(application(origin).or(default).into_iter().flatten(), named.into_iter().flatten()).copied().unique_by(|instance| instance.id.name().clone()).collect::<Vec<_>>()
    };
    let (selected, faults): (Vec<_>, Vec<_>) = shares
        .into_iter()
        .filter_map(|(origin, share)| {
            let physical = keyed(origin)?;
            let named = choices(origin, &share);
            let fallback = || unserving.get(&origin).or_else(|| unserving.get(&physical.0)).and_then(|held| held.first().copied());
            Some(match named.as_slice() {
                [] => Ok((physical, origin, fallback(), share)),
                [only] => Ok((physical, origin, Some(*only), share)),
                [first, rest @ ..] => {
                    let mut by = NEBTreeSet::new(Subject::from(&first.id));
                    by.extend(rest.iter().map(|instance| Subject::from(&instance.id)));
                    Err(Refusal::Duplicate { subject: Subject::Owner(share.owner), by })
                }
            })
        })
        .partition_result();
    let (named, independent): (Vec<_>, Vec<_>) = selected.into_iter().partition_map(|(key, origin, chosen, share)| match chosen {
        Some(instance) => itertools::Either::Left((&instance.id, [share])),
        None => itertools::Either::Right((key, origin, None, vec![share])),
    });
    let mut groups = grouped::<_, _, Vec<_>>(named);
    let refusals = unhonored.chain(faults).collect();
    let explicit = written.into_iter().filter_map(move |(origin, instance)| Some((keyed(origin)?, origin, Some(instance), groups.remove(&instance.id).unwrap_or_default())));
    let placed = independent.into_iter().chain(explicit).sorted_by_key(|(key, _, stated, _)| (*key, stated.map(|instance| &instance.id)));
    (placed, refusals)
}

pub(crate) fn instances(document: &Document, environment: &Environment, shares: BTreeSet<(ServiceKind, Share)>) -> (Vec<Instance<Placed<Candidates>>>, Vec<Refusal>) {
    let stated_form = |category: ServiceKind| form(document, environment, Served::Kind(category));
    let within = Subject::from(&environment.id);
    let (found, served) = landed(shares, &environment.members, &environment.instances, &within);
    let by_instance = grouped::<_, _, Vec<_>>(environment.place.iter().filter_map(|row| match &row.thing {
        Thing::Instance(instance) => Some((instance, [row])),
        _ => None,
    }));
    let by_category = grouped::<_, _, Vec<_>>(environment.place.iter().filter_map(|row| match &row.thing {
        Thing::Part(part) => Some((ServiceKind::from(*part), [row])),
        _ => None,
    }));
    let placed = found.map(|((category, member), origin, stated, held)| {
        let subjects = stated.map_or_else(|| held.iter().map(|share| Subject::Owner(share.owner.clone())).collect(), |instance| vec![Subject::from(&instance.id)]);
        let refuse = |field: Field, by: By| {
            subjects.iter().map(|subject| Refusal::Unhonored { subject: subject.clone().into(), field: field.clone(), by: by.clone(), within: within.clone().into() }).collect::<Vec<_>>()
        };
        let default_part = stated.is_none_or(|instance| instance.serves.is_none());
        let exact = by_category.get(&origin);
        let placed_part = match (origin, exact) {
            (ServiceKind::Stream | ServiceKind::Queue, None) => by_category.get(&category),
            (_, exact) => exact,
        };
        let specific = stated.and_then(|instance| by_instance.get(&instance.id));
        let general = placed_part.filter(|_| default_part);
        let mut matching = specific.into_iter().flatten().chain(general.into_iter().flatten()).copied();
        let placing = matching.next();
        if matching.next().is_some() {
            return (None, Err(refuse(Field::Place, By::Ambiguous)));
        }
        let hosted = match placing {
            Some(Place { on: Some(On::Form(form)), .. }) => Some(form),
            Some(Place { on: Some(On::Machines(_)), .. }) => None,
            Some(Place { on: None, .. }) | None => stated_form(category),
        };
        let (major, r#move) = stated.map_or((None, None), |instance| (instance.major, instance.r#move));
        let uncataloged = major.filter(|&holding| hosted.is_none() && holding != crate::catalog::major(member)).map(|_| refuse(Field::Major, By::Catalog));
        let unformed = (hosted.is_none() && crate::catalog::requirements(category, member).is_none()).then(|| refuse(Field::Forms, By::Unformed(member.into())));
        let landing = match hosted {
            Some(vendor) => Ok(Hosting::Vendor(vendor.clone())),
            None => landed_on(environment, placing, refuse).map(|on| Hosting::Machine { member, on }),
        };
        let copies = placing.and_then(|row| row.replicas).filter(|count| hosted.is_some() && count.get() > 1).map(|_| refuse(Field::Replicas, By::Copies));
        let instance = landing.and_then(|form| Instance::new(stated.map(|instance| instance.id.clone()), category, held, Placed { form, major, r#move }).map_err(|error| vec![error]));
        let refused = iter::chain(uncataloged, unformed).chain(copies).flatten().collect::<Vec<_>>();
        let result = match refused.as_slice() {
            [] => instance,
            _ => Err(refused.into_iter().chain(instance.err().into_iter().flatten()).collect()),
        };
        (hosted.is_none().then_some((category, member)), result)
    });
    let (machine_members, instances): (Vec<_>, Vec<_>) = placed.unzip();
    let (instances, placing): (Vec<_>, Vec<_>) = instances.into_iter().partition_result();
    let selected = machine_members.into_iter().flatten().collect::<BTreeSet<_>>();
    let dropped = environment.members.iter().unique_by(|value| core::mem::discriminant(*value)).filter(|value| !engines(**value).any(|target| selected.contains(&target))).filter_map(|value| {
        let hosted =
            engines(*value).find_map(|(category, _)| instances.iter().filter(|instance| instance.category == category).find_map(|instance| instance.placed.vendor()).or_else(|| stated_form(category)));
        hosted.map(|vendor| Refusal::Unhonored { subject: within.clone().into(), field: Field::Members, by: By::Form(Box::new(vendor.clone())), within: Subject::Backend.into() })
    });
    let refused = served.into_iter().chain(placing.into_iter().flatten()).chain(dropped).collect();
    (instances, refused)
}

// --- [SHARES] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Share {
    pub owner: Owner,
    pub kind: ShareKind,
    pub spelling: String,
    pub replicas: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ShareKind {
    Database {
        extensions: BTreeSet<Extension>,
        settings: BTreeMap<String, Setting> = BTreeMap::new(),
        structure: Option<Structure>,
        limits: Limits = Limits { .. },
        queues: BTreeSet<Work> = BTreeSet::new(),
        streams: BTreeSet<Work> = BTreeSet::new(),
    },
    Bucket(BucketPolicy),
    Prefix,
    Identity(Identity),
}

impl ShareKind {
    pub fn work(&self) -> impl Iterator<Item = &Work> {
        match self {
            Self::Database { queues, streams, .. } => Some(queues.iter().chain(streams)),
            Self::Bucket(_) | Self::Prefix | Self::Identity(_) => None,
        }
        .into_iter()
        .flatten()
    }

    pub(crate) fn homed(&self) -> impl Iterator<Item = (&Owner, &BTreeMap<Owner, usize>)> {
        let queues = match self {
            Self::Database { queues, .. } => Some(queues),
            Self::Bucket(_) | Self::Prefix | Self::Identity(_) => None,
        };
        queues.into_iter().flatten().filter_map(|work| match &work.home {
            Home::Here { retention: _, partition: _, senders } => Some((&work.name, senders)),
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Work {
    pub name: Owner,
    pub home: Home,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Home {
    Here { retention: Duration, partition: Option<NonZero<u32>>, senders: BTreeMap<Owner, usize> },
    There(Id<{ Kind::App }>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn spelled(owner: &Owner, category: ServiceKind) -> String {
    let spelling = match owner {
        Owner::App { app, key } => format!("{}{}{}", app.name(), interface(category).dot, key.as_ref().to_ascii_lowercase()),
        Owner::Backend { name } => name.to_string(),
    };
    match (category, spelling.strip_prefix("pg_")) {
        (ServiceKind::RelationalDatabase | ServiceKind::Stream, Some(name)) => format!("_pg{name}"),
        _ => spelling,
    }
}

pub(crate) fn connection_copies<'run>(runs: impl IntoIterator<Item = (&'run Once, usize)>) -> usize {
    let (continuous, tasks) = runs.into_iter().fold((0_usize, false), |(continuous, tasks), (once, copies)| match once {
        Once::Continuous => (continuous.saturating_add(copies), tasks),
        Once::Release | Once::Seed { .. } => (continuous, tasks || copies > 0),
    });
    continuous.saturating_add(usize::from(tasks))
}

pub(crate) fn requested<'app>(apps: impl IntoIterator<Item = &'app App>, within: &Subject, weight: impl Fn(&App) -> usize) -> (BTreeSet<(ServiceKind, Share)>, Vec<Refusal>) {
    let apps = apps.into_iter().collect::<Vec<_>>();
    let conflicts = check_sharing(apps.iter().copied(), within);
    let needs = apps.iter().flat_map(|&app| {
        let replicas = match &app.source {
            Source::Files(_) => 0,
            _ => weight(app),
        };
        app.needs.iter().map(move |(key, request)| (app, key, request, replicas))
    });
    let share = |category, owner, kind, replicas| {
        let instance = interface(category).instance.map_or(category, |(served, _)| served);
        let spelling = spelled(&owner, instance);
        (category, Share { owner, kind, spelling, replicas })
    };

    let work = needs.clone().filter_map(|(app, key, request, replicas)| {
        let owner = Owner::App { app: app.id.clone(), key: key.clone() };
        let database = |reference: &zirbana::names::Key| Owner::App { app: app.id.clone(), key: reference.clone() };
        let home = |name: Owner, source: Option<_>, retention| (name, source, Some(retention));
        let location = match request {
            Request::Stream(stream) => app.stream_database(key).map(|source| home(owner.clone(), source.map(database), (stream.retention, stream.partition))),
            Request::Queue(queue) => app.queue_database(key, within).map(|selected| match queue {
                Queue::Private { retention, .. } => home(owner.clone(), selected.map(database), (*retention, None)),
                Queue::Named { queue, .. } => (Owner::Backend { name: queue.name.clone() }, selected.map(database), None),
            }),
            Request::Receive(Receive { queue, .. }) =>
                app.queue_database(key, within).map(|selected| home(Owner::Backend { name: queue.name.clone() }, selected.map(database), (queue.retention, None))),
            Request::Postgres(_) | Request::Bucket(_) | Request::Cache | Request::Kv | Request::Identity(_) | Request::Process(_) => return None,
        };
        Some(location.map(|(name, source, retention)| (name, owner, source, retention, ServiceKind::from(request), replicas, &app.id)))
    });
    let (work, refused): (Vec<_>, Vec<_>) = work.partition_result();
    let work = grouped::<_, _, Vec<_>>(work.into_iter().map(|row| (row.0.clone(), [row])));
    let mut databases = BTreeMap::<_, (ShareKind, usize, ServiceKind)>::new();
    let mut direct = BTreeMap::new();
    for (app, key, request, replicas) in needs {
        let owner = Owner::App { app: app.id.clone(), key: key.clone() };
        let category = ServiceKind::from(request);
        let (owner, kind) = match request {
            Request::Postgres(postgres) => {
                databases.insert(
                    owner,
                    (
                        ShareKind::Database { extensions: postgres.extensions.clone(), settings: postgres.settings.clone(), structure: app.structure(postgres), limits: postgres.limits, .. },
                        replicas,
                        category,
                    ),
                );
                continue;
            }
            Request::Bucket(Bucket { name, public, expire, lock }) =>
                (name.as_ref().map_or(owner, |name| Owner::Backend { name: name.clone() }), ShareKind::Bucket(BucketPolicy { public: *public, expire: *expire, lock: *lock })),
            Request::Cache | Request::Kv => (owner, ShareKind::Prefix),
            Request::Identity(identity) => (owner, ShareKind::Identity(identity.clone())),
            Request::Queue(_) | Request::Receive(_) | Request::Stream(_) | Request::Process(_) => continue,
        };
        let copies = &mut direct.entry((category, owner)).or_insert((kind, 0_usize)).1;
        *copies = copies.saturating_add(replicas);
    }
    for (name, requests) in work {
        let Some((_, owner, database, Some((retention, partition)), category, replicas, receiver)) = requests.iter().find(|(_, _, _, retention, ..)| retention.is_some()) else { continue };
        let target = match category {
            ServiceKind::Stream => owner,
            _ => database.as_ref().unwrap_or(owner),
        };
        let senders = requests.iter().filter(|(_, _, from, duration, _, _, _)| from.is_none() && duration.is_none()).map(|(_, sender, _, _, _, copies, _)| (sender.clone(), *copies)).collect();
        let attached = databases.entry(target.clone()).or_insert_with(|| (ShareKind::Database { extensions: BTreeSet::new(), structure: None, .. }, *replicas, *category));
        add_work(&mut attached.0, *category, Work { name: name.clone(), home: Home::Here { retention: *retention, partition: *partition, senders } });
        let sources = requests
            .iter()
            .filter_map(|(_, _, source, retained, _, _, _)| (retained.is_none() || *category == ServiceKind::Stream).then_some(source.as_ref()).flatten().filter(|&source| source != target));
        for source in sources.sorted_unstable().dedup() {
            databases.get_mut(source).into_iter().for_each(|(kind, ..)| add_work(kind, *category, Work { name: name.clone(), home: Home::There((*receiver).clone()) }));
        }
    }
    let shares = direct
        .into_iter()
        .map(|((category, owner), (kind, replicas))| share(category, owner, kind, replicas))
        .chain(databases.into_iter().map(|(owner, (kind, replicas, category))| share(category, owner, kind, replicas)))
        .collect::<BTreeSet<_>>();
    let forced = shares.iter().flat_map(|(category, Share { owner, kind, spelling, .. })| {
        let category = interface(*category).instance.map_or(*category, |(served, _)| served);
        let stated = interface(category);
        let limited = |subject, maximum| (subject, By::Limit(maximum));
        let past = stated.limit.filter(|&limit| spelling.len() > limit).map(|length| limited(owner, length));
        let reserved = stated.reserves_name(spelling).then_some((owner, By::Spelling));
        let roles = kind
            .homed()
            .flat_map(|(_, senders)| senders.keys())
            .filter(|sender| spelled(sender, ServiceKind::RelationalDatabase).len() > MAX_IDENTIFIER_LENGTH)
            .map(move |sender| limited(sender, MAX_IDENTIFIER_LENGTH));
        iter::chain(past, reserved).chain(roles).map(|(subject, by)| Refusal::Unhonored { subject: Subject::Owner(subject.clone()).into(), field: Field::Name, by, within: within.clone().into() })
    });
    let refused = conflicts.into_iter().chain(refused).chain(forced).collect();
    (shares, refused)
}

fn add_work(database: &mut ShareKind, category: ServiceKind, work: Work) {
    match (database, category) {
        (ShareKind::Database { queues, .. }, ServiceKind::Queue) => _ = queues.insert(work),
        (ShareKind::Database { streams, .. }, ServiceKind::Stream) => _ = streams.insert(work),
        _ => {}
    }
}

#[derive(Debug, thiserror::Error)]
#[error("PostgreSQL instance `{instance}`: {source}")]
pub struct PostgresInstallationError {
    pub instance: Name,
    #[source]
    pub source: InstallationError,
}
