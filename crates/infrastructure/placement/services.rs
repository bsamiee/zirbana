use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::app::process::Once;
use zirbana::app::source::Source;
use zirbana::app::{App, check_sharing};
use zirbana::environment::Environment;
use zirbana::errors::{InvalidValue, Refusal, Site, Subject, grouped, repeated};
use zirbana::hosting::{Consumer, HostedService, Move, PlacementTarget, SelfHostedService, ServiceKind, WorkloadSelector};
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::provider::aws;
use zirbana::quantities::{Days, Duration, Size};
use zirbana::reference::{Id, Kind, Owner};
use zirbana::resource::Request;
use zirbana::resource::bucket::Bucket;
use zirbana::resource::identity::Identity;
use zirbana::resource::postgres::{Extension, InvalidSettings, Limits, Postgres, Setting, Structure};
use zirbana::resource::queue::{Queue, Receive};

use crate::catalog::{ServiceEngine, engines, interface, requirements};
use crate::placement::{Candidates, candidates};
use crate::postgres::{Installation, MAX_IDENTIFIER_LENGTH, POOLER};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INSTANCES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance<P = ServiceEngine> {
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
pub struct InstancePlacement<Machine = Id<{ Kind::Machine }>> {
    pub hosting: Hosting<Machine>,
    pub major: Option<NonZero<u16>>,
    pub r#move: Option<Move>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hosting<Machine = Id<{ Kind::Machine }>> {
    Machine { engine: ServiceEngine, on: Machine },
    Provider(HostedService),
}

pub trait ServicePlacement {
    fn engine(&self) -> Option<ServiceEngine>;

    fn provider(&self) -> Option<&HostedService>;

    fn shares_host(&self, other: &Self) -> bool;
}

impl ServicePlacement for ServiceEngine {
    fn engine(&self) -> Option<ServiceEngine> { Some(*self) }

    fn provider(&self) -> Option<&HostedService> { None }

    fn shares_host(&self, _other: &Self) -> bool { true }
}

impl<Machine: Eq> ServicePlacement for InstancePlacement<Machine> {
    fn engine(&self) -> Option<ServiceEngine> {
        match self.hosting {
            Hosting::Machine { engine, .. } => Some(engine),
            Hosting::Provider(_) => None,
        }
    }

    fn provider(&self) -> Option<&HostedService> {
        match &self.hosting {
            Hosting::Machine { .. } => None,
            Hosting::Provider(offering) => Some(offering),
        }
    }

    fn shares_host(&self, other: &Self) -> bool { matches!((&self.hosting, &other.hosting), (Hosting::Machine { on: left, .. }, Hosting::Machine { on: right, .. }) if left == right) }
}

impl<P: ServicePlacement> Instance<P> {
    pub fn postgres_installation(&self) -> Result<Option<Installation>, InvalidSettings> {
        (self.placed.engine() == Some(ServiceEngine::Postgres))
            .then(|| {
                Installation::requested(self.shares.iter().filter_map(|share| match &share.kind {
                    ShareKind::Database { extensions, .. } => Some((share.native_name.as_str(), extensions)),
                    _ => None,
                }))
            })
            .transpose()
    }
}

struct InstanceGroup<'definition> {
    kind: ServiceKind,
    engine: ServiceEngine,
    declaration: Option<&'definition zirbana::hosting::Instance>,
    shares: Vec<Share>,
}

