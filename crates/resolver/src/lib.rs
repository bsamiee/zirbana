//! Model to resources: defaults, forms, placement, refusals; pure.
//!
//! `local` and each named environment resolve through one path: `kept` keeps their containers and daemons, by Docker and by the supervisor of
//! their host, on the machine each lands on, and `requested` gives the share of each request of their apps. `local` lands everything on this
//! computer, and a named environment on its machines or at a vendor, by the form each category takes there.

#![feature(deref_patterns, type_changing_struct_update)]

use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEVec, nev};
use zirbana_catalog::{Category, MAX_IDENTIFIER_LENGTH, Member, UNINSTALLABLE, interface, major};
use zirbana_document::{App, Bucket, Container, Daemon, Document, Environment, Hosting, Part, Queue, Request, Route, Scheduling, Scope, Serve, Target, Zone};
use zirbana_types::Supervisor::{Docker, Launchd, Systemd};
use zirbana_types::{Attempts, By, Field, Id, Kind, Lifetime, Name, Owner, ProcessReference, Ready, Refusal, Restart, Signal, Start, Stop, Subject, Supervisor};

/// Operating system of this computer, which decides the supervisor of its daemons.
#[derive(Debug, Clone, Copy)]
pub enum Os {
    Macos,
    Linux,
}

/// What an environment runs: each container and daemon as stated with its `keep` and its machine resolved, and each instance the requests of its
/// apps derive or its writer states.
///
/// `local` holds each machine as stated, which is none, and a named environment the machine each lands on. A daemon's `env`, `cwd`, and `user`
/// stay as stated, and the supervisor driver writes a `PATH`, a folder, and a user of the host where they state none (decision 391).
#[derive(Debug, PartialEq, Eq)]
pub struct Resources<On = Option<Id<{ Kind::Machine }>>, P = ()> {
    pub containers: Vec<Container<Keep, On>>,
    pub daemons: Vec<Daemon<Keep, Scope, On>>,
    pub instances: Vec<Instance<P>>,
}

/// How a container, a daemon, an instance, or an app process is kept: its start and restart by what is kept, and what it states of the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keep {
    pub start: Start,
    pub restart: Restart,
    pub attempts: Attempts,
    /// Probe or word that makes it ready, where none makes it ready once started.
    pub ready: Option<Ready>,
    pub stop: Stop,
}

/// A running part, one per category and member the requests of the apps derive where no writer states one, holding each share placed on it.
///
/// `local` is `'machine'` (DESIGN 07.3), so each of its instances takes its member's `machine` form on this computer, and `P` holds what a named
/// environment decides beside: the instance a writer states, and its form.
#[derive(Debug, PartialEq, Eq)]
pub struct Instance<P = ()> {
    pub category: Category,
    pub member: Member,
    pub shares: Vec<Share>,
    pub placed: P,
}

/// What one request receives inside an instance, by the share kind of its category.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Share {
    /// A database, creating its own extensions.
    Database {
        owner: Owner,
        extensions: BTreeSet<String>,
    },
    Bucket {
        owner: Owner,
    },
    /// A key prefix of a cache.
    Prefix {
        owner: Owner,
    },
    Queue {
        owner: Owner,
    },
    Stream {
        owner: Owner,
    },
}

/// An instance of a named environment: its writer's, by its identity, or the one its requests derive, and the form it takes.
#[derive(Debug, PartialEq, Eq)]
pub struct Placed {
    pub id: Option<Id<{ Kind::Instance }>>,
    pub form: Form,
}

/// The form an instance takes (DESIGN 05): its member's image in a container on a machine, kept as a part is, or a vendor's service.
#[derive(Debug, PartialEq, Eq)]
pub enum Form {
    Machine { on: Id<{ Kind::Machine }>, keep: Keep },
    Vendor(zirbana_document::Form),
}

/// An app process of a named environment, its replicas on the machines its place rows name or on its environment's own, kept as an app process is.
#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub process: ProcessReference,
    pub on: BTreeSet<Id<{ Kind::Machine }>>,
    pub keep: Keep,
}

