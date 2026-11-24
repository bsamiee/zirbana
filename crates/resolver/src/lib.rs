//! Model to resources: defaults, forms, placement, refusals; pure.

use std::collections::{BTreeMap, BTreeSet};

use bytesize::ByteSize;
use jiff::ToSpan as _;
use nonempty_collections::NEVec;
use zirbana_catalog::{Category, Interface, Member, Postgres, UNINSTALLABLE, interface};
use zirbana_document::{App, Binary, Document, Limits, Queue, Request, Scope};
use zirbana_types::{Attempts, Command, Duration, Field, Id, Kind, Lifetime, Owner, Ready, Refusal, Restart, Signal, Size, Start, Supervisor};

/// Operating system of this computer, which decides the supervisor of its daemons.
#[derive(Debug, Clone, Copy)]
pub enum System {
    Mac,
    Linux,
}

/// What `local` runs: each container and daemon with every default applied, and each instance the requests of the apps derive.
#[derive(Debug, PartialEq, Eq)]
pub struct Resources {
    pub containers: Vec<Container>,
    pub daemons: Vec<Daemon>,
    pub instances: Vec<Instance>,
}

/// A declared container with every default applied.
#[derive(Debug, PartialEq, Eq)]
pub struct Container {
    pub id: Id<{ Kind::Container }>,
    pub image: String,
    /// Program and arguments it runs in place of its image's own, where it states them.
    pub command: Option<Command>,
    pub env: BTreeMap<String, String>,
    pub lifetime: Lifetime,
    pub keep: Keep,
}

/// A declared daemon with every default applied but those of its host.
///
/// `env`, `cwd`, and `user` stay as stated, and the supervisor driver writes a `PATH`, a folder, and a user of the host where they state none
/// (DESIGN 08.3, rows 04 to 06).
#[derive(Debug, PartialEq, Eq)]
pub struct Daemon {
    pub id: Id<{ Kind::Daemon }>,
    pub command: Command,
    pub binary: Binary,
    pub scope: Scope,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<String>,
    pub user: Option<String>,
    pub limits: Limits,
    pub after: Vec<Id<{ Kind::Daemon }>>,
    /// Size at which its output file rotates.
    pub logs: Size,
    pub keep: Keep,
}

/// How a container or a daemon is kept, each field at its stated value or its default.
#[derive(Debug, PartialEq, Eq)]
pub struct Keep {
    pub start: Start,
    pub restart: Restart,
    pub attempts: Attempts,
    /// Probe or word that makes it ready, where none makes it ready once started.
    pub ready: Option<Ready>,
    pub stop: Stop,
}

