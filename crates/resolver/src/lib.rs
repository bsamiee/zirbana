//! Model to resources: defaults, forms, placement, refusals; pure.
//!
//! `local` and each named environment resolve through one path: `kept` keeps their containers and daemons, by Docker and by the supervisor of
//! their host, on the machine each lands on, `requested` gives the share of each request of their apps, and `landed` the instance each share sits
//! on. `local` lands everything on this computer, and a named environment on its machines or at a vendor, by the form each category takes there.

#![feature(deref_patterns, type_changing_struct_update)]

use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEVec, nev};
use zirbana_catalog::{Category, MAX_IDENTIFIER_LENGTH, Member, UNINSTALLABLE, interface, major};
use zirbana_document::{App, Bucket, Container, Daemon, Document, Environment, Hosting, Part, Queue, Request, Route, Scheduling, Scope, Serve, Target, Zone};
use zirbana_types::Supervisor::{Docker, Launchd, Systemd};
use zirbana_types::{Attempts, By, Field, Id, Kind, Lifetime, Name, Owner, ProcessReference, Ready, Refusal, Restart, Row, Signal, Start, Stop, Subject, Supervisor};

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
pub struct Resources<On = Option<Id<{ Kind::Machine }>>, P = Member> {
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
    /// A database, creating its own extensions.
    Database {
        extensions: BTreeSet<String>,
    },
    Bucket,
    /// A key prefix of a cache.
    Prefix,
    Queue,
    Stream,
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
/// Every refusal is joined: a value a supervisor cannot honor, an extension no instance can install, a name past its limit, and two processes that
/// state one port, since `exec` runs each on this computer, where one port holds one listener (decision 255).
pub fn resolved(document: &Document, system: Os) -> Result<Resources, NEVec<Refusal>> {
    let supervisor = match system {
        Os::Macos => Launchd,
        Os::Linux => Systemd,
    };
    let (containers, daemons) = document.local.as_ref().map_or((&[][..], &[][..]), |local| (&local.containers, &local.daemons));
    // A daemon of `local` runs under its user's supervisor unless it states the system's (DESIGN 08.3), and every thing on this computer.
    let (containers, daemons, mut refused) = kept(containers, daemons, supervisor, Scope::User, |_, on| Ok(on.cloned()));
    let (shares, requested) = requested(&document.apps);
    let instances = landed(shares, &[], &[], &[]).0.map(|((category, member), _, shares)| Instance { category, shares, placed: member }).collect();
    let ported = document
        .apps
        .iter()
        .flat_map(|app| app.processes.iter().filter_map(|(name, process)| Some((process.port?, Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() })))));
    let ported = ported.fold(BTreeMap::<_, BTreeSet<_>>::new(), |mut ported, (port, process)| {
        ported.entry(port).or_default().insert(process);
        ported
    });
    let collided = ported.into_iter().filter(|(_, by)| by.len() > 1).map(|(port, by)| Refusal::Duplicate { subject: Subject::Port(port), by });
    refused.extend(iter::chain(requested, collided));
    NEVec::try_from_vec(refused).map_or(Ok(Resources { containers, daemons, instances }), Err)
}