/// What a named environment runs, and where: its resources on its machines, each process of its apps, and each route, stated or derived.
#[derive(Debug, PartialEq, Eq)]
pub struct Placement {
    pub resources: Resources<Id<{ Kind::Machine }>, Placed>,
    pub processes: Vec<Run>,
    pub routes: Vec<Route>,
}

/// Resolves `local` on this computer, each field left out at its default and each request of an app a share of a derived instance.
///
/// Every refusal is joined: a value a supervisor cannot honor, an extension no instance can install, and a name past its limit.
pub fn resolved(document: &Document, system: Os) -> Result<Resources, NEVec<Refusal>> {
    let supervisor = match system {
        Os::Macos => Launchd,
        Os::Linux => Systemd,
    };
    let (containers, daemons) = document.local.as_ref().map_or((&[][..], &[][..]), |local| (&local.containers, &local.daemons));
    // A daemon of `local` runs under its user's supervisor unless it states the system's (DESIGN 08.3), and every thing on this computer.
    let (containers, daemons, kept) = kept(containers, daemons, supervisor, Scope::User, |_, on| Ok(on.cloned()));
    let (placed, requested) = requested(&document.apps.iter().collect::<Vec<_>>());
    NEVec::try_from_vec(iter::chain(kept, requested).collect()).map_or(Ok(()), Err)?;
    // One instance per category and member the shares land on, each holding its shares.
    let held = placed.into_iter().fold(BTreeMap::<_, Vec<_>>::new(), |mut held, (category, share)| {
        held.entry(interface(category).instance).or_default().push(share);
        held
    });
    let instances = held.into_iter().map(|((category, member), shares)| Instance { category, member, shares, placed: () }).collect();
    Ok(Resources { containers, daemons, instances })
}