impl InstanceGroup<'_> {
    fn site(&self, within: &Site) -> Site {
        match (self.declaration, self.shares.first()) {
            (Some(instance), _) => Site::from(&instance.id),
            (None, Some(share)) => Site::from(Subject::Owner(share.owner.clone())),
            (None, None) => within.clone(),
        }
    }

    fn machine_refusals(&self, at: &Site) -> impl Iterator<Item = Refusal> + use<> {
        let engine = self.engine;
        let version = self.declaration.and_then(|instance| instance.major).and_then(|major| {
            let pinned = crate::catalog::major(engine);
            (major != pinned).then(|| at.key("major").refuse(format!("{engine} {major} is unavailable. The catalog uses {pinned}")))
        });
        let unsupported = requirements(self.kind.server(), engine).is_none().then(|| at.clone().refuse(format!("self-hosted {engine} is unavailable")));
        version.into_iter().chain(unsupported)
    }

    fn into_instance<P>(self, at: Site, placement: Result<P, Refusal>, refusals: impl IntoIterator<Item = Refusal>) -> Result<Instance<P>, NEVec<Refusal>> {
        let category = self.kind.server();
        let identity = match self.declaration {
            Some(instance) => Ok(InstanceIdentity::Declared(instance.id.clone())),
            None => derived(category, self.shares.first().map(|share| &share.owner)).map(InstanceIdentity::Derived).map_err(|invalid| at.refuse(invalid.to_string())),
        };
        refusals
            .into_iter()
            .map(Err)
            .collect::<Validated<(), _>>()
            .map3(Validated::from(identity), Validated::from(placement), |(), identity, placed| Instance { identity, category, shares: self.shares, placed })
            .ok()
    }
}

// --- [SHARES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Share {
    pub owner: Owner,
    pub kind: ShareKind,
    pub native_name: String,
    pub replicas: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct BucketPolicy {
    pub public: bool,
    pub expire: Option<Days>,
    pub lock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct MessageBinding {
    pub name: Owner,
    pub delivery: DeliveryMode,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeliveryMode {
    Stored { retention: Duration, partition: Option<NonZero<u32>>, size: Option<Size>, senders: BTreeMap<Owner, usize> },
    Forwarded(Id<{ Kind::App }>),
}

struct Posting<'app> {
    app: &'app App,
    category: ServiceKind,
    request: Owner,
    database: Option<Owner>,
    kept: Option<(Duration, Option<NonZero<u32>>, Option<Size>)>,
    replicas: usize,
}

struct RequestedShare<'app> {
    kind: ServiceKind,
    share: Share,
    consumers: Vec<&'app Id<{ Kind::App }>>,
}