/// Resolves one named environment of a document, and every refusal of it joined.
///
/// It gives the form each category takes, the machine each thing lands on, each default its writer leaves to what a thing is and where it runs,
/// and each route derived. A stated `'cluster'` is refused until the cluster step (decision 156), beside the rules that read no cluster:
/// `servers` it leaves out over several machines (decision 165), two forms or members of one category (decision 164), its requests, and its
/// daemons, which stay units of systemd under a cluster (decision 37).
pub fn placed(document: &Document, environment: &Environment) -> Result<Placement, NEVec<Refusal>> {
    use zirbana_document::Form as Vendor;
    let Document { schema: _, backend: _, account, local: _, apps, environments } = document;
    // The category each vendor's form offers (decision 168), and each vendor form whose vendor a value of the document names (decision 170).
    let offered = |form: Vendor| match form {
        Vendor::Backblaze | Vendor::Cloudflare => Category::ObjectStorage,
    };
    let bucket = |bucket: &Bucket| match bucket {
        Bucket::Backblaze(_) => Vendor::Backblaze,
        Bucket::Cloudflare(_) => Vendor::Cloudflare,
    };
    let accounted = account.iter().flat_map(|account| account.store.iter().map(bucket).chain(account.zones.iter().map(|Zone::Cloudflare(_)| Vendor::Cloudflare)));
    let vendors = accounted.chain(environments.iter().flat_map(|other| other.backup.iter().map(bucket).chain(other.forms.iter().copied()))).collect::<BTreeSet<_>>();
    let within = Subject::from(&environment.id);
    let unhonored = |subject: &Subject, (field, by): (Field, By)| Refusal::Unhonored { subject: subject.clone(), field, by };
    let (several, cluster) = (environment.machines.len() > 1, environment.scheduling == Some(Scheduling::Cluster));
    // Two forms or two members of one category, one refusal per field, however many repeat (decision 164).
    let twice = |mut categories: &mut dyn Iterator<Item = Category>| {
        let mut seen = BTreeSet::new();
        !Iterator::all(&mut categories, |category| seen.insert(category))
    };
    let rules = [
        (cluster && several && environment.servers.is_none(), Field::Servers, By::Several),
        (!cluster && several && environment.on.is_none(), Field::On, By::Several),
        (twice(&mut environment.forms.iter().copied().map(offered)), Field::Forms, By::Twice),
        (twice(&mut environment.members.iter().map(|stated| membered(*stated).0)), Field::Members, By::Twice),
    ];
    let broken = rules.into_iter().filter(|(broken, _, _)| *broken).map(|(_, field, by)| unhonored(&within, (field, by)));
    let runs = |of: &Environment| apps.iter().filter(|app| of.apps.as_ref().is_none_or(|runs| runs.contains(&app.id))).collect::<Vec<_>>();
    let here = runs(environment);
    let (shares, requested) = requested(here.iter().copied());
    // Nothing lands under a cluster before the cluster step, and the rules that read where a thing lands wait for it.
    if cluster {
        let (_, _, daemons) = kept(&[], &environment.daemons, Systemd, Scope::System, |_, on| Ok(on.cloned()));
        return Err(NEVec::from((unhonored(&within, (Field::Scheduling, By::Cluster)), broken.chain(requested).chain(daemons).collect())));
    }
    // The machine a thing lands on: its own, its environment's, or its environment's one, refused by name where it holds none and by its
    // environment alone where it holds several and names none of them (decisions 163 and 166).
    let implied = match (&environment.on, &environment.machines) {
        (Some(on), _) => Some(on),
        (None, [one]) => Some(&one.id),
        (None, _) => None,
    };
    let machine = |subject: &Subject, stated: Option<&Id<{ Kind::Machine }>>| stated.or(implied).cloned().ok_or_else(|| (!several).then(|| unhonored(subject, (Field::Machines, By::NoMachine))));
    let (containers, daemons, kept) = kept(&environment.containers, &environment.daemons, Systemd, Scope::System, machine);
    let (landed, served) = landed(shares, &environment.members, &environment.instances, &here);
    // The vendor's form a category takes: a value of `forms`, or under `hosting: 'vendor'` the one vendor of the backend that offers it, where none
    // is its member's own (decision 110).
    let form = |category: Category| match (environment.forms.iter().find(|form| offered(**form) == category), environment.hosting) {
        (Some(form), Some(Hosting::SelfHosted | Hosting::Vendor) | None) => Ok(Some(*form)),
        (None, Some(Hosting::Vendor)) => match &vendors.iter().filter(|form| offered(**form) == category).collect::<Vec<_>>() {
            [one] => Ok(Some(**one)),
            [] => Err(By::NoVendor),
            [_, _, ..] => Err(By::Vendors),
        },
        (None, Some(Hosting::SelfHosted) | None) => Ok(None),
    };
    // Each instance in its form, a writer's named by its identity and a derived one by each request it holds: at a vendor's form, which lacks the
    // `keep`, `on`, and `major` of a self-hosted instance (decisions 169, 172, and 174), or in a container of its member on its machine, kept at
    // boot, always (DESIGN 08.2 kept thing 05), at the major its member's pin names.
    let instances = landed.map(|((category, member), stated, held)| {
        let subjects = stated.map_or_else(|| held.iter().map(|share| Subject::Owner(share.owner.clone())).collect(), |instance| vec![Subject::from(&instance.id)]);
        let (on, raised) = (stated.and_then(|instance| instance.on.as_ref()), stated.and_then(|instance| instance.major));
        let (form, faults) = match form(category) {
            Err(by) => (None, vec![(Field::Hosting, by)]),
            Ok(Some(vendor)) => {
                let tuned = stated.is_some_and(|instance| instance.keep != zirbana_types::Keep::default());
                let lacked = [(tuned, Field::Keep), (on.is_some(), Field::On), (raised.is_some(), Field::Major)];
                (Some(Form::Vendor(vendor)), lacked.into_iter().filter(|(lacks, _)| *lacks).map(|(_, field)| (field, By::Hosted)).collect())
            }
            Ok(None) => {
                let keep = keep(stated.map_or_else(zirbana_types::Keep::default, |instance| instance.keep.clone()), Start::Boot, Restart::Always);
                let on = on.or(implied);
                let older = raised.filter(|raised| major(member) != Ok(*raised)).map(|_| (Field::Major, By::Catalog));
                let unplaced = on.is_none().then_some((Field::Machines, By::NoMachine)).filter(|_| !several);
                let faults = iter::chain(older, unhonored_by(Docker, &keep, None)).chain(unplaced).collect();
                (on.map(|on| Form::Machine { member, on: on.clone(), keep }), faults)
            }
        };
        let refused = subjects.iter().flat_map(|subject| faults.iter().cloned().map(|fault| unhonored(subject, fault))).collect();
        (form.map(|form| Instance { category, shares: held, placed: Placed { id: stated.map(|instance| instance.id.clone()), form } }).ok_or(None), refused)
    });
    let (instances, placing) = split(instances);
    // Each route a writer states, and the one an app with one process that has a port derives under an account of one zone, where no stated route
    // answers its zone's apex (decision 176, SHAPE 03.5).
    let zones = account.iter().flat_map(|account| account.zones.iter().map(|Zone::Cloudflare(zone)| &zone.id)).collect::<Vec<_>>();
    let derive = |of: &Environment| {
        let derived = runs(of).into_iter().filter_map(|app| {
            let ported = app.processes.iter().filter(|(_, process)| process.port.is_some()).collect::<Vec<_>>();
            let ([zone], [(name, _)]) = (&zones, &ported) else { return None };
            Some(Route { zone: (*zone).clone(), target: Target::Process(ProcessReference { app: app.id.clone(), process: (*name).clone() }), subdomain: None, path: None })
        });
        derived.filter(|route| of.routes.iter().all(|stated| Subject::from(stated) != Subject::from(route))).collect::<Vec<_>>()
    };
    let derived = derive(environment);
    // A derived route answers one address of its backend, as check holds a stated one to (decision 161): two derived at one address, or one whose
    // zone and subdomain another environment routes, are refused as that address by each environment that routes it.
    let record = |route: &Route| Subject::from(Row::Route { zone: route.zone.clone(), subdomain: route.subdomain.clone(), path: None });
    let others = environments.iter().filter(|other| other.id != environment.id);
    let others = others.map(|other| (Subject::from(&other.id), iter::chain(other.routes.iter().map(record), derive(other).iter().map(record)).collect::<BTreeSet<_>>()));
    let others = others.collect::<Vec<_>>();
    let clashes = derived.iter().filter_map(|route| {
        let routing = others.iter().filter(|(_, records)| records.contains(&record(route))).map(|(other, _)| other.clone());
        let by = iter::once(within.clone()).chain(routing).collect::<BTreeSet<_>>();
        (by.len() > 1 || derived.iter().filter(|other| Subject::from(*other) == Subject::from(route)).nth(1).is_some()).then(|| (record(route), by))
    });
    let clashes = clashes.collect::<BTreeMap<_, _>>().into_iter().map(|(subject, by)| Refusal::Duplicate { subject, by });
    let routes = environment.routes.iter().cloned().chain(derived).collect::<Vec<_>>();
    // Each process of each app that runs here, the implied `web` of an app of no processes among them (decision 372), on the machines its place
    // rows name or on its environment's own, kept as an app process is (DESIGN 08.2 kept thing 06), and a routed one on two machines refused
    // (decision 40).
    let web = Name::try_new("web").map_err(|refusal| nev![refusal])?;
    let rows = here.iter().flat_map(|app| {
        let bare = app.processes.is_empty().then(|| (web.clone(), None, zirbana_types::Keep::default()));
        let declared = app.processes.iter().map(|(name, process)| (name.clone(), process.port, process.keep.clone()));
        iter::chain(bare, declared).map(|(process, port, stated)| (ProcessReference { app: app.id.clone(), process }, port, stated))
    });
    let processes = rows.map(|(reference, port, stated)| {
        let subject = Subject::Process(reference.clone());
        let keep = keep(stated, Start::Boot, Restart::Always);
        let placed = environment.place.iter().filter(|row| row.process == reference).map(|row| row.machine.clone()).collect::<BTreeSet<_>>();
        let on = if placed.is_empty() { machine(&subject, None).map(|on| BTreeSet::from([on])) } else { Ok(placed) };
        let reached = on.as_ref().is_ok_and(|on| on.len() > 1) && routes.iter().any(|route| matches!(&route.target, Target::Process(target) if *target == reference));
        let faults = unhonored_by(Docker, &keep, port).chain(reached.then_some((Field::Place, By::Routed)));
        let refused = faults.map(|fault| unhonored(&subject, fault)).collect();
        (on.map(|on| Run { process: reference, on, keep }), refused)
    });
    let (processes, running) = split(processes);
    // Parts and processes on two machines reach each other over the account's private network, refused with none (decision 44).
    let parts = instances.iter().filter_map(|instance| match &instance.placed.form {
        Form::Machine { member: _, on, keep: _ } => Some(on),
        Form::Vendor(_) => None,
    });
    let machines = parts.chain(processes.iter().flat_map(|run| &run.on)).collect::<BTreeSet<_>>();
    let unjoined = (machines.len() > 1 && account.as_ref().is_none_or(|account| account.network.is_none())).then(|| unhonored(&within, (Field::Machines, By::NoNetwork)));
    let refused = broken.chain(kept).chain(requested).chain(served).chain(placing).chain(clashes).chain(running).chain(unjoined).collect();
    NEVec::try_from_vec(refused).map_or(Ok(Placement { resources: Resources { containers, daemons, instances }, processes, routes }), Err)
}

