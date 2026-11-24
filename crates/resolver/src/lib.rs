//! Model to resources: defaults, forms, placement, refusals; pure.

#![feature(type_changing_struct_update)]

use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use zirbana_catalog::{Category, MAX_IDENTIFIER_LENGTH, Member, UNINSTALLABLE, interface};
use zirbana_document::{Container, Daemon, Document, Queue, Request, Scope};
use zirbana_types::Supervisor::{Docker, Launchd, Systemd};
use zirbana_types::{Attempts, By, ExecProbe, Field, Kind, Lifetime, Owner, Ready, Refusal, Restart, Signal, Start, Stop, Subject, Supervisor};

/// Operating system of this computer, which decides the supervisor of its daemons.
#[derive(Debug, Clone, Copy)]
pub enum Os {
    Macos,
    Linux,
}

/// What `local` runs: each container and daemon as stated with its `keep` resolved, and each instance the requests of the apps derive.
///
/// A daemon's `env`, `cwd`, and `user` stay as stated, and the supervisor driver writes a `PATH`, a folder, and a user of the host where they
/// state none (DESIGN 08.3, rows 04 to 06).
#[derive(Debug, PartialEq, Eq)]
pub struct Resources {
    pub containers: Vec<Container<Keep>>,
    pub daemons: Vec<Daemon<Keep, Scope>>,
    pub instances: Vec<Instance>,
}

/// How a container or a daemon is kept: its start and restart by what is kept, and what it states of the rest.
#[derive(Debug, PartialEq, Eq)]
pub struct Keep {
    pub start: Start,
    pub restart: Restart,
    pub attempts: Attempts,
    /// Probe or word that makes it ready, where none makes it ready once started.
    pub ready: Option<Ready>,
    pub stop: Stop,
}

/// A running part the requests of the apps derive, one per category and member, holding each share placed on it.
///
/// `local` is `'machine'` (DESIGN 07.3), so each instance takes its member's `machine` form and runs its member's pin.
#[derive(Debug, PartialEq, Eq)]
pub struct Instance {
    pub category: Category,
    pub member: Member,
    pub shares: Vec<Share>,
}

/// What one request receives inside an instance, by the share kind of its category.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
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