/// Resolves each named environment: the form each category takes, the machine each thing lands on, each default its writer leaves to what a
/// thing is and where it runs, and each route derived.
///
/// Every refusal of every environment is joined. A stated `'cluster'` is refused until the cluster step (decision 156), beside the rules that
/// read no cluster: `servers` it leaves out over several machines (decision 165), and two forms or members of one category (decision 164).
#[expect(clippy::too_many_lines, reason = "Each rule of placement reads the form and the machine the ones before it decide, and Rasm's `single_reader` refuses a helper of one reader")]
pub fn placed(document: &Document) -> Result<BTreeMap<Id<{ Kind::Environment }>, Placement>, NEVec<Refusal>> {
    use zirbana_document::Form as Vendor;
    let Document { schema: _, backend: _, account, local: _, apps, environments } = document;
    // The category each vendor's form offers, and each member value its category with the catalog's member (decision 168).
    let offered = |form: Vendor| match form {
        Vendor::Backblaze | Vendor::Cloudflare => Category::ObjectStorage,
    };
    let membered = |stated: zirbana_document::Member| match stated {
        zirbana_document::Member::Rustfs => (Category::ObjectStorage, Member::Rustfs),
    };
    // Each vendor form whose vendor a value of the document names (decision 170).
    let bucket = |bucket: &Bucket| match bucket {
        Bucket::Backblaze(_) => Vendor::Backblaze,
        Bucket::Cloudflare(_) => Vendor::Cloudflare,
    };
    let accounted = account.iter().flat_map(|account| account.store.iter().map(bucket).chain(account.zones.iter().map(|Zone::Cloudflare(_)| Vendor::Cloudflare)));
    let vendors = accounted.chain(environments.iter().flat_map(|environment| environment.backup.iter().map(bucket).chain(environment.forms.iter().copied()))).collect::<BTreeSet<_>>();
    let zones = account.iter().flat_map(|account| account.zones.iter().map(|Zone::Cloudflare(zone)| &zone.id)).collect::<Vec<_>>();
    let web = Name::try_new("web").map_err(|refusal| nev![refusal])?;
    let each = |environment: &Environment| -> Result<Placement, NEVec<Refusal>> {
        let within = Subject::from(&environment.id);
        let (several, cluster) = (environment.machines.len() > 1, environment.scheduling == Some(Scheduling::Cluster));
        let unhonored = |subject: &Subject, field, by| Refusal::Unhonored { subject: subject.clone(), field, by };
        // Two forms or two members of one category, one refusal per field, however many repeat (decision 164).
        let twice = |categories: Vec<Category>| categories.len() > categories.iter().collect::<BTreeSet<_>>().len();
        let rules = [
            (cluster && several && environment.servers.is_none(), Field::Servers, By::Several),
            (!cluster && several && environment.on.is_none(), Field::On, By::Several),
            (twice(environment.forms.iter().copied().map(offered).collect()), Field::Forms, By::Twice),
            (twice(environment.members.iter().map(|stated| membered(*stated).0).collect()), Field::Members, By::Twice),
        ];
        let broken = rules.into_iter().filter_map(|(broken, field, by)| broken.then(|| unhonored(&within, field, by))).collect::<Vec<_>>();
        // Nothing lands under a cluster before the cluster step, and the rules that read where a thing lands wait for it.
        if cluster {
            return Err(NEVec::from((unhonored(&within, Field::Scheduling, By::Cluster), broken)));
        }
        // The machine a thing lands on: its own, its environment's, or its environment's one, refused by name where it holds none and by its
        // environment alone where it holds several and names none of them (decisions 163 and 166).
        let implied = match (&environment.on, environment.machines.as_slice()) {
            (Some(on), _) => Some(on),
            (None, [one]) => Some(&one.id),
            (None, _) => None,
        };
        let machine = |subject: &Subject, stated: Option<&Id<{ Kind::Machine }>>| stated.or(implied).cloned().ok_or_else(|| (!several).then(|| unhonored(subject, Field::Machines, By::NoMachine)));
        let (containers, daemons, kept) = kept(&environment.containers, &environment.daemons, Systemd, Scope::System, machine);
        let runs = apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|runs| runs.contains(&app.id))).collect::<Vec<_>>();
        let (shares, requested) = requested(&runs);
        // The member that serves a category, its catalog default unless `members` names another, and the vendor's form a category takes: a value
        // of `forms`, or under `hosting: 'vendor'` the one vendor of the backend that offers it, where none is its member's own (decision 110).
        let serving = |category: Category| {
            let named = environment.members.iter().map(|stated| membered(*stated)).find(|(of, _)| *of == category);
            (category, named.map_or_else(|| interface(category).instance.1, |(_, member)| member))
        };
        let form = |category: Category| match (environment.forms.iter().find(|form| offered(**form) == category), environment.hosting) {
            (Some(form), Some(Hosting::SelfHosted | Hosting::Vendor) | None) => Ok(Some(*form)),
            (None, Some(Hosting::Vendor)) => match &vendors.iter().filter(|form| offered(**form) == category).collect::<Vec<_>>() {
                [one] => Ok(Some(**one)),
                [] => Err(By::NoVendor),
                [_, _, ..] => Err(By::Vendors),
            },
            (None, Some(Hosting::SelfHosted) | None) => Ok(None),
        };
        // Whether a writer's instance takes a share by its `serves`: its owner's app, its shared name, or an app that passes that name (decision 153).
        let taken = |instance: &zirbana_document::Instance, share: &Share| {
            instance.serves.iter().flatten().any(|serve| match (serve, owner(share)) {
                (Serve::App(app), Owner::App { app: of, key: _ }) => app == of,
                (Serve::Shared(name), Owner::Backend { name: of }) => name == of,
                (Serve::App(app), Owner::Backend { name: of }) =>
                    runs.iter().any(|run| run.id == *app && run.needs.values().any(|request| matches!(request, Request::Queue(Queue { name: Some(name), retention: _ }) if name == of))),
                (Serve::Shared(_), Owner::App { app: _, key: _ }) => false,
            })
        };
        let part = |part: Part| match part {
            Part::Postgres => Category::RelationalDatabase,
            Part::Bucket => Category::ObjectStorage,
            Part::Cache => Category::Cache,
            Part::Stream => Category::Stream,
        };
        // Each share on the writer's instance of its category and member that takes it, else on the one that states no `serves`, else on the
        // instance its requests derive, one per category and member (decisions 109 and 154).
        let written = environment.instances.iter().map(|instance| (serving(part(instance.part)), Some(instance))).collect::<Vec<_>>();
        let mut landed = shares.into_iter().fold(BTreeMap::<_, Vec<_>>::new(), |mut landed, (category, share)| {
            let at = serving(interface(category).instance.0);
            let of = written.iter().filter(|(key, _)| *key == at).filter_map(|(_, instance)| *instance).collect::<Vec<_>>();
            let chosen = of.iter().find(|instance| taken(instance, &share)).or_else(|| of.iter().find(|instance| instance.serves.is_none()));
            landed.entry((at, chosen.map(|instance| &instance.id))).or_default().push(share);
            landed
        });
        let derived = landed.keys().filter(|(_, id)| id.is_none()).map(|(key, _)| (*key, None)).collect::<Vec<_>>();
        let instances = written.iter().copied().chain(derived).map(|((category, member), stated)| {
            let held = landed.remove(&((category, member), stated.map(|instance| &instance.id))).unwrap_or_default();
            // A writer's instance is named by its identity, and a derived one by each request it holds.
            let subjects = stated.map_or_else(|| held.iter().map(|share| Subject::Owner(owner(share).clone())).collect(), |instance| vec![Subject::from(&instance.id)]);
            let refused = |field: Field, by: By| subjects.iter().map(move |subject| unhonored(subject, field.clone(), by)).collect::<Vec<_>>();
            let major = stated.and_then(|instance| instance.major).filter(|stated| major(member) != Ok(*stated));
            let mut faults = major.map_or_else(Vec::new, |_| refused(Field::Major, By::Catalog));
            let form = match form(category) {
                Err(by) => {
                    faults.extend(refused(Field::Hosting, by));
                    None
                }
                Ok(Some(vendor)) => {
                    faults.extend(stated.filter(|instance| instance.keep != zirbana_types::Keep::default()).map_or_else(Vec::new, |_| refused(Field::Keep, By::Hosted)));
                    Some(Form::Vendor(vendor))
                }
                Ok(None) => {
                    // A part self-hosted in a container is kept at boot, always (DESIGN 08.2 kept thing 05).
                    let keep = keep(stated.map_or_else(zirbana_types::Keep::default, |instance| instance.keep.clone()), Start::Boot, Restart::Always);
                    faults.extend(subjects.iter().flat_map(|subject| unhonored_by(subject, Docker, &keep, None)));
                    let on = stated.and_then(|instance| instance.on.as_ref()).or(implied);
                    faults.extend(on.is_none().then(|| refused(Field::Machines, By::NoMachine)).filter(|_| !several).into_iter().flatten());
                    on.map(|on| Form::Machine { on: on.clone(), keep })
                }
            };
            (form.map(|form| Instance { category, member, shares: held, placed: Placed { id: stated.map(|instance| instance.id.clone()), form } }).ok_or(None), faults)
        });
        let (instances, refusals) = split(instances, iter::chain(broken, kept).chain(requested).collect());
        // Each route a writer states, and the one an app with one process that has a port derives under an account of one zone (decision 176).
        let derivable = runs.iter().filter_map(|app| {
            let ported = app.processes.iter().filter(|(_, process)| process.port.is_some()).collect::<Vec<_>>();
            let ([zone], [(name, _)]) = (zones.as_slice(), ported.as_slice()) else { return None };
            Some(Route { zone: (*zone).clone(), target: Target::Process(ProcessReference { app: app.id.clone(), process: (*name).clone() }), subdomain: None, path: None })
        });
        let routes = environment.routes.iter().cloned().chain(derivable.filter(|route| !environment.routes.contains(route))).collect::<Vec<_>>();
        // Each process of each app that runs here, the implied `web` of an app of no processes among them, on the machines its place rows name or
        // on its environment's own, kept as an app process is (DESIGN 08.2 kept thing 06), and a routed one on two machines refused (decision 40).
        let rows = runs.iter().flat_map(|app| {
            let declared = app.processes.iter().map(|(name, process)| (name.clone(), process.port, process.keep.clone())).collect::<Vec<_>>();
            let rows = if declared.is_empty() { vec![(web.clone(), None, zirbana_types::Keep::default())] } else { declared };
            rows.into_iter().map(|(process, port, stated)| (ProcessReference { app: app.id.clone(), process }, port, stated))
        });
        let processes = rows.map(|(reference, port, stated)| {
            let subject = Subject::Process(reference.clone());
            let keep = keep(stated, Start::Boot, Restart::Always);
            let mut faults = unhonored_by(&subject, Docker, &keep, port).collect::<Vec<_>>();
            let placed = environment.place.iter().filter(|row| row.process == reference).map(|row| row.machine.clone()).collect::<BTreeSet<_>>();
            let on = if placed.is_empty() { machine(&subject, None).map(|on| BTreeSet::from([on])) } else { Ok(placed) };
            let reached = on.as_ref().is_ok_and(|on| on.len() > 1) && routes.iter().any(|route| route.target == Target::Process(reference.clone()));
            faults.extend(reached.then(|| unhonored(&subject, Field::Place, By::Routed)));
            (on.map(|on| Run { process: reference, on, keep }), faults)
        });
        let (processes, mut refusals) = split(processes, refusals);
        // Parts and processes on two machines reach each other over the account's private network, refused with none (decision 44).
        let parts = instances.iter().filter_map(|instance| match &instance.placed.form {
            Form::Machine { on, keep: _ } => Some(on),
            Form::Vendor(_) => None,
        });
        let machines = parts.chain(processes.iter().flat_map(|run| &run.on)).collect::<BTreeSet<_>>();
        refusals.extend((machines.len() > 1 && account.as_ref().is_none_or(|account| account.network.is_none())).then(|| unhonored(&within, Field::Machines, By::NoNetwork)));
        NEVec::try_from_vec(refusals).map_or(Ok(Placement { resources: Resources { containers, daemons, instances }, processes, routes }), Err)
    };
    let placed = environments.iter().map(|environment| (each(environment).map(|placement| (environment.id.clone(), placement)).map_err(Some), Vec::new()));
    let (placed, refused) = split(placed, Vec::new());
    NEVec::try_from_vec(refused.into_iter().flat_map(NEVec::into_iter).collect()).map_or_else(|| Ok(placed.into_iter().collect()), Err)
}