/// Each thing kept where it lands, beside every refusal: each thing's own, and each refusal of where it lands.
fn split<T, R>(things: impl Iterator<Item = (Result<T, Option<R>>, Vec<R>)>) -> (Vec<T>, Vec<R>) {
    things.fold((Vec::new(), Vec::new()), |(mut kept, mut refused), (thing, refusals)| {
        refused.extend(refusals);
        match thing {
            Ok(thing) => kept.push(thing),
            Err(refusal) => refused.extend(refusal),
        }
        (kept, refused)
    })
}

/// The category a member value of `members` serves, with the catalog's member (decision 168).
const fn membered(stated: zirbana_document::Member) -> (Category, Member) {
    match stated {
        zirbana_document::Member::Rustfs => (Category::ObjectStorage, Member::Rustfs),
    }
}

/// `keep` as stated, its start and restart left out at the kept thing's own.
fn keep(stated: zirbana_types::Keep, start: Start, restart: Restart) -> Keep {
    Keep { start: stated.start.unwrap_or(start), restart: stated.restart.unwrap_or(restart), attempts: stated.attempts, ready: stated.ready, stop: stated.stop }
}

/// Each field of a kept thing's `keep` that its supervisor refuses, read beside the `port` of its row, by DESIGN 08.2: Docker takes a count of
/// attempts under `on-failure` alone (`research/this-computer.md` 04.04) and counts a health check's time in nanoseconds a create body holds below
/// 2^53 (decision 359), and a request that names no port goes to its row's `port`, which no daemon or instance states (decision 224).
fn unhonored_by(supervisor: Supervisor, keep: &Keep, port: Option<NonZero<u16>>) -> impl Iterator<Item = (Field, By)> {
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
    fields.map(move |(field, _, _)| (field, By::Supervisor(supervisor)))
}