impl RequestedShare<'_> {
    fn standalone_queue(&self) -> Option<&Name> {
        (self.kind == ServiceKind::Queue).then_some(())?;
        self.share.kind.received_queues().find_map(|(queue, _)| match queue {
            Owner::Backend { name } => Some(name),
            Owner::App { .. } => None,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INSTANCES]

fn pooler(category: ServiceKind, name: &str) -> Option<String> { (category == ServiceKind::RelationalDatabase).then(|| format!("{name}-{POOLER}")) }

fn derived(category: ServiceKind, owner: Option<&Owner>) -> Result<Name, InvalidValue> {
    let service = crate::catalog::instance(category);
    let Some(owner) = owner else { return Ok(service) };
    let claim = match owner {
        Owner::App { app, key } => format!("app-{}-{}", app.name(), key.as_ref().replace('_', "-").to_ascii_lowercase()),
        Owner::Backend { name } => format!("shared-{name}"),
    };
    Name::derived(&service, &claim, (category == ServiceKind::RelationalDatabase).then_some(POOLER))
}

pub(crate) fn collisions<P: ServicePlacement>(instances: &[Instance<P>], within: &Subject) -> Vec<Refusal> {
    let claims = instances.iter().flat_map(|instance| {
        let name = instance.name();
        let pooled = pooler(instance.category, name.as_ref()).filter(|_| instance.placed.engine().is_some());
        iter::once((name.to_string(), instance.site(within))).chain(pooled.map(|unit| (unit, instance.site(within))))
    });
    let shares = instances.iter().flat_map(|instance| {
        let namespace = match instance.placed.provider().filter(|_| instance.category == ServiceKind::ObjectStorage) {
            Some(HostedService::AwsObjectStorage(_)) => "Amazon S3".to_owned(),
            Some(HostedService::DigitaloceanSpaces(spaces)) => format!("DigitalOcean Spaces in {}", spaces.region),
            Some(offering) => offering.to_string(),
            None => format!("`{}`", instance.name()),
        };
        instance.shares.iter().map(move |share| ((namespace.clone(), &share.native_name), Site::from(Subject::Owner(share.owner.clone()))))
    });
    let reserved = instances.iter().filter(|instance| matches!(instance.placed.provider(), Some(HostedService::AwsObjectStorage(_)))).flat_map(|instance| {
        instance
            .shares
            .iter()
            .filter(|share| aws::reserves_bucket_name(&share.native_name))
            .map(|share| Site::from(Subject::Owner(share.owner.clone())).refuse(format!("Amazon S3 reserves the bucket name {} in its global namespace", share.native_name)))
    });
    let names = repeated(claims, |name| format!("another instance is named `{name}`"));
    let long = instances.iter().filter(|instance| instance.placed.engine().is_some()).filter_map(|instance| {
        let invalid = Name::try_new(pooler(instance.category, instance.name().as_ref())?).err()?;
        Some(instance.site(within).refuse(invalid.to_string()))
    });
    long.chain(reserved).chain(names).chain(repeated(shares, |(namespace, native_name)| format!("another resource is named `{native_name}` at {namespace}"))).collect()
}

#[must_use]
pub fn hosted_service<'scope>(document: &'scope Document, environment: &'scope Environment, category: ServiceKind) -> Option<&'scope HostedService> {
    iter::chain(&environment.hosted, &document.hosted).find(|offering| offering.serves() == category)
}

pub(crate) fn front<P>(machine: Option<&Name>, placed: impl FnOnce(ServiceEngine) -> P) -> Result<Option<Instance<P>>, Refusal> {
    interface(ServiceKind::ReverseProxy)
        .instance
        .map(|(category, engine)| {
            let base = crate::catalog::instance(category);
            let name = machine.map_or_else(|| Ok(base.clone()), |machine| Name::derived(&base, machine.as_ref(), None))?;
            Ok(Instance { identity: InstanceIdentity::Derived(name), category, shares: Vec::new(), placed: placed(engine) })
        })
        .transpose()
}

pub(crate) fn duplicate_self_hosted_services(within: &Site, members: &[SelfHostedService]) -> Vec<Refusal> {
    let list = within.key("selfHosted");
    let kinds = members.iter().enumerate().flat_map(|(index, &engine)| engines(engine).map(move |(kind, _)| (kind, index)));
    repeated(kinds.map(|(kind, index)| (kind, list.index(index))), |kind| format!("more than one engine serves {kind}"))
}

fn instance_groups<'definition>(
    requested: Vec<RequestedShare<'_>>,
    members: &[SelfHostedService],
    declared: &'definition [zirbana::hosting::Instance],
    within: &Site,
) -> (Vec<InstanceGroup<'definition>>, Vec<Refusal>) {
    let at = |index| within.key("instances").index(index).key("serves");
    let declarations = declared.iter().enumerate();
    let defaults = grouped::<_, _, Vec<_>>(declarations.clone().filter(|(_, instance)| instance.serves.is_none()).map(|(index, instance)| (ServiceKind::from(instance.service), [index])));
    let duplicate_defaults = defaults.iter().flat_map(|(kind, indices)| indices.iter().skip(1).map(move |&index| at(index).refuse(format!("another {kind} instance has no `serves` list"))));
    let queues = requested.iter().filter_map(RequestedShare::standalone_queue).collect::<BTreeSet<_>>();
    let invalid_queues = declarations.clone().filter_map(|(index, instance)| {
        let reason = instance.serves.iter().flatten().find_map(|serve| match serve {
            Consumer::Queue(name) if ServiceKind::from(instance.service) != ServiceKind::RelationalDatabase => Some(format!("queue `{name}` needs a PostgreSQL instance")),
            Consumer::Queue(name) if !queues.contains(name) => Some(format!("choose the receiving app to place queue `{name}` with its database")),
            _ => None,
        });
        reason.map(|reason| at(index).refuse(reason))
    });
    let mut refusals = duplicate_defaults.chain(invalid_queues).collect_vec();
    let claims = declarations.clone().flat_map(|(index, instance)| instance.serves.iter().flatten().map(move |serve| (index, ServiceKind::from(instance.service), serve)));
    let applications = grouped::<_, _, Vec<_>>(claims.clone().filter_map(|(index, kind, serve)| match serve {
        Consumer::App(app) => Some(((kind, app), [index])),
        Consumer::Queue(_) => None,
    }));
    let named_queues = grouped::<_, _, Vec<_>>(claims.filter_map(|(index, kind, serve)| match serve {
        Consumer::Queue(name) if kind == ServiceKind::RelationalDatabase => Some((name, [index])),
        _ => None,
    }));
    let assignments = requested.into_iter().map(|request| {
        let kind = request.kind;
        let server = kind.server();
        let applications = &applications;
        let serving = |category| request.consumers.iter().flat_map(move |app| applications.get(&(category, *app)).into_iter().flatten().copied());
        let exact = serving(kind).collect_vec();
        let fallback = (exact.is_empty() && kind != server).then(|| serving(server)).into_iter().flatten();
        let queue = request.standalone_queue().and_then(|name| named_queues.get(name)).into_iter().flatten().copied();
        let selected = exact.into_iter().chain(fallback).chain(queue).collect::<BTreeSet<_>>();
        let index = selected
            .into_iter()
            .at_most_one()
            .map_err(|choices| Refusal { related: choices.map(at).collect(), ..Site::from(Subject::Owner(request.share.owner.clone())).refuse("more than one instance serves it") })?;
        let default = |category| defaults.get(&category).and_then(|indices| indices.first()).copied();
        Ok((index.or_else(|| default(kind).or_else(|| default(server))), request))
    });
    let (assigned, conflicts): (Vec<_>, Vec<_>) = assignments.partition_result();
    refusals.extend(conflicts);
    let (assigned, derived): (Vec<_>, Vec<_>) = assigned.into_iter().partition_map(|(index, RequestedShare { kind, share, .. })| match index {
        Some(index) => itertools::Either::Left((index, [share])),
        None => itertools::Either::Right((kind, None, vec![share])),
    });
    let mut assigned_shares = grouped::<_, _, Vec<_>>(assigned);
    let explicit = declarations.map(|(index, instance)| (instance.service.into(), Some(instance), assigned_shares.remove(&index).unwrap_or_default()));
    let groups = derived
        .into_iter()
        .chain(explicit)
        .filter_map(|(kind, declaration, shares)| {
            let server = kind.server();
            let engine =
                members.iter().copied().flat_map(engines).find_map(|(category, engine)| (category == server).then_some(engine)).or_else(|| interface(server).instance.map(|(_, engine)| engine))?;
            Some(InstanceGroup { kind, engine, declaration, shares })
        })
        .sorted_by_key(|group| (group.kind.server(), group.engine, group.declaration.map(|instance| &instance.id)))
        .collect();
    (groups, refusals)
}

pub(crate) fn local_instances(document: &Document) -> (Vec<Instance>, Vec<Refusal>) {
    let root = Site::from(Subject::Local);
    let local = &document.local;
    let (requests, request_refusals) = requested(&document.apps, &root.subject, |app| connection_copies(app.processes().map(|(_, process)| (&process.once, 1))));
    let (groups, assignment_refusals) = instance_groups(requests, &local.self_hosted, &local.instances, &root);
    let (instances, placement_refusals): (Vec<_>, Vec<_>) = groups
        .into_iter()
        .map(|group| {
            let at = group.site(&root);
            let refusals = group.machine_refusals(&at);
            let engine = group.engine;
            group.into_instance(at, Ok(engine), refusals)
        })
        .partition_result();
    (instances, request_refusals.into_iter().chain(assignment_refusals).chain(placement_refusals.into_iter().flatten()).collect())
}

pub(crate) fn instances<'app>(
    document: &Document,
    environment: &Environment,
    apps: impl IntoIterator<Item = &'app App>,
    weight: impl Fn(&App) -> usize,
) -> (Vec<Instance<InstancePlacement<Candidates>>>, Vec<Refusal>) {
    let root = Site::from(&environment.id);
    let stated_form = |category| hosted_service(document, environment, category);
    let (requests, request_refusals) = requested(apps, &root.subject, weight);
    let (groups, assignment_refusals) = instance_groups(requests, &environment.self_hosted, &environment.instances, &root);
    let rows = root.key("place");
    let placements = environment.place.iter().enumerate();
    let parts = grouped::<_, _, Vec<_>>(placements.clone().filter_map(|(index, row)| match row.workload {
        WorkloadSelector::Service(part) => Some((ServiceKind::from(part), [(rows.index(index), row)])),
        _ => None,
    }));
    let named = grouped::<_, _, Vec<_>>(placements.filter_map(|(index, row)| match &row.workload {
        WorkloadSelector::Instance(id) => Some((id, [(rows.index(index), row)])),
        _ => None,
    }));
    let placed = groups.into_iter().map(|group| {
        let at = group.site(&root);
        let category = group.kind.server();
        let declaration = group.declaration;
        let exact = declaration.and_then(|instance| named.get(&instance.id));
        let general = declaration.is_none_or(|instance| instance.serves.is_none()).then(|| parts.get(&group.kind).or_else(|| parts.get(&category))).flatten();
        let matching = exact.into_iter().chain(general).flatten().map(|(site, row)| (site, *row));
        let row = match matching.collect_vec().as_slice() {
            [] => None,
            [row] => Some(*row),
            [(first, _), rest @ ..] => {
                let related = rest.iter().map(|(site, _)| (*site).clone()).collect();
                return (None, Err(NEVec::new(Refusal { related, ..(*first).clone().refuse(format!("{} is placed more than once", at.subject)) })));
            }
        };
        let hosted = match row.and_then(|(_, row)| row.on.as_ref()) {
            Some(PlacementTarget::Hosted(offering)) => Some(offering),
            Some(PlacementTarget::Machines(_)) => None,
            None => stated_form(category),
        };
        let copies = row.filter(|(_, row)| hosted.is_some() && row.replicas.is_some_and(|count| count.get() > 1)).map(|(site, _)| site.key("replicas").refuse("a hosted service keeps its own copies"));
        let machine_refusals = hosted.is_none().then(|| group.machine_refusals(&at)).into_iter().flatten();
        let engine = group.engine;
        let (used, placement) = match hosted {
            Some(offering) => (None, Ok(Hosting::Provider(offering.clone()))),
            None => (Some((category, engine)), candidates(environment, &at.subject, row, 1).map(|on| Hosting::Machine { engine, on })),
        };
        let major = declaration.and_then(|instance| instance.major);
        let r#move = declaration.and_then(|instance| instance.r#move);
        (used, group.into_instance(at, placement.map(|offering| InstancePlacement { hosting: offering, major, r#move }), machine_refusals.chain(copies)))
    });
    let (used_engines, outcomes): (Vec<_>, Vec<_>) = placed.unzip();
    let (instances, placement_refusals): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_result();
    let list = root.key("selfHosted");
    let used_engines = used_engines.into_iter().flatten().collect::<BTreeSet<_>>();
    let replaced = environment.self_hosted.iter().enumerate().filter(|(_, engine)| !engines(**engine).any(|engine| used_engines.contains(&engine))).filter_map(|(index, engine)| {
        let hosted = |kind| instances.iter().filter(|instance| instance.category == kind).find_map(|instance| instance.placed.provider()).or_else(|| stated_form(kind));
        let offering = engines(*engine).find_map(|(kind, _)| hosted(kind))?;
        Some(list.index(index).refuse(format!("{offering} serves in its place")))
    });
    let refusals = request_refusals.into_iter().chain(assignment_refusals).chain(placement_refusals.into_iter().flatten()).chain(replaced).collect();
    (instances, refusals)
}

// --- [SHARES]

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

fn requested<'app>(apps: impl IntoIterator<Item = &'app App>, within: &Subject, weight: impl Fn(&App) -> usize) -> (Vec<RequestedShare<'app>>, Vec<Refusal>) {
    let apps = apps.into_iter().collect_vec();
    let conflicts = check_sharing(apps.iter().copied(), within);
    let needs = apps.iter().flat_map(|&app| {
        let replicas = if matches!(app.source, Source::Files(_)) { 0 } else { weight(app) };
        app.resources.iter().map(move |(key, request)| (app, key, request, replicas))
    });
    let requesting = |app: &App, key: &Key| Owner::App { app: app.id.clone(), key: key.clone() };
    let postings = needs.clone().filter_map(|(app, key, request, replicas)| {
        let (work, kept) = match request {
            Request::Stream(stream) => (requesting(app, key), Some((stream.retention, stream.partition, stream.size))),
            Request::Queue(Queue::Private { retention, .. }) => (requesting(app, key), Some((*retention, None, None))),
            Request::Queue(Queue::Named { queue, .. }) => (Owner::Backend { name: queue.name.clone() }, None),
            Request::Receive(Receive { queue, .. }) => (Owner::Backend { name: queue.name.clone() }, Some((queue.retention, None, None))),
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
            Some((requesting(app, key), (kind, replicas, ServiceKind::RelationalDatabase, &app.id)))
        }
        _ => None,
    });
    let mut databases = databases.collect::<BTreeMap<_, _>>();
    for (name, requests) in grouped::<_, _, Vec<_>>(postings) {
        let Some((receiver, (retention, partition, size))) = requests.iter().find_map(|posting| Some((posting, posting.kept?))) else { continue };
        let target = match receiver.category {
            ServiceKind::Stream => &receiver.request,
            _ => receiver.database.as_ref().unwrap_or(&receiver.request),
        };
        let senders = requests.iter().filter(|posting| posting.database.is_none() && posting.kept.is_none()).map(|posting| (posting.request.clone(), posting.replicas)).collect();
        let attached = databases.entry(target.clone()).or_insert_with(|| (empty(), receiver.replicas, receiver.category, &receiver.app.id));
        add_message(&mut attached.0, receiver.category, MessageBinding { name: name.clone(), delivery: DeliveryMode::Stored { retention, partition, size, senders } });
        let publishing = requests.iter().filter(|posting| posting.kept.is_none() || receiver.category == ServiceKind::Stream).filter_map(|posting| posting.database.as_ref());
        for source in publishing.filter(|&source| source != target).sorted_unstable().dedup() {
            databases
                .get_mut(source)
                .into_iter()
                .for_each(|(kind, ..)| add_message(kind, receiver.category, MessageBinding { name: name.clone(), delivery: DeliveryMode::Forwarded(receiver.app.id.clone()) }));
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
        Some(((ServiceKind::from(request), owner), [(kind, replicas, &app.id)]))
    });
    let direct = grouped::<_, _, Vec<_>>(direct).into_iter().filter_map(|((category, owner), requests)| {
        let replicas = requests.iter().map(|(_, replicas, _)| *replicas).fold(0, usize::saturating_add);
        let consumers = requests.iter().map(|(.., app)| *app).collect();
        Some((category, owner, requests.into_iter().next()?.0, replicas, consumers))
    });
    let databases = databases.into_iter().map(|(owner, (kind, replicas, category, app))| (category, owner, kind, replicas, vec![app]));
    let shares = iter::chain(direct, databases)
        .map(|(category, owner, kind, replicas, consumers)| {
            let native_name = resource_name(&owner, category.server());
            RequestedShare { kind: category, share: Share { owner, kind, native_name, replicas }, consumers }
        })
        .sorted_by(|left, right| (left.kind, &left.share.owner).cmp(&(right.kind, &right.share.owner)))
        .collect_vec();
    let forced = shares.iter().flat_map(|RequestedShare { kind: category, share: Share { owner, kind, native_name, .. }, .. }| {
        let stated = interface(category.server());
        let long = |named: &Owner, limit| Site::from(Subject::Owner(named.clone())).refuse(format!("its name at the server passes {limit} characters"));
        let past = stated.limit.filter(|&limit| native_name.len() > limit).map(|limit| long(owner, limit));
        let senders = kind.received_queues().flat_map(|(_, senders)| senders.keys()).filter(|sender| resource_name(sender, ServiceKind::RelationalDatabase).len() > MAX_IDENTIFIER_LENGTH);
        past.into_iter().chain(senders.map(|sender| long(sender, MAX_IDENTIFIER_LENGTH))).collect_vec()
    });
    let refused = conflicts.into_iter().chain(refused).chain(forced).collect();
    (shares, refused)
}

fn add_message(database: &mut ShareKind, category: ServiceKind, work: MessageBinding) {
    match (database, category) {
        (ShareKind::Database { queues, .. }, ServiceKind::Queue) => _ = queues.insert(work),
        (ShareKind::Database { streams, .. }, ServiceKind::Stream) => _ = streams.insert(work),
        _ => {}
    }
}