/// How a kept thing is stopped: the signal sent first, and how long it may take to exit before it is killed.
#[derive(Debug, PartialEq, Eq)]
pub struct Stop {
    pub signal: Signal,
    pub within: Duration,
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
pub fn resolved(document: &Document, system: System) -> Result<Resources, NEVec<Refusal>> {
    // Each field of `keep` that a supervisor refuses, and the values it refuses, by DESIGN 08.2: Docker takes a count of attempts under
    // `on-failure` alone (`research/this-computer.md` 04[04]).
    const KEEP: [(Field, &[Supervisor], fn(&Keep) -> bool); 6] = [
        (Field::Start, &[Supervisor::Docker], |keep| keep.start == Start::Login),
        (Field::Start, &[Supervisor::Docker], |keep| keep.start == Start::Boot && keep.restart != Restart::Always),
        (Field::Attempts, &[Supervisor::Docker], |keep| matches!(keep.attempts, Attempts::Count(_)) && keep.restart != Restart::OnFailure),
        (Field::Attempts, &[Supervisor::Launchd], |keep| matches!(keep.attempts, Attempts::Count(_))),
        (Field::Ready, &[Supervisor::Docker, Supervisor::Launchd], |keep| matches!(keep.ready, Some(Ready::Notify))),
        (Field::Signal, &[Supervisor::Launchd], |keep| keep.stop.signal != Signal::Term),
    ];
    // Each field of a daemon that its supervisor refuses by more than `keep`, by DESIGN 08.2 and 08.3: launchd decides boot by the scope.
    const DAEMON: [(Field, &[Supervisor], fn(&Daemon) -> bool); 5] = [
        (Field::Start, &[Supervisor::Launchd], |daemon| daemon.keep.start == Start::Boot && daemon.scope == Scope::User),
        (Field::Memory, &[Supervisor::Launchd], |daemon| daemon.limits.memory.is_some()),
        (Field::Cpus, &[Supervisor::Launchd], |daemon| daemon.limits.cpus.is_some()),
        (Field::After, &[Supervisor::Launchd], |daemon| !daemon.after.is_empty()),
        (Field::User, &[Supervisor::Launchd, Supervisor::Systemd], |daemon| daemon.scope == Scope::User && daemon.user.is_some()),
    ];
    // A kept thing stops within 10 seconds (DESIGN 08.2[05]), and a daemon's output rotates at 50 MB (DESIGN 08.3[09]).
    let within = Duration::try_from(10.seconds()).map_err(NEVec::new)?;
    let max = Size::try_from(ByteSize::mb(50)).map_err(NEVec::new)?;
    let supervisor = match system {
        System::Mac => Supervisor::Launchd,
        System::Linux => Supervisor::Systemd,
    };
    // `keep` as stated, each field left out at its default: the kept thing's start and restart, no limit of attempts, ready once started,
    // and `TERM` within the time a kept thing is given to stop.
    let kept = |stated: Option<zirbana_types::Keep>, start, restart| {
        let stated = stated.unwrap_or_default();
        let stop = stated.stop.unwrap_or_default();
        Keep {
            start: stated.start.unwrap_or(start),
            restart: stated.restart.unwrap_or(restart),
            attempts: stated.attempts.unwrap_or(Attempts::Unlimited),
            ready: stated.ready,
            stop: Stop { signal: stop.signal.unwrap_or(Signal::Term), within: stop.within.unwrap_or(within) },
        }
    };
    let containers = document
        .local
        .iter()
        .flat_map(|local| local.containers.iter().cloned())
        .map(|stated| {
            let zirbana_document::Container { id, image, command, env, lifetime, keep } = stated;
            let lifetime = lifetime.unwrap_or(Lifetime::Stable);
            // A declared container is kept as section 08.2 keeps one, and an ephemeral one as it keeps a sandbox (DESIGN [112]).
            let (start, restart) = match lifetime {
                Lifetime::Ephemeral => (Start::Manual, Restart::Never),
                Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
            };
            Container { id, image, command, env, lifetime, keep: kept(keep, start, restart) }
        })
        .collect::<Vec<_>>();
    let daemons = document
        .local
        .iter()
        .flat_map(|local| local.daemons.iter().cloned())
        .map(|stated| {
            let zirbana_document::Daemon { id, command, binary, scope, env, cwd, user, limits, after, logs, keep } = stated;
            Daemon {
                id,
                command,
                binary: binary.unwrap_or(Binary::Present),
                scope: scope.unwrap_or(Scope::User),
                env,
                cwd,
                user,
                limits: limits.unwrap_or(Limits { memory: None, cpus: None, files: None }),
                after,
                logs: logs.and_then(|logs| logs.max).unwrap_or(max),
                keep: kept(keep, Start::Login, Restart::OnFailure),
            }
        })
        .collect::<Vec<_>>();
    let held = containers.iter().map(|container| (Kind::Container, &container.id.name, Supervisor::Docker, &container.keep, None));
    let held = held.chain(daemons.iter().map(|daemon| (Kind::Daemon, &daemon.id.name, supervisor, &daemon.keep, Some(daemon))));
    let unhonored = held.flat_map(|(kind, name, keeper, keep, daemon)| {
        let fields = KEEP.iter().filter(move |(_, refusing, rule)| refusing.contains(&keeper) && rule(keep)).map(|&(field, _, _)| field);
        let beyond = DAEMON.iter().filter(move |(_, refusing, rule)| refusing.contains(&keeper) && daemon.is_some_and(rule));
        let fields = fields.chain(beyond.map(|&(field, _, _)| field));
        fields.map(move |field| Refusal::Unhonored { kind, name: name.clone(), field, supervisor: keeper })
    });
    let (instances, forced) = instances(&document.apps);
    let refusals = unhonored.chain(forced).collect::<Vec<_>>();
    NEVec::try_from_vec(refusals).map_or(Ok(Resources { containers, daemons, instances }), Err)
}

/// One instance per category and member the requests of these apps land on, each holding its shares, beside each refusal a share forces:
/// an extension no instance can install, and a name past its member's limit.
fn instances(apps: &[App]) -> (Vec<Instance>, Vec<Refusal>) {
    // Each request as the category of its share and that share, a named queue once however many apps pass it.
    let placed = apps
        .iter()
        .flat_map(|app| {
            app.needs.iter().map(move |(key, request)| {
                let owner = Owner::App { app: app.id.clone(), key: key.clone() };
                match request {
                    Request::Postgres(Postgres { extensions, structure: _ }) => {
                        let extensions = extensions.iter().cloned().collect();
                        (Category::RelationalDatabase, Share::Database { owner, extensions })
                    }
                    Request::Bucket => (Category::ObjectStorage, Share::Bucket { owner }),
                    Request::Cache => (Category::Cache, Share::Prefix { owner }),
                    Request::Stream => (Category::Stream, Share::Stream { owner }),
                    Request::Queue => (Category::Queue, Share::Queue { owner }),
                    Request::Shared(Queue { name }) => (Category::Queue, Share::Queue { owner: Owner::Backend { name: name.clone() } }),
                }
            })
        })
        .collect::<BTreeSet<_>>();
    let (held, forced) = placed.into_iter().fold((BTreeMap::<_, Vec<_>>::new(), Vec::new()), |(mut held, mut forced), (category, share)| {
        let Interface { instance, limit, properties: _ } = interface(category);
        let (owner, extensions) = match &share {
            Share::Database { owner, extensions } => (owner, Some(extensions)),
            Share::Bucket { owner } | Share::Prefix { owner } | Share::Queue { owner } | Share::Stream { owner } => (owner, None),
        };
        let uninstallable = extensions.into_iter().flatten().filter(|extension| UNINSTALLABLE.contains(&extension.as_str()));
        forced.extend(uninstallable.map(|extension| Refusal::Extension { owner: owner.clone(), extension: extension.clone() }));
        forced.extend(limit.filter(|limit| owner.to_string().len() > *limit).map(|limit| Refusal::Share { owner: owner.clone(), limit }));
        held.entry(instance).or_default().push(share);
        (held, forced)
    });
    (held.into_iter().map(|((category, member), shares)| Instance { category, member, shares }).collect(), forced)
}
