//! Model to resources: defaults, forms, placement, refusals; pure.

use bytesize::ByteSize;
use jiff::ToSpan as _;
use nonempty_collections::NEVec;
use zirbana_types::{Attempts, Binary, Container, Daemon, Document, Duration, Field, Keep, Kind, Lifetime, Logs, Ready, Refusal, Restart, Scope, Signal, Size, Start, Stop, Supervisor};

/// Operating system of this computer, which decides the supervisor of its daemons.
#[derive(Debug, Clone, Copy)]
pub enum System {
    Mac,
    Linux,
}

/// What `local` runs, each container and daemon with every default applied.
#[derive(Debug, PartialEq, Eq)]
pub struct Resources {
    pub containers: Vec<Container>,
    pub daemons: Vec<Daemon>,
}

/// Resolves the containers and daemons of `local` on this computer: each field left out takes its default, and each value its supervisor cannot honor is refused.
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
        .collect::<Vec<_>>();
    NEVec::try_from_vec(refusals).map_or(Ok(Resources { containers, daemons }), Err)
}
