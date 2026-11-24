//! Model to resources: defaults, forms, placement, refusals; pure.

use std::collections::{BTreeMap, BTreeSet};

use bytesize::ByteSize;
use jiff::ToSpan as _;
use nonempty_collections::NEVec;
use zirbana_catalog::{Category, Interface, Member, Postgres, UNINSTALLABLE, interface};
use zirbana_document::{Binary, Container, Daemon, Document, Logs, Queue, Request, Scope};
use zirbana_types::{Attempts, Duration, Field, Keep, Kind, Lifetime, Owner, Ready, Refusal, Restart, Signal, Size, Start, Stop, Supervisor};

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
/// One instance stands per category and member the requests land on. Every refusal is joined: a value a supervisor cannot honor, an extension no instance can install,
/// and a share's name past its member's limit.
pub fn resolved(document: &Document, system: System) -> Result<Resources, NEVec<Refusal>> {
    // Fields a supervisor cannot honor, by DESIGN 08.2 and 08.3: the field, the supervisors that refuse it, and the resolved values they refuse.
    const RELATION: [(Field, &[Supervisor], fn(&Keep, Option<&Daemon>) -> bool); 10] = [
        (Field::Start, &[Supervisor::Docker], |keep, _| keep.start == Some(Start::Login) || (keep.start == Some(Start::Boot) && keep.restart != Some(Restart::Always))),
        (Field::Start, &[Supervisor::Launchd], |keep, daemon| keep.start == Some(Start::Boot) && daemon.and_then(|daemon| daemon.scope) == Some(Scope::User)),
        (Field::Attempts, &[Supervisor::Docker], |keep, _| matches!((keep.attempts, keep.restart), (Some(Attempts::Count(_)), Some(Restart::Always)))),
        (Field::Attempts, &[Supervisor::Launchd], |keep, _| matches!(keep.attempts, Some(Attempts::Count(_)))),
        (Field::Ready, &[Supervisor::Docker, Supervisor::Launchd], |keep, _| matches!(keep.ready, Some(Ready::Notify))),
        (Field::Signal, &[Supervisor::Launchd], |keep, _| keep.stop.as_ref().and_then(|stop| stop.signal).is_some_and(|signal| signal != Signal::Term)),
        (Field::Memory, &[Supervisor::Launchd], |_, daemon| daemon.and_then(|daemon| daemon.limits.as_ref()).is_some_and(|limits| limits.memory.is_some())),
        (Field::Cpus, &[Supervisor::Launchd], |_, daemon| daemon.and_then(|daemon| daemon.limits.as_ref()).is_some_and(|limits| limits.cpus.is_some())),
        (Field::After, &[Supervisor::Launchd], |_, daemon| daemon.is_some_and(|daemon| !daemon.after.is_empty())),
        (Field::User, &[Supervisor::Launchd, Supervisor::Systemd], |_, daemon| daemon.is_some_and(|daemon| daemon.scope == Some(Scope::User) && daemon.user.is_some())),
    ];
    let (within, max) = Duration::try_from(10.seconds()).and_then(|within| Size::try_from(ByteSize::mb(50)).map(|max| (within, max))).map_err(NEVec::new)?;
    let supervisor = match system {
        System::Mac => Supervisor::Launchd,
        System::Linux => Supervisor::Systemd,
    };
    // `keep` as stated, each field left out at its default: the kept thing's start and restart, no limit of attempts, ready once started, `TERM` within 10 seconds.
    let kept = |stated: Option<Keep>, start: Start, restart: Restart| {
        let stated = stated.unwrap_or(Keep { start: None, restart: None, attempts: None, ready: None, stop: None });
        let stop = stated.stop.unwrap_or(Stop { signal: None, within: None });
        Keep {
            start: Some(stated.start.unwrap_or(start)),
            restart: Some(stated.restart.unwrap_or(restart)),
            attempts: Some(stated.attempts.unwrap_or(Attempts::Unlimited)),
            ready: stated.ready,
            stop: Some(Stop { signal: Some(stop.signal.unwrap_or(Signal::Term)), within: Some(stop.within.unwrap_or(within)) }),
        }
    };
    let containers = document
        .local
        .iter()
        .flat_map(|local| local.containers.iter().cloned())
        .map(|container| {
            let lifetime = container.lifetime.unwrap_or(Lifetime::Stable);
            let (start, restart) = match lifetime {
                Lifetime::Ephemeral => (Start::Manual, Restart::Never),
                Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
            };
            Container { lifetime: Some(lifetime), keep: Some(kept(container.keep, start, restart)), ..container }
        })
        .collect::<Vec<_>>();
    let daemons = document
        .local
        .iter()
        .flat_map(|local| local.daemons.iter().cloned())
        .map(|daemon| Daemon {
            binary: Some(daemon.binary.unwrap_or(Binary::Present)),
            scope: Some(daemon.scope.unwrap_or(Scope::User)),
            logs: Some(Logs { max: Some(daemon.logs.and_then(|logs| logs.max).unwrap_or(max)) }),
            keep: Some(kept(daemon.keep, Start::Login, Restart::OnFailure)),
            ..daemon
        })
        .collect::<Vec<_>>();
    // Each request as the category of its share and that share, a named queue once however many apps pass it.
    let placed = document
        .apps
        .iter()
        .flat_map(|app| {
            app.needs.iter().map(move |(key, request)| {
                let owner = Owner::App { app: app.id.clone(), key: key.clone() };
                match request {
                    Request::Postgres(Postgres { extensions, structure: _ }) => (Category::RelationalDatabase, Share::Database { owner, extensions: extensions.iter().cloned().collect() }),
                    Request::Bucket => (Category::ObjectStorage, Share::Bucket { owner }),
                    Request::Cache => (Category::Cache, Share::Prefix { owner }),
                    Request::Stream => (Category::Stream, Share::Stream { owner }),
                    Request::Queue => (Category::Queue, Share::Queue { owner }),
                    Request::Shared(Queue { name }) => (Category::Queue, Share::Queue { owner: Owner::Backend { name: name.clone() } }),
                }
            })
        })
        .collect::<BTreeSet<_>>();
    // Each share on the instance its category states, beside each refusal it forces: an extension no instance can install, and a name past its member's limit.
    let (held, forced) = placed.into_iter().fold((BTreeMap::<_, Vec<_>>::new(), Vec::new()), |(mut held, mut forced), (category, share)| {
        let Interface { instance, limit, properties: _ } = interface(category);
        let (owner, extensions) = match &share {
            Share::Database { owner, extensions } => (owner, Some(extensions)),
            Share::Bucket { owner } | Share::Prefix { owner } | Share::Queue { owner } | Share::Stream { owner } => (owner, None),
        };
        forced.extend(
            extensions.into_iter().flatten().filter(|extension| UNINSTALLABLE.contains(&extension.as_str())).map(|extension| Refusal::Extension { owner: owner.clone(), extension: extension.clone() }),
        );
        forced.extend(limit.filter(|limit| owner.to_string().len() > *limit).map(|limit| Refusal::Share { owner: owner.clone(), limit }));
        held.entry(instance).or_default().push(share);
        (held, forced)
    });
    let refusals = containers
        .iter()
        .map(|container| (Kind::Container, &container.id.name, Supervisor::Docker, container.keep.as_ref(), None))
        .chain(daemons.iter().map(|daemon| (Kind::Daemon, &daemon.id.name, supervisor, daemon.keep.as_ref(), Some(daemon))))
        .flat_map(|(kind, name, supervisor, keep, daemon)| {
            RELATION.iter().filter(move |(_, refusing, refused)| refusing.contains(&supervisor) && keep.is_some_and(|keep| refused(keep, daemon))).map(move |&(field, _, _)| Refusal::Unhonored {
                kind,
                name: name.clone(),
                field,
                supervisor,
            })
        })
        .chain(forced)
        .collect::<Vec<_>>();
    let instances = held.into_iter().map(|((category, member), shares)| Instance { category, member, shares }).collect();
    NEVec::try_from_vec(refusals).map_or(Ok(Resources { containers, daemons, instances }), Err)
}