/// Resolves `local` on this computer, each field left out at its default and each request of an app a share of a derived instance.
///
/// Every refusal is joined: a value a supervisor cannot honor, an extension no instance can install, and a share's name past its member's limit.
pub fn resolved(document: &Document, system: Os) -> Result<Resources, NEVec<Refusal>> {
    // Each field of `keep` that a supervisor refuses, and the values it refuses, by DESIGN 08.2: Docker takes a count of attempts under
    // `on-failure` alone (`research/this-computer.md` 04[04]), and counts a health check's time in nanoseconds a create body holds below 2^53
    // (decision [359]), and no container or daemon states the port of a request that names none (decision [224]).
    const KEEP: [(Field, &[Supervisor], fn(&Keep) -> bool); 8] = [
        (Field::Start, &[Docker], |keep| keep.start == Start::Login),
        (Field::Start, &[Docker], |keep| keep.start == Start::Boot && keep.restart != Restart::Always),
        (Field::Attempts, &[Docker], |keep| matches!(keep.attempts, Attempts::Count(_)) && keep.restart != Restart::OnFailure),
        (Field::Attempts, &[Launchd], |keep| matches!(keep.attempts, Attempts::Count(_))),
        (Field::Ready, &[Docker, Launchd], |keep| matches!(keep.ready, Some(Ready::Notify))),
        (Field::Ready, &[Docker, Launchd, Systemd], |keep| matches!(&keep.ready, Some(Ready::Http(probe)) if probe.http.port.is_none())),
        (Field::Within, &[Docker], |keep| matches!(&keep.ready, Some(Ready::Exec(ExecProbe { exec: _, within })) if within.as_ref().as_nanos() >= 1 << 53)),
        (Field::Signal, &[Launchd], |keep| keep.stop.signal.is_some_and(|signal| signal != Signal::Term)),
    ];
    // Each field of a daemon that its supervisor refuses by more than `keep`, by DESIGN 08.2 and 08.3: launchd decides boot by the scope, and
    // a system's supervisor starts nothing at a login.
    const DAEMON: [(Field, &[Supervisor], fn(&Daemon<Keep, Scope>) -> bool); 6] = [
        (Field::Start, &[Launchd], |daemon| daemon.keep.start == Start::Boot && daemon.scope == Scope::User),
        (Field::Start, &[Launchd, Systemd], |daemon| daemon.keep.start == Start::Login && daemon.scope == Scope::System),
        (Field::Memory, &[Launchd], |daemon| daemon.limits.memory.is_some()),
        (Field::Cpus, &[Launchd], |daemon| daemon.limits.cpus.is_some()),
        (Field::After, &[Launchd], |daemon| !daemon.after.is_empty()),
        (Field::User, &[Launchd, Systemd], |daemon| daemon.scope == Scope::User && daemon.user.is_some()),
    ];
    let supervisor = match system {
        Os::Macos => Launchd,
        Os::Linux => Systemd,
    };
    // `keep` as stated, its start and restart left out at the kept thing's own.
    let kept = |stated: zirbana_types::Keep, start, restart| Keep {
        start: stated.start.unwrap_or(start),
        restart: stated.restart.unwrap_or(restart),
        attempts: stated.attempts,
        ready: stated.ready,
        stop: stated.stop,
    };
    let containers = document
        .local
        .iter()
        .flat_map(|local| local.containers.iter().cloned())
        .map(|stated| {
            // A declared container is kept as section 08.2 keeps one, and an ephemeral one as it keeps a sandbox (DESIGN [112]).
            let (start, restart) = match stated.lifetime {
                Lifetime::Ephemeral => (Start::Manual, Restart::Never),
                Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
            };
            Container { keep: kept(stated.keep, start, restart), ..stated }
        })
        .collect::<Vec<_>>();
    let daemons = document
        .local
        .iter()
        .flat_map(|local| local.daemons.iter().cloned())
        .map(|stated| {
            // A daemon of `local` runs under its user's supervisor unless it states the system's (DESIGN 08.3), and starts at its user's login under
            // user scope and with its computer under system scope (DESIGN 08.2 kept thing [01]).
            let scope = stated.scope.unwrap_or(Scope::User);
            let start = match scope {
                Scope::User => Start::Login,
                Scope::System => Start::Boot,
            };
            Daemon { keep: kept(stated.keep, start, Restart::OnFailure), scope, ..stated }
        })
        .collect::<Vec<_>>();
    let supervised = containers.iter().map(|container| (Kind::Container, &container.id.name, Docker, &container.keep, None));
    let supervised = supervised.chain(daemons.iter().map(|daemon| (Kind::Daemon, &daemon.id.name, supervisor, &daemon.keep, Some(daemon))));
    let unhonored = supervised.flat_map(|(kind, name, keeper, keep, daemon)| {
        let fields = KEEP.iter().filter(move |(_, refusing, rule)| refusing.contains(&keeper) && rule(keep)).map(|(field, _, _)| field);
        let beyond = DAEMON.iter().filter(move |(_, refusing, rule)| refusing.contains(&keeper) && daemon.is_some_and(rule));
        let fields = fields.chain(beyond.map(|(field, _, _)| field)).cloned();
        fields.map(move |field| Refusal::Unhonored { subject: Subject::Thing { kind, name: name.clone() }, field, by: By::Supervisor(keeper) })
    });
    // Each request of an app as the category of its share and that share, a named queue once however many apps pass it.
    let placed = document
        .apps
        .iter()
        .flat_map(|app| {
            app.needs.iter().map(move |(key, request)| {
                let owner = Owner::App { app: app.id.clone(), key: key.clone() };
                let share = match request {
                    Request::Postgres(postgres) => Share::Database { owner, extensions: postgres.extensions.iter().cloned().collect() },
                    Request::Bucket => Share::Bucket { owner },
                    Request::Cache => Share::Prefix { owner },
                    Request::Stream => Share::Stream { owner },
                    Request::Queue => Share::Queue { owner },
                    Request::Shared(Queue { name }) => Share::Queue { owner: Owner::Backend { name: name.clone() } },
                };
                (Category::from(request), share)
            })
        })
        .collect::<BTreeSet<_>>();
    // Each refusal a share forces: an extension PostgreSQL 19 cannot install, and a name past its member's limit.
    let forced = placed.iter().flat_map(|(category, share)| {
        let (owner, extensions) = match share {
            Share::Database { owner, extensions } => (owner, Some(extensions)),
            Share::Bucket { owner } | Share::Prefix { owner } | Share::Queue { owner } | Share::Stream { owner } => (owner, None),
        };
        let uninstallable = extensions.into_iter().flatten().filter(|extension| UNINSTALLABLE.contains(&extension.as_str()));
        let uninstallable = uninstallable.map(|extension| (Field::Extension(extension.clone()), By::Postgres));
        let past = interface(*category).limit.filter(|limit| owner.to_string().len() > *limit).map(|limit| (Field::Name, By::Limit(limit)));
        uninstallable.chain(past).map(|(field, by)| Refusal::Unhonored { subject: Subject::Owner(owner.clone()), field, by })
    });
    // A named queue's request takes a login role spelled from its own owner text, where a private queue's owner text is its queue's name, which pgmq
    // holds shorter (decisions [273] and [282]).
    let roles = document.apps.iter().flat_map(|app| {
        app.needs.iter().filter_map(move |(key, request)| match request {
            Request::Shared(_) => Some(Owner::App { app: app.id.clone(), key: key.clone() }).filter(|owner| owner.to_string().len() > MAX_IDENTIFIER_LENGTH),
            Request::Postgres(_) | Request::Bucket | Request::Cache | Request::Stream | Request::Queue => None,
        })
    });
    let roles = roles.map(|owner| Refusal::Unhonored { subject: Subject::Owner(owner), field: Field::Name, by: By::Limit(MAX_IDENTIFIER_LENGTH) });
    NEVec::try_from_vec(unhonored.chain(forced).chain(roles).collect()).map_or(Ok(()), Err)?;
    // One instance per category and member the shares land on, each holding its shares.
    let held = placed.into_iter().fold(BTreeMap::<_, Vec<_>>::new(), |mut held, (category, share)| {
        held.entry(interface(category).instance).or_default().push(share);
        held
    });
    let instances = held.into_iter().map(|((category, member), shares)| Instance { category, member, shares }).collect();
    Ok(Resources { containers, daemons, instances })
}
