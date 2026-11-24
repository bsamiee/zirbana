//! Model to resources: defaults, forms, placement, refusals; pure.

use bytesize::ByteSize;
use jiff::ToSpan as _;
use nonempty_collections::NEVec;
use zirbana_catalog as _;
use zirbana_providers as _;
use zirbana_types::{Attempts, Binary, Container, Daemon, Document, Duration, Field, Keep, Lifetime, Logs, Ready, Refusal, Restart, Scope, Signal, Size, Start, Stop, Supervisor};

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
        (Field::Attempts, &[Supervisor::Docker], |keep, _| keep.attempts.is_some_and(|attempts| attempts != Attempts::Unlimited) && keep.restart == Some(Restart::Always)),
        (Field::Attempts, &[Supervisor::Launchd], |keep, _| keep.attempts.is_some_and(|attempts| attempts != Attempts::Unlimited)),
        (Field::Ready, &[Supervisor::Docker, Supervisor::Launchd], |keep, _| keep.ready == Some(Ready::Notify)),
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
    let kept = |stated: Option<&Keep>, (start, restart): (Start, Restart)| {
        let stop = stated.and_then(|keep| keep.stop.as_ref());
        Keep {
            start: Some(stated.and_then(|keep| keep.start).unwrap_or(start)),
            restart: Some(stated.and_then(|keep| keep.restart).unwrap_or(restart)),
            attempts: Some(stated.and_then(|keep| keep.attempts).unwrap_or(Attempts::Unlimited)),
            ready: stated.and_then(|keep| keep.ready.clone()),
            stop: Some(Stop { signal: Some(stop.and_then(|stop| stop.signal).unwrap_or(Signal::Term)), within: Some(stop.and_then(|stop| stop.within).unwrap_or(within)) }),
        }
    };
    let containers = document
        .local
        .iter()
        .flat_map(|local| &local.containers)
        .map(|container| {
            let lifetime = container.lifetime.clone().unwrap_or(Lifetime::Stable);
            let row = match lifetime {
                Lifetime::Ephemeral => (Start::Manual, Restart::Never),
                Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
            };
            Container { lifetime: Some(lifetime), keep: Some(kept(container.keep.as_ref(), row)), ..container.clone() }
        })
        .collect::<Vec<_>>();
    let daemons = document
        .local
        .iter()
        .flat_map(|local| &local.daemons)
        .map(|daemon| Daemon {
            binary: Some(daemon.binary.clone().unwrap_or(Binary::Present)),
            scope: Some(daemon.scope.unwrap_or(Scope::User)),
            logs: Some(Logs { max: Some(daemon.logs.as_ref().and_then(|logs| logs.max).unwrap_or(max)) }),
            keep: Some(kept(daemon.keep.as_ref(), (Start::Login, Restart::OnFailure))),
            ..daemon.clone()
        })
        .collect::<Vec<_>>();
    let refusals = RELATION
        .iter()
        .flat_map(|&(field, refusing, refused)| {
            let breaks = move |keep: Option<&Keep>, daemon: Option<&Daemon>, by| refusing.contains(&by) && keep.is_some_and(|keep| refused(keep, daemon));
            containers
                .iter()
                .filter(move |container| breaks(container.keep.as_ref(), None, Supervisor::Docker))
                .map(move |container| Refusal::Container { container: container.id.clone(), field, supervisor: Supervisor::Docker })
                .chain(daemons.iter().filter(move |daemon| breaks(daemon.keep.as_ref(), Some(daemon), supervisor)).map(move |daemon| Refusal::Daemon { daemon: daemon.id.clone(), field, supervisor }))
        })
        .collect::<Vec<_>>();
    NEVec::try_from_vec(refusals).map_or(Ok(Resources { containers, daemons }), Err)
}