/// The containers and daemons of one environment, each kept by Docker or by `supervisor` with each `keep` field it leaves out at its kept thing's
/// own, each daemon under `scope` where it states none, and each on the machine `on` lands it on, beside each refusal of a supervisor or of `on`.
///
/// A daemon starts at its user's login under user scope and with its computer under system scope (DESIGN 08.2 kept thing 01), and a declared
/// container is kept as section 08.2 keeps one, an ephemeral one as it keeps a sandbox (decision 112).
fn kept<On>(
    containers: &[Container],
    daemons: &[Daemon],
    supervisor: Supervisor,
    scope: Scope,
    on: impl Fn(&Subject, Option<&Id<{ Kind::Machine }>>) -> Result<On, Option<Refusal>>,
) -> (Vec<Container<Keep, On>>, Vec<Daemon<Keep, Scope, On>>, Vec<Refusal>) {
    // A field of a daemon its supervisor refuses by more than `keep`, by DESIGN 08.2 and 08.3: launchd decides boot by the scope, and a system's
    // supervisor starts nothing at a login.
    const DAEMON: [(Field, &[Supervisor], fn(&Daemon<Keep, Scope>) -> bool); 6] = [
        (Field::Start, &[Launchd], |daemon| daemon.keep.start == Start::Boot && daemon.scope == Scope::User),
        (Field::Start, &[Launchd, Systemd], |daemon| daemon.keep.start == Start::Login && daemon.scope == Scope::System),
        (Field::Memory, &[Launchd], |daemon| daemon.limits.memory.is_some()),
        (Field::Cpus, &[Launchd], |daemon| daemon.limits.cpus.is_some()),
        (Field::After, &[Launchd], |daemon| !daemon.after.is_empty()),
        (Field::User, &[Launchd, Systemd], |daemon| daemon.scope == Scope::User && daemon.user.is_some()),
    ];
    let unhonored = |subject: &Subject, faults: &mut dyn Iterator<Item = (Field, By)>| faults.map(|(field, by)| Refusal::Unhonored { subject: subject.clone(), field, by }).collect::<Vec<_>>();
    let containers = containers.iter().cloned().map(|stated| {
        let (start, restart) = match stated.lifetime {
            Lifetime::Ephemeral => (Start::Manual, Restart::Never),
            Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
        };
        let subject = Subject::from(&stated.id);
        let container = Container { keep: keep(stated.keep, start, restart), ..stated };
        let faults = unhonored(&subject, &mut unhonored_by(Docker, &container.keep, container.port));
        (on(&subject, container.on.as_ref()).map(|on| Container { on, ..container }), faults)
    });
    let daemons = daemons.iter().cloned().map(|stated| {
        let scope = stated.scope.unwrap_or(scope);
        let start = match scope {
            Scope::User => Start::Login,
            Scope::System => Start::Boot,
        };
        let subject = Subject::from(&stated.id);
        let daemon = Daemon { keep: keep(stated.keep, start, Restart::OnFailure), scope, ..stated };
        let beyond = DAEMON.into_iter().filter(|(_, refusing, rule)| refusing.contains(&supervisor) && rule(&daemon)).map(|(field, _, _)| (field, By::Supervisor(supervisor)));
        let faults = unhonored(&subject, &mut unhonored_by(supervisor, &daemon.keep, None).chain(beyond));
        (on(&subject, daemon.on.as_ref()).map(|on| Daemon { on, ..daemon }), faults)
    });
    let (containers, held) = split(containers);
    let (daemons, refused) = split(daemons);
    (containers, daemons, iter::chain(held, refused).collect())
}