/// Each thing kept where it lands, beside every refusal: those `refused` held before, each thing's own, and each refusal of where it lands.
fn split<T, R>(kept: impl Iterator<Item = (Result<T, Option<R>>, Vec<R>)>, refused: Vec<R>) -> (Vec<T>, Vec<R>) {
    kept.fold((Vec::new(), refused), |(mut kept, mut refused), (thing, refusals)| {
        refused.extend(refusals);
        match thing {
            Ok(thing) => kept.push(thing),
            Err(refusal) => refused.extend(refusal),
        }
        (kept, refused)
    })
}

/// The owner of a share, the request that names it.
const fn owner(share: &Share) -> &Owner {
    let (Share::Database { owner, extensions: _ } | Share::Bucket { owner } | Share::Prefix { owner } | Share::Queue { owner } | Share::Stream { owner }) = share;
    owner
}

/// `keep` as stated, its start and restart left out at the kept thing's own.
fn keep(stated: zirbana_types::Keep, start: Start, restart: Restart) -> Keep {
    Keep { start: stated.start.unwrap_or(start), restart: stated.restart.unwrap_or(restart), attempts: stated.attempts, ready: stated.ready, stop: stated.stop }
}

/// Each field of a kept thing's `keep` that its supervisor refuses, read beside the `port` of its row, by DESIGN 08.2: Docker takes a count of
/// attempts under `on-failure` alone (`research/this-computer.md` 04.04) and counts a health check's time in nanoseconds a create body holds below
/// 2^53 (decision 359), and a request that names no port goes to its row's `port`, which no daemon or instance states (decision 224).
fn unhonored_by(subject: &Subject, supervisor: Supervisor, keep: &Keep, port: Option<NonZero<u16>>) -> impl Iterator<Item = Refusal> {
    const KEEP: [(Field, &[Supervisor], fn(&Keep, Option<NonZero<u16>>) -> bool); 8] = [
        (Field::Start, &[Docker], |keep, _| keep.start == Start::Login),
        (Field::Start, &[Docker], |keep, _| keep.start == Start::Boot && keep.restart != Restart::Always),
        (Field::Attempts, &[Docker], |keep, _| matches!(keep.attempts, Attempts::Count(_)) && keep.restart != Restart::OnFailure),
        (Field::Attempts, &[Launchd], |keep, _| matches!(keep.attempts, Attempts::Count(_))),
        (Field::Ready, &[Docker, Launchd], |keep, _| matches!(keep.ready, Some(Ready::Notify))),
        (Field::Ready, &[Docker, Launchd, Systemd], |keep, port| matches!(&keep.ready, Some(Ready::Http(probe)) if probe.http.port.or(port).is_none())),
        (Field::Within, &[Docker], |keep, _| matches!(&keep.ready, Some(Ready::Exec(probe)) if probe.within.as_ref().as_nanos() >= 1 << 53)),
        (Field::Signal, &[Launchd], |keep, _| keep.stop.signal.is_some_and(|signal| signal != Signal::Term)),
    ];
    let fields = KEEP.into_iter().filter(move |(_, refusing, rule)| refusing.contains(&supervisor) && rule(keep, port));
    fields.map(move |(field, _, _)| Refusal::Unhonored { subject: subject.clone(), field, by: By::Supervisor(supervisor) })
}

