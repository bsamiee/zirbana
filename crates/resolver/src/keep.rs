use core::num::NonZero;
use core::{iter, time};

use zirbana_document::{Container, Daemon, Limits};
use zirbana_types::Supervisor::{Docker, Launchd, Systemd};
use zirbana_types::{Attempts, By, Field, Lifetime, Os, Ready, Refusal, Restart, Scope, Signal, Start, Subject, Supervisor, Thing};

use crate::{Keep, split};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unhonored_by(supervisor: Supervisor, keep: &Keep, port: Option<NonZero<u16>>) -> impl Iterator<Item = (Field, By)> {
    let notified = matches!(keep.ready, Some(Ready::Notify));
    let unported = matches!(&keep.ready, Some(Ready::Http(probe)) if probe.http.port.or(port).is_none());
    let restarted = match (keep.start, keep.restart) {
        (Start::Login, Restart::Never | Restart::OnFailure | Restart::Always) | (Start::Boot, Restart::Never | Restart::OnFailure) => true,
        (Start::Boot, Restart::Always) | (Start::Manual, Restart::Never | Restart::OnFailure | Restart::Always) => false,
    };
    let counted = match (keep.attempts, keep.restart) {
        (Attempts::Count(_), Restart::Never | Restart::Always) => true,
        (Attempts::Count(_), Restart::OnFailure) | (Attempts::Unlimited, Restart::Never | Restart::OnFailure | Restart::Always) => false,
    };
    let rows = match supervisor {
        Docker => vec![
            (Field::Start, restarted),
            (Field::Attempts, counted),
            (Field::Ready, notified || unported),
            (Field::Within, matches!(&keep.ready, Some(Ready::Exec(probe)) if !(time::Duration::from_millis(1)..time::Duration::from_nanos(1 << 53)).contains(&time::Duration::from(probe.within)))),
        ],
        Launchd =>
            vec![(Field::Attempts, matches!(keep.attempts, Attempts::Count(_))), (Field::Ready, notified || unported), (Field::Signal, keep.stop.signal.is_some_and(|signal| signal != Signal::Term))],
        Systemd => vec![(Field::Ready, unported)],
    };
    rows.into_iter().filter_map(move |(field, refused)| refused.then_some((field, By::Supervisor(supervisor))))
}

pub(crate) fn kept<On>(
    containers: &[Container],
    daemons: &[Daemon],
    os: Os,
    scope: Scope,
    land: impl Fn(&Thing) -> Result<On, Option<(Field, By)>>,
) -> (Vec<Container<Keep, On>>, Vec<Daemon<Keep, Scope, On>>, Vec<Refusal>) {
    fn unhonored<At>(subject: &Subject, faults: impl Iterator<Item = (Field, By)>, landing: Result<At, Option<(Field, By)>>) -> (Option<At>, Vec<Refusal>) {
        let (landed, unplaced) = landing.map_or_else(|fault| (None, fault), |on| (Some(on), None));
        (landed, faults.chain(unplaced).map(|(field, by)| Refusal::Unhonored { subject: subject.clone(), field, by }).collect())
    }
    let keep = |stated: zirbana_types::Keep, start: Start, restart: Restart| Keep { start: stated.start.unwrap_or(start), restart: stated.restart.unwrap_or(restart), ..stated };
    let containers = containers.iter().cloned().map(|stated| {
        let (start, restart) = match stated.lifetime {
            Lifetime::Ephemeral => (Start::Manual, Restart::Never),
            Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
        };
        let container = Container { keep: keep(stated.keep, start, restart), ..stated };
        let faults = unhonored_by(Docker, &container.keep, container.port);
        let (landed, refused) = unhonored(&Subject::from(&container.id), faults, land(&Thing::Container(container.id.clone())));
        (landed.map(|on| Container { on, ..container }), refused)
    });
    let daemons = daemons.iter().cloned().map(|stated| {
        let scope = stated.scope.unwrap_or(scope);
        let start = match scope {
            Scope::User => Start::Login,
            Scope::System => Start::Boot,
        };
        let daemon = Daemon { keep: keep(stated.keep, start, Restart::OnFailure), scope, ..stated };
        let user = scope == Scope::User;
        let Limits { memory, cpus, files } = daemon.limits;
        let (supervisor, hosted) = match os {
            Os::Macos => (Launchd, vec![(Field::Memory, memory.is_some()), (Field::Cpus, cpus.is_some()), (Field::Files, !user && files.is_some()), (Field::After, !daemon.after.is_empty())]),
            Os::Linux => (Systemd, Vec::new()),
        };
        let misstarted = match (scope, daemon.keep.start) {
            (Scope::User, Start::Boot) | (Scope::System, Start::Login) => true,
            (Scope::User, Start::Login | Start::Manual) | (Scope::System, Start::Boot | Start::Manual) => false,
        };
        let either = [(Field::Start, misstarted), (Field::User, user && daemon.user.is_some())];
        let beyond = iter::chain(either, hosted).filter_map(|(field, refused)| refused.then_some((field, By::Supervisor(supervisor))));
        let faults = unhonored_by(supervisor, &daemon.keep, None).chain(beyond);
        let (landed, refused) = unhonored(&Subject::from(&daemon.id), faults, land(&Thing::Daemon(daemon.id.clone())));
        (landed.map(|on| Daemon { on, ..daemon }), refused)
    });
    let (containers, held) = split(containers);
    let (daemons, refused) = split(daemons);
    (containers, daemons, iter::chain(held, refused).collect())
}
