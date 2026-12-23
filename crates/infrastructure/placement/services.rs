use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::app::process::Once;
use zirbana::app::source::Source;
use zirbana::app::{App, check_sharing};
use zirbana::environment::Environment;
use zirbana::errors::{InvalidValue, Refusal, Site, Subject, grouped, repeated};
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::quantities::{Days, Duration};
use zirbana::reference::{Id, Kind, Owner};
use zirbana::resource::Request;
use zirbana::resource::bucket::Bucket;
use zirbana::resource::identity::Identity;
use zirbana::resource::postgres::{Extension, InvalidSettings, Limits, Postgres, Setting, Structure};
use zirbana::resource::queue::{Queue, Receive};
use zirbana::service::self_hosted::SelfHosted;
use zirbana::service::{Form, Move, On, Serve, Served, ServiceKind, Thing};

use crate::catalog::postgres::installation::Installation;
use crate::catalog::postgres::{MAX_IDENTIFIER_LENGTH, POOLER};
use crate::catalog::{Member, engines, interface, requirements};
use crate::placement::{Candidates, landed_on};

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
            None => {
                let owner = shares.first().map(|share| &share.owner);
                let at = Site::from(owner.map_or(Subject::Backend, |owner| Subject::Owner(owner.clone())));
                InstanceIdentity::Derived(derived(category, owner).map_err(|invalid| at.refuse(invalid.to_string()))?)
            }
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

    pub(crate) fn site(&self, within: &Subject) -> Site {
        match (self.declared(), self.shares.first()) {
            (Some(id), _) => Site::from(id),
            (None, Some(share)) => Site::from(Subject::Owner(share.owner.clone())),
            (None, None) => Site::from(within.clone()),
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
    Provider(Form),
}

pub trait InstanceForm {
    fn member(&self) -> Option<Member>;

    fn provider(&self) -> Option<&Form>;

    fn shares_host(&self, other: &Self) -> bool;
}

impl InstanceForm for Member {
    fn member(&self) -> Option<Member> { Some(*self) }

    fn provider(&self) -> Option<&Form> { None }

    fn shares_host(&self, _other: &Self) -> bool { true }
}

impl<Machine: Eq> InstanceForm for Placed<Machine> {
    fn member(&self) -> Option<Member> {
        match self.form {
            Hosting::Machine { member, .. } => Some(member),
            Hosting::Provider(_) => None,
        }
    }

    fn provider(&self) -> Option<&Form> {
        match &self.form {
            Hosting::Machine { .. } => None,
            Hosting::Provider(form) => Some(form),
        }
    }

    fn shares_host(&self, other: &Self) -> bool { matches!((&self.form, &other.form), (Hosting::Machine { on: left, .. }, Hosting::Machine { on: right, .. }) if left == right) }
}

impl<P: InstanceForm> Instance<P> {
    pub fn postgres_installation(&self) -> Result<Option<Installation>, InvalidSettings> {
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

fn pooler(category: ServiceKind, name: &str) -> Option<String> { (category == ServiceKind::RelationalDatabase).then(|| format!("{name}-{POOLER}")) }

fn derived(category: ServiceKind, owner: Option<&Owner>) -> Result<Name, InvalidValue> {
    let service = crate::catalog::instance(category);
    let Some(owner) = owner else { return Ok(service) };
    let claim = match owner {
        Owner::App { app, key } => format!("app-{}-{}", app.name(), key.as_ref().to_ascii_lowercase()),
        Owner::Backend { name } => format!("shared-{name}"),
    };
    Name::derived(&service, &claim, (category == ServiceKind::RelationalDatabase).then_some(POOLER))
}

pub(crate) fn collisions<P: InstanceForm>(instances: &[Instance<P>], within: &Subject) -> Vec<Refusal> {
    let claims = instances.iter().flat_map(|instance| {
        let name = instance.name();
        let pooled = pooler(instance.category, name.as_ref()).filter(|_| instance.placed.member().is_some());
        iter::once((name.to_string(), instance.site(within))).chain(pooled.map(|unit| (unit, instance.site(within))))
    });
    let shares = instances.iter().flat_map(|instance| {
        let namespace = match instance.placed.provider().filter(|_| instance.category == ServiceKind::ObjectStorage) {
            Some(Form::AwsObjectStorage(_)) => "Amazon S3".to_owned(),
            Some(Form::DigitaloceanSpaces(spaces)) => format!("DigitalOcean Spaces in {}", spaces.region),
            Some(form) => form.to_string(),
            None => format!("`{}`", instance.name()),
        };
        instance.shares.iter().map(move |share| ((namespace.clone(), &share.spelling), Site::from(Subject::Owner(share.owner.clone()))))
    });
    let names = repeated(claims, |name| format!("another instance is named `{name}`"));
    let long = instances.iter().filter(|instance| instance.placed.member().is_some()).filter_map(|instance| {
        let invalid = Name::try_new(pooler(instance.category, instance.name().as_ref())?).err()?;
        Some(instance.site(within).refuse(invalid.to_string()))
    });
    long.chain(names).chain(repeated(shares, |(namespace, spelling)| format!("another resource is named `{spelling}` at {namespace}"))).collect()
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

pub(crate) fn members_twice(within: &Site, members: &[SelfHosted]) -> Vec<Refusal> {
    let list = within.key("members");
    let kinds = members.iter().enumerate().flat_map(|(index, &member)| engines(member).map(move |(kind, _)| (kind, index)));
    repeated(kinds.map(|(kind, index)| (kind, list.index(index))), |kind| format!("more than one member serves {kind}"))
}

pub(crate) struct Landed<'environment> {
    pub(crate) engine: (ServiceKind, Member),
    pub(crate) origin: ServiceKind,
    pub(crate) stated: Option<&'environment zirbana::service::Instance>,
    pub(crate) shares: Vec<Share>,
}

pub(crate) fn landed<'environment>(
    shares: &BTreeSet<(ServiceKind, Share)>,
    members: &[SelfHosted],
    written: &'environment [zirbana::service::Instance],
    within: &Site,
) -> (Vec<Landed<'environment>>, Vec<Refusal>) {
    let engine = |origin: ServiceKind| {
        let served = interface(origin).instance?.0;
        members.iter().copied().flat_map(engines).find(|(kind, _)| *kind == served).or_else(|| interface(served).instance)
    };
    let list = within.key("instances");
    let written = written.iter().enumerate().map(|(index, instance)| (ServiceKind::from(instance.part), instance, list.index(index).key("serves"))).collect_vec();
    let sole = grouped::<_, _, Vec<_>>(written.iter().filter(|(_, instance, _)| instance.serves.is_none()).map(|(origin, instance, at)| (*origin, [(*instance, at)])));
    let second = sole
        .values()
        .flat_map(|held| held.iter().skip(1))
        .map(|(instance, at)| (*at).clone().refuse(format!("`{}` is another {} instance, and must state what it serves", instance.id, instance.part)));
    let named = |origin, share: &Share| {
        let queue = share.kind.homed().find_map(|(queue, _)| match queue {
            Owner::Backend { name } => Some(name.clone()),
            Owner::App { .. } => None,
        });
        queue.filter(|_| origin == ServiceKind::Queue)
    };
    let queues = shares.iter().filter_map(|(origin, share)| named(*origin, share)).collect::<BTreeSet<_>>();
    let homed = written.iter().filter_map(|(origin, instance, at)| {
        let misplaced = |serve: &&Serve| matches!(serve, Serve::Queue(name) if *origin != ServiceKind::RelationalDatabase || !queues.contains(name));
        instance.serves.iter().flatten().any(|serve| misplaced(&serve)).then(|| at.clone().refuse("a queue sits in its receiving app's own database"))
    });
    let refused = second.chain(homed).collect_vec();
    let choices = |origin: ServiceKind, share: &Share| {
        let serving =
            |kind: ServiceKind, wanted: &Serve| written.iter().filter(move |(part, ..)| *part == kind).filter(|(_, instance, _)| instance.serves.iter().flatten().contains(wanted)).collect_vec();
        let app = match &share.owner {
            Owner::App { app, .. } => Some(Serve::App(app.clone())),
            Owner::Backend { .. } => None,
        };
        let own = app.as_ref().map_or_default(|app| serving(origin, app));
        let relational = matches!(origin, ServiceKind::Stream | ServiceKind::Queue) && own.is_empty();
        let own = if relational { app.as_ref().map_or_default(|app| serving(ServiceKind::RelationalDatabase, app)) } else { own };
        let queue = named(origin, share).map_or_default(|name| serving(ServiceKind::RelationalDatabase, &Serve::Queue(name)));
        iter::chain(own, queue).unique_by(|(_, instance, _)| instance.id.name()).collect_vec()
    };
    let (selected, faults): (Vec<_>, Vec<_>) = shares
        .iter()
        .filter_map(|(origin, share)| {
            let physical = engine(*origin)?;
            let first = |kind| sole.get(kind).and_then(|held| held.first()).map(|(instance, _)| *instance);
            Some(match choices(*origin, share).as_slice() {
                [] => Ok((physical, *origin, first(origin).or_else(|| first(&physical.0)), share.clone())),
                [(_, only, _)] => Ok((physical, *origin, Some(*only), share.clone())),
                several =>
                    Err(Refusal { related: several.iter().map(|(_, _, at)| at.clone()).collect(), ..Site::from(Subject::Owner(share.owner.clone())).refuse("more than one instance serves it") }),
            })
        })
        .partition_result();
    let (attached, independent): (Vec<_>, Vec<_>) = selected.into_iter().partition(|(_, _, stated, _)| stated.is_some());
    let mut groups = grouped::<_, _, Vec<_>>(attached.into_iter().filter_map(|(_, _, stated, share)| Some((&stated?.id, [share]))));
    let explicit =
        written.iter().filter_map(|(origin, instance, _)| Some(Landed { engine: engine(*origin)?, origin: *origin, stated: Some(*instance), shares: groups.remove(&instance.id).unwrap_or_default() }));
    let independent = independent.into_iter().map(|(physical, origin, stated, share)| Landed { engine: physical, origin, stated, shares: vec![share] });
    let placed = independent.chain(explicit).sorted_by_key(|landed| (landed.engine, landed.stated.map(|instance| &instance.id))).collect();
    (placed, refused.into_iter().chain(faults).collect())
}

pub(crate) fn instances(document: &Document, environment: &Environment, requested: &BTreeSet<(ServiceKind, Share)>) -> (Vec<Instance<Placed<Candidates>>>, Vec<Refusal>) {
    let root = Site::from(&environment.id);
    let stated_form = |category: ServiceKind| form(document, environment, Served::Kind(category));
    let (found, served) = landed(requested, &environment.members, &environment.instances, &root);
    let rows = root.key("place");
    let placed_on = |matches: &dyn Fn(&Thing) -> bool| environment.place.iter().enumerate().filter(|(_, row)| matches(&row.thing)).map(|(index, row)| (rows.index(index), row)).collect_vec();
    let placed = found.into_iter().map(|Landed { engine: (category, member), origin, stated, shares }| {
        let subject = stated.map_or_else(|| shares.first().map_or_else(|| root.subject.clone(), |share| Subject::Owner(share.owner.clone())), |instance| Subject::from(&instance.id));
        let at = Site::from(subject.clone());
        let part = |kind: ServiceKind| placed_on(&|thing| matches!(thing, Thing::Part(part) if ServiceKind::from(*part) == kind));
        let own = part(origin);
        let general = if own.is_empty() && matches!(origin, ServiceKind::Stream | ServiceKind::Queue) { part(category) } else { own };
        let specific = stated.map_or_default(|instance| placed_on(&|thing| *thing == Thing::Instance(instance.id.clone())));
        let general = if stated.is_none_or(|instance| instance.serves.is_none()) { general } else { Vec::new() };
        let row = match iter::chain(&specific, &general).collect_vec().as_slice() {
            [] => None,
            [row] => Some(*row),
            [(first, _), rest @ ..] => {
                let related = rest.iter().map(|(site, _)| site.clone()).collect();
                return (None, Err(vec![Refusal { related, ..first.clone().refuse(format!("{subject} is placed more than once")) }]));
            }
        };
        let hosted = match row.map(|(_, row)| &row.on) {
            Some(Some(On::Form(form))) => Some(form),
            Some(Some(On::Machines(_))) => None,
            Some(None) | None => stated_form(category),
        };
        let (major, r#move) = stated.map_or((None, None), |instance| (instance.major, instance.r#move));
        let unknown = major.filter(|&major| hosted.is_none() && major != crate::catalog::major(member)).map(|major| at.key("major").refuse(format!("the engine runs no {member} {major}")));
        let formless = (hosted.is_none() && requirements(category, member).is_none()).then(|| at.clone().refuse(format!("the engine runs no {member} on a machine")));
        let copies = row.filter(|(_, row)| hosted.is_some() && row.replicas.is_some_and(|count| count.get() > 1)).map(|(site, _)| site.key("replicas").refuse("a hosted service keeps its own copies"));
        let landing = match hosted {
            Some(form) => Ok(Hosting::Provider(form.clone())),
            None => landed_on(environment, &subject, row.map(|(site, row)| (site, row.on.as_ref(), row.replicas)), 1).map(|on| Hosting::Machine { member, on }),
        };
        let instance = landing.and_then(|form| Instance::new(stated.map(|instance| instance.id.clone()), category, shares, Placed { form, major, r#move }));
        let refused = [unknown, formless, copies].into_iter().flatten().collect_vec();
        let outcome = match instance {
            Ok(instance) if refused.is_empty() => Ok(instance),
            Ok(_) => Err(refused),
            Err(refusal) => Err(iter::chain(refused, [refusal]).collect()),
        };
        (hosted.is_none().then_some((category, member)), outcome)
    });
    let (engines_used, outcomes): (Vec<_>, Vec<_>) = placed.unzip();
    let (instances, placing): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_result();
    let list = root.key("members");
    let dropped = environment.members.iter().enumerate().filter(|(_, member)| !engines(**member).any(|engine| engines_used.contains(&Some(engine)))).filter_map(|(index, member)| {
        let hosted = |kind| instances.iter().filter(|instance| instance.category == kind).find_map(|instance| instance.placed.provider()).or_else(|| stated_form(kind));
        let form = engines(*member).find_map(|(kind, _)| hosted(kind))?;
        Some(list.index(index).refuse(format!("{form} serves in its place")))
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

struct Posting<'app> {
    app: &'app App,
    category: ServiceKind,
    request: Owner,
    database: Option<Owner>,
    kept: Option<(Duration, Option<NonZero<u32>>)>,
    replicas: usize,
}

pub(crate) fn requested<'app>(apps: impl IntoIterator<Item = &'app App>, within: &Subject, weight: impl Fn(&App) -> usize) -> (BTreeSet<(ServiceKind, Share)>, Vec<Refusal>) {
    let apps = apps.into_iter().collect_vec();
    let conflicts = check_sharing(apps.iter().copied(), within);
    let needs = apps.iter().flat_map(|&app| {
        let replicas = if matches!(app.source, Source::Files(_)) { 0 } else { weight(app) };
        app.needs.iter().map(move |(key, request)| (app, key, request, replicas))
    });
    let requesting = |app: &App, key: &Key| Owner::App { app: app.id.clone(), key: key.clone() };
    let postings = needs.clone().filter_map(|(app, key, request, replicas)| {
        let (work, kept) = match request {
            Request::Stream(stream) => (requesting(app, key), Some((stream.retention, stream.partition))),
            Request::Queue(Queue::Private { retention, .. }) => (requesting(app, key), Some((*retention, None))),
            Request::Queue(Queue::Named { queue, .. }) => (Owner::Backend { name: queue.name.clone() }, None),
            Request::Receive(Receive { queue, .. }) => (Owner::Backend { name: queue.name.clone() }, Some((queue.retention, None))),
            Request::Postgres(_) | Request::Bucket(_) | Request::Cache | Request::Kv | Request::Identity(_) | Request::Process(_) => return None,
        };
        let database = app.publishing_database(key).map(|selected| selected.map(|database| requesting(app, database)));
        Some(database.map(|database| (work, [Posting { app, category: ServiceKind::from(request), request: requesting(app, key), database, kept, replicas }])))
    });
    let (postings, refused): (Vec<_>, Vec<_>) = postings.partition_result();
    let empty = || ShareKind::Database { extensions: BTreeSet::new(), structure: None, .. };
    let databases = needs.clone().filter_map(|(app, key, request, replicas)| match request {
        Request::Postgres(postgres @ Postgres { extensions, settings, limits, .. }) => {
            let kind = ShareKind::Database { extensions: extensions.clone(), settings: settings.clone(), structure: app.structure(postgres), limits: *limits, .. };
            Some((requesting(app, key), (kind, replicas, ServiceKind::RelationalDatabase)))
        }
        _ => None,
    });
    let mut databases = databases.collect::<BTreeMap<_, _>>();
    for (name, requests) in grouped::<_, _, Vec<_>>(postings) {
        let Some((home, (retention, partition))) = requests.iter().find_map(|posting| Some((posting, posting.kept?))) else { continue };
        let target = match home.category {
            ServiceKind::Stream => &home.request,
            _ => home.database.as_ref().unwrap_or(&home.request),
        };
        let senders = requests.iter().filter(|posting| posting.database.is_none() && posting.kept.is_none()).map(|posting| (posting.request.clone(), posting.replicas)).collect();
        let attached = databases.entry(target.clone()).or_insert_with(|| (empty(), home.replicas, home.category));
        add_work(&mut attached.0, home.category, Work { name: name.clone(), home: Home::Here { retention, partition, senders } });
        let publishing = requests.iter().filter(|posting| posting.kept.is_none() || home.category == ServiceKind::Stream).filter_map(|posting| posting.database.as_ref());
        for source in publishing.filter(|&source| source != target).sorted_unstable().dedup() {
            databases.get_mut(source).into_iter().for_each(|(kind, ..)| add_work(kind, home.category, Work { name: name.clone(), home: Home::There(home.app.id.clone()) }));
        }
    }
    let direct = needs.filter_map(|(app, key, request, replicas)| {
        let (owner, kind) = match request {
            Request::Bucket(Bucket { name, public, expire, lock }) =>
                (name.as_ref().map_or_else(|| requesting(app, key), |name| Owner::Backend { name: name.clone() }), ShareKind::Bucket(BucketPolicy { public: *public, expire: *expire, lock: *lock })),
            Request::Cache | Request::Kv => (requesting(app, key), ShareKind::Prefix),
            Request::Identity(identity) => (requesting(app, key), ShareKind::Identity(identity.clone())),
            Request::Postgres(_) | Request::Queue(_) | Request::Receive(_) | Request::Stream(_) | Request::Process(_) => return None,
        };
        Some(((ServiceKind::from(request), owner), (kind, replicas)))
    });
    let direct = grouped::<_, _, Vec<_>>(direct.map(|(share, held)| (share, [held]))).into_iter().filter_map(|((category, owner), held)| {
        let replicas = held.iter().map(|(_, replicas)| *replicas).fold(0, usize::saturating_add);
        Some((category, owner, held.into_iter().next()?.0, replicas))
    });
    let databases = databases.into_iter().map(|(owner, (kind, replicas, category))| (category, owner, kind, replicas));
    let shares = iter::chain(direct, databases).map(|(category, owner, kind, replicas)| {
        let served = interface(category).instance.map_or(category, |(served, _)| served);
        let spelling = spelled(&owner, served);
        (category, Share { owner, kind, spelling, replicas })
    });
    let shares = shares.collect::<BTreeSet<_>>();
    let forced = shares.iter().flat_map(|(category, Share { owner, kind, spelling, .. })| {
        let stated = interface(interface(*category).instance.map_or(*category, |(served, _)| served));
        let long = |named: &Owner, limit| Site::from(Subject::Owner(named.clone())).refuse(format!("its name at the server passes {limit} characters"));
        let past = stated.limit.filter(|&limit| spelling.len() > limit).map(|limit| long(owner, limit));
        let reserved = stated.reserves_name(spelling).then(|| Site::from(Subject::Owner(owner.clone())).refuse(format!("a server reserves the name `{spelling}`")));
        let senders = kind.homed().flat_map(|(_, senders)| senders.keys()).filter(|sender| spelled(sender, ServiceKind::RelationalDatabase).len() > MAX_IDENTIFIER_LENGTH);
        past.into_iter().chain(reserved).chain(senders.map(|sender| long(sender, MAX_IDENTIFIER_LENGTH))).collect_vec()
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