/// The containers and daemons of one environment, each kept by Docker or by `supervisor` with each `keep` field it leaves out at its kept thing's
/// own, each daemon under `scope` where it states none, and each on the machine `on` lands it on, beside each refusal of a supervisor or of `on`.
///
/// A daemon starts at its user's login under user scope and with its computer under system scope (DESIGN 08.2 kept thing 01), and a declared
/// container is kept as section 08.2 keeps one, an ephemeral one as it keeps a sandbox (decision 112).
#[expect(clippy::type_complexity, reason = "The three parts of one environment's keeping, which `resolved` and `placed` each take apart")]
fn kept<On>(
    containers: &[Container],
    daemons: &[Daemon],
    supervisor: Supervisor,
    scope: Scope,
    on: impl Fn(&Subject, Option<&Id<{ Kind::Machine }>>) -> Result<On, Option<Refusal>>,
) -> (Vec<Container<Keep, On>>, Vec<Daemon<Keep, Scope, On>>, Vec<Refusal>) {
    // A field of a daemon its supervisor refuses by more than `keep`, by DESIGN 08.2 and 08.3: launchd decides boot by the scope, and a system's
    // supervisor starts nothing at a login.
    const DAEMON: [(Field, &[Supervisor], fn(&Daemon<Keep, Scope, Option<Id<{ Kind::Machine }>>>) -> bool); 6] = [
        (Field::Start, &[Launchd], |daemon| daemon.keep.start == Start::Boot && daemon.scope == Scope::User),
        (Field::Start, &[Launchd, Systemd], |daemon| daemon.keep.start == Start::Login && daemon.scope == Scope::System),
        (Field::Memory, &[Launchd], |daemon| daemon.limits.memory.is_some()),
        (Field::Cpus, &[Launchd], |daemon| daemon.limits.cpus.is_some()),
        (Field::After, &[Launchd], |daemon| !daemon.after.is_empty()),
        (Field::User, &[Launchd, Systemd], |daemon| daemon.scope == Scope::User && daemon.user.is_some()),
    ];
    let containers = containers.iter().cloned().map(|stated| {
        let (start, restart) = match stated.lifetime {
            Lifetime::Ephemeral => (Start::Manual, Restart::Never),
            Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
        };
        let subject = Subject::from(&stated.id);
        let container = Container { keep: keep(stated.keep, start, restart), ..stated };
        let refused = unhonored_by(&subject, Docker, &container.keep, container.port).collect::<Vec<_>>();
        (on(&subject, container.on.as_ref()).map(|on| Container { on, ..container }), refused)
    });
    let daemons = daemons.iter().cloned().map(|stated| {
        let scope = stated.scope.unwrap_or(scope);
        let start = match scope {
            Scope::User => Start::Login,
            Scope::System => Start::Boot,
        };
        let subject = Subject::from(&stated.id);
        let daemon = Daemon { keep: keep(stated.keep, start, Restart::OnFailure), scope, ..stated };
        let beyond = DAEMON.into_iter().filter(|(_, refusing, rule)| refusing.contains(&supervisor) && rule(&daemon)).map(|(field, _, _)| field);
        let refused = unhonored_by(&subject, supervisor, &daemon.keep, None).chain(beyond.map(|field| Refusal::Unhonored { subject: subject.clone(), field, by: By::Supervisor(supervisor) }));
        let refused = refused.collect::<Vec<_>>();
        (on(&subject, daemon.on.as_ref()).map(|on| Daemon { on, ..daemon }), refused)
    });
    let (containers, refused) = split(containers, Vec::new());
    let (daemons, refused) = split(daemons, refused);
    (containers, daemons, refused)
}