/// Each share on the instance that holds it, in order of category and member with every writer's instance beside them: the writer's instance of
/// its category and member whose `serves` names its app or its shared name, else one naming an app that passes that name, else the first that
/// states no `serves`, else the instance its requests derive, one per category and member (decisions 109, 153, and 154).
///
/// A share two of a writer's instances take alike is refused by them, and so is a second instance of one member that states no `serves`, since
/// only a second instance states it (SHAPE 03.2).
fn landed<'environment>(
    shares: BTreeSet<(Category, Share)>,
    members: &[zirbana_document::Member],
    written: &'environment [zirbana_document::Instance],
    runs: &[&App],
) -> (impl Iterator<Item = ((Category, Member), Option<&'environment zirbana_document::Instance>, Vec<Share>)>, Vec<Refusal>) {
    // The member that serves a category, its catalog default unless `members` names another.
    let serving = |category: Category| members.iter().map(|stated| membered(*stated)).find(|(of, _)| *of == category).unwrap_or_else(|| interface(category).instance);
    let part = |part: Part| match part {
        Part::Postgres => Category::RelationalDatabase,
        Part::Bucket => Category::ObjectStorage,
        Part::Cache => Category::Cache,
        Part::Stream => Category::Stream,
    };
    let written = written.iter().map(|instance| (serving(part(instance.part)), instance)).collect::<Vec<_>>();
    let unserved = |index: usize| written.iter().take(index).filter(|(_, instance)| instance.serves.is_none());
    let second = written.iter().enumerate().filter(|(index, (key, instance))| instance.serves.is_none() && unserved(*index).any(|(earlier, _)| earlier == key));
    let second = second.map(|(_, (_, instance))| Refusal::Unhonored { subject: Subject::from(&instance.id), field: Field::Serves, by: By::Second });
    // Whether a writer's instance names a share in `serves` by its app or its shared name, and whether it names an app that passes that shared name.
    let named = |instance: &zirbana_document::Instance, owner: &Owner| {
        instance.serves.iter().flatten().any(|serve| match (serve, owner) {
            (Serve::App(app), Owner::App { app: of, key: _ }) => app == of,
            (Serve::Shared(name), Owner::Backend { name: of }) => name == of,
            (Serve::App(_), Owner::Backend { name: _ }) | (Serve::Shared(_), Owner::App { app: _, key: _ }) => false,
        })
    };
    let passed = |instance: &zirbana_document::Instance, owner: &Owner| {
        instance.serves.iter().flatten().any(|serve| match (serve, owner) {
            (Serve::App(app), Owner::Backend { name: of }) =>
                runs.iter().any(|run| run.id == *app && run.needs.values().any(|request| matches!(request, Request::Queue(Queue { name: Some(name), retention: _ }) if name == of))),
            (Serve::App(_), Owner::App { app: _, key: _ }) | (Serve::Shared(_), Owner::App { app: _, key: _ } | Owner::Backend { name: _ }) => false,
        })
    };
    let seeded = written.iter().map(|(key, instance)| ((*key, Some(&instance.id)), (Some(*instance), Vec::new()))).collect::<BTreeMap<_, _>>();
    let (held, refused) = shares.into_iter().fold((seeded, second.collect::<Vec<_>>()), |(mut held, mut refused), (category, share)| {
        let at = serving(interface(category).instance.0);
        let of = written.iter().filter(|(key, _)| *key == at).map(|(_, instance)| *instance);
        let naming = of.clone().filter(|instance| named(instance, &share.owner)).collect::<Vec<_>>();
        let taking = if naming.is_empty() { of.clone().filter(|instance| passed(instance, &share.owner)).collect() } else { naming };
        match &taking {
            [_, _, ..] => {
                let by = taking.iter().map(|instance| Subject::from(&instance.id)).collect();
                refused.push(Refusal::Duplicate { subject: Subject::Owner(share.owner), by });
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

/// Each request of `apps` as the category of its share and that share, a named queue once however many apps pass it, beside each refusal a share
/// forces: an extension PostgreSQL 19 cannot install, a name past its member's limit, and a named queue's request whose login role is spelled
/// from its own owner text, where a private queue's owner text is its queue's name, which pgmq holds shorter (decisions 111, 273, and 282).
fn requested<'app>(apps: impl IntoIterator<Item = &'app App>) -> (BTreeSet<(Category, Share)>, Vec<Refusal>) {
    let (placed, roles) = apps
        .into_iter()
        .flat_map(|app| {
            app.needs.iter().map(move |(key, request)| {
                let owner = Owner::App { app: app.id.clone(), key: key.clone() };
                let (kind, owner, role) = match request {
                    Request::Postgres(postgres) => (ShareKind::Database { extensions: postgres.extensions.iter().cloned().collect() }, owner, None),
                    Request::Bucket => (ShareKind::Bucket, owner, None),
                    Request::Cache => (ShareKind::Prefix, owner, None),
                    Request::Stream => (ShareKind::Stream, owner, None),
                    Request::Queue(Queue { name: None, retention: _ }) => (ShareKind::Queue, owner, None),
                    Request::Queue(Queue { name: Some(name), retention: _ }) => (ShareKind::Queue, Owner::Backend { name: name.clone() }, Some(owner)),
                };
                ((Category::from(request), Share { owner, kind }), role)
            })
        })
        .unzip::<_, _, BTreeSet<_>, Vec<_>>();
    let roles = roles.into_iter().flatten().filter(|owner| owner.to_string().len() > MAX_IDENTIFIER_LENGTH);
    let roles = roles.map(|owner| Refusal::Unhonored { subject: Subject::Owner(owner), field: Field::Name, by: By::Limit(MAX_IDENTIFIER_LENGTH) });
    let forced = placed.iter().flat_map(|(category, Share { owner, kind })| {
        let extensions = match kind {
            ShareKind::Database { extensions } => Some(extensions),
            ShareKind::Bucket | ShareKind::Prefix | ShareKind::Queue | ShareKind::Stream => None,
        };
        let uninstallable = extensions.into_iter().flatten().filter(|extension| UNINSTALLABLE.contains(&extension.as_str()));
        let uninstallable = uninstallable.map(|extension| (Field::Extension(extension.clone()), By::Postgres));
        let past = interface(*category).limit.filter(|limit| owner.to_string().len() > *limit).map(|limit| (Field::Name, By::Limit(limit)));
        uninstallable.chain(past).map(|(field, by)| Refusal::Unhonored { subject: Subject::Owner(owner.clone()), field, by })
    });
    let refused = forced.chain(roles).collect();
    (placed, refused)
}
