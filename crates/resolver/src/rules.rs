use core::iter;
use core::num::NonZero;

use zirbana_document::{Container, Daemon, Scope};
use zirbana_types::Supervisor::{Docker, Launchd, Systemd};
use zirbana_types::{Attempts, By, Field, Lifetime, Ready, Refusal, Restart, Signal, Start, Subject, Supervisor, Thing};

use crate::{Keep, keep, split};

pub(crate) fn unhonored_by(supervisor: Supervisor, keep: &Keep, port: Option<NonZero<u16>>) -> impl Iterator<Item = (Field, By)> {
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

pub(crate) fn kept<On>(
    containers: &[Container],
    daemons: &[Daemon],
    supervisor: Supervisor,
    scope: Scope,
    land: impl Fn(&Thing) -> Result<On, Option<(Field, By)>>,
) -> (Vec<Container<Keep, On>>, Vec<Daemon<Keep, Scope, On>>, Vec<Refusal>) {
    const DAEMON: [(Field, &[Supervisor], fn(&Daemon<Keep, Scope>) -> bool); 6] = [
        (Field::Start, &[Launchd, Systemd], |daemon| daemon.keep.start == Start::Boot && daemon.scope == Scope::User),
        (Field::Start, &[Launchd, Systemd], |daemon| daemon.keep.start == Start::Login && daemon.scope == Scope::System),
        (Field::Memory, &[Launchd], |daemon| daemon.limits.memory.is_some()),
        (Field::Cpus, &[Launchd], |daemon| daemon.limits.cpus.is_some()),
        (Field::After, &[Launchd], |daemon| !daemon.after.is_empty()),
        (Field::User, &[Launchd, Systemd], |daemon| daemon.scope == Scope::User && daemon.user.is_some()),
    ];
    let unhonored = |subject: Subject, faults: &mut dyn Iterator<Item = (Field, By)>| faults.map(|(field, by)| Refusal::Unhonored { subject: subject.clone(), field, by }).collect::<Vec<_>>();
    let containers = containers.iter().cloned().map(|stated| {
        let (start, restart) = match stated.lifetime {
            Lifetime::Ephemeral => (Start::Manual, Restart::Never),
            Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
        };
        let container = Container { keep: keep(stated.keep, start, restart), ..stated };
        let (landed, unplaced) = land(&Thing::Container(container.id.clone())).map_or_else(|fault| (None, fault), |on| (Some(on), None));
        let faults = unhonored(Subject::from(&container.id), &mut unhonored_by(Docker, &container.keep, container.port).chain(unplaced));
        (landed.map(|on| Container { on, ..container }), faults)
    });
    let daemons = daemons.iter().cloned().map(|stated| {
        let scope = stated.scope.unwrap_or(scope);
        let start = match scope {
            Scope::User => Start::Login,
            Scope::System => Start::Boot,
        };
        let daemon = Daemon { keep: keep(stated.keep, start, Restart::OnFailure), scope, ..stated };
        let beyond = DAEMON.into_iter().filter(|(_, refusing, rule)| refusing.contains(&supervisor) && rule(&daemon)).map(|(field, _, _)| (field, By::Supervisor(supervisor)));
        let (landed, unplaced) = land(&Thing::Daemon(daemon.id.clone())).map_or_else(|fault| (None, fault), |on| (Some(on), None));
        let faults = unhonored(Subject::from(&daemon.id), &mut unhonored_by(supervisor, &daemon.keep, None).chain(beyond).chain(unplaced));
        (landed.map(|on| Daemon { on, ..daemon }), faults)
    });
    let (containers, held) = split(containers);
    let (daemons, refused) = split(daemons);
    (containers, daemons, iter::chain(held, refused).collect())
}