/// Each request of `apps` as the category of its share and that share, a named queue once however many apps pass it, beside each refusal a share
/// forces: an extension PostgreSQL 19 cannot install, a name past its member's limit, and a named queue's request whose login role is spelled
/// from its own owner text, where a private queue's owner text is its queue's name, which pgmq holds shorter (decisions 273 and 282).
fn requested(apps: &[&App]) -> (BTreeSet<(Category, Share)>, Vec<Refusal>) {
    let (placed, roles) = apps
        .iter()
        .flat_map(|app| {
            app.needs.iter().map(move |(key, request)| {
                let owner = Owner::App { app: app.id.clone(), key: key.clone() };
                let (share, role) = match request {
                    Request::Postgres(postgres) => (Share::Database { owner, extensions: postgres.extensions.iter().cloned().collect() }, None),
                    Request::Bucket => (Share::Bucket { owner }, None),
                    Request::Cache => (Share::Prefix { owner }, None),
                    Request::Stream => (Share::Stream { owner }, None),
                    Request::Queue(Queue { name: None, retention: _ }) => (Share::Queue { owner }, None),
                    Request::Queue(Queue { name: Some(name), retention: _ }) => (Share::Queue { owner: Owner::Backend { name: name.clone() } }, Some(owner)),
                };
                ((Category::from(request), share), role)
            })
        })
        .unzip::<_, _, BTreeSet<_>, Vec<_>>();
    let roles = roles.into_iter().flatten().filter(|owner| owner.to_string().len() > MAX_IDENTIFIER_LENGTH);
    let roles = roles.map(|owner| Refusal::Unhonored { subject: Subject::Owner(owner), field: Field::Name, by: By::Limit(MAX_IDENTIFIER_LENGTH) });
    let forced = placed.iter().flat_map(|(category, share)| {
        let extensions = match share {
            Share::Database { owner: _, extensions } => Some(extensions),
            Share::Bucket { owner: _ } | Share::Prefix { owner: _ } | Share::Queue { owner: _ } | Share::Stream { owner: _ } => None,
        };
        let owner = owner(share);
        let uninstallable = extensions.into_iter().flatten().filter(|extension| UNINSTALLABLE.contains(&extension.as_str()));
        let uninstallable = uninstallable.map(|extension| (Field::Extension(extension.clone()), By::Postgres));
        let past = interface(*category).limit.filter(|limit| owner.to_string().len() > *limit).map(|limit| (Field::Name, By::Limit(limit)));
        uninstallable.chain(past).map(|(field, by)| Refusal::Unhonored { subject: Subject::Owner(owner.clone()), field, by })
    });
    let refused = forced.chain(roles).collect();
    (placed, refused)
}
