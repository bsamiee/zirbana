use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NonEmptyIterator};
use validated::Validated;
use zirbana::app::process::{Attempts, Http, Probe, Ready, Restart, Signal, Start, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::daemon::Supervisor::{Docker, Launchd, Systemd};
use zirbana::daemon::{Daemon, Limits, Scope, Supervisor};
use zirbana::errors::{By, Field, Refusal, Subject, grouped};
use zirbana::service::Thing;

use crate::resources::Os;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn supervised(supervisor: Supervisor, keep: Supervision<Start, Restart>, port: Option<NonZero<u16>>) -> Validated<Supervision<Start, Restart, NonZero<u16>>, (Field, By)> {
    let restarted = matches!((keep.start, keep.restart), (Start::Login, _) | (Start::Boot, Restart::Never | Restart::OnFailure));
    let counted = matches!((keep.attempts, keep.restart), (Attempts::Count(_), Restart::Never | Restart::Always));
    let signalled = keep.stop.signal.is_some_and(|signal| signal != Signal::Term);
    let refuse = |field| (field, By::Supervisor(supervisor));
    let ready = keep
        .ready
        .map(|ready| match ready {
            Ready::Notify => (supervisor == Systemd).then_some(Ready::Notify).ok_or_else(|| refuse(Field::Ready)),
            Ready::Probe { probe, within } => {
                let probe = match probe {
                    Probe::Http(Http { port: stated, path }) => Probe::Http(Http { port: stated.or(port).ok_or_else(|| refuse(Field::Ready))?, path }),
                    Probe::Tcp(at) => Probe::Tcp(at),
                    Probe::Exec(command) => Probe::Exec(command),
                };
                Ok(Ready::Probe { probe, within })
            }
        })
        .transpose();
    let (before, after) = match supervisor {
        Docker => ([restarted.then_some(Field::Start), counted.then_some(Field::Attempts)], None),
        Launchd => ([matches!(keep.attempts, Attempts::Count(_)).then_some(Field::Attempts), None], signalled.then_some(Field::Signal)),
        Systemd => ([None, None], None),
    };
    let restrictions = before.into_iter().flatten().map(|field| Err(refuse(field))).collect::<Validated<(), _>>();
    let after = after.map_or(Validated::Good(()), |field| Validated::fail(refuse(field)));
    restrictions.map3(Validated::from(ready), after, |(), ready, ()| Supervision { ready, ..keep })
}

pub(crate) fn kept<On>(
    containers: &[Container],
    daemons: &[Daemon],
    os: Os,
    scope: Scope,
    within: &Subject,
    land: impl Fn(&Thing, &Subject) -> Result<On, Refusal>,
) -> (Vec<Container<Supervision<Start, Restart, NonZero<u16>>, On>>, Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, On>>, Vec<Refusal>) {
    fn unhonored<At>(
        subject: &Subject,
        within: &Subject,
        faults: impl Iterator<Item = (Field, By)>,
        keep: Validated<Supervision<Start, Restart, NonZero<u16>>, (Field, By)>,
        landing: Result<At, Refusal>,
    ) -> Validated<(Supervision<Start, Restart, NonZero<u16>>, At), Refusal> {
        let refuse = |(field, by)| Refusal::Unhonored { subject: subject.clone().into(), field, by, within: within.clone().into() };
        let faulted = faults.map(|fault| Err(refuse(fault))).collect::<Validated<(), _>>();
        keep.map_err(|issues| issues.into_nonempty_iter().map(refuse).collect()).map3(faulted, Validated::from(landing), |keep, (), on| (keep, on))
    }
    let filled = |stated: Supervision, start: Start, restart: Restart| Supervision { start: stated.start.unwrap_or(start), restart: stated.restart.unwrap_or(restart), ..stated };
    let containers = containers.iter().cloned().map(|stated| {
        let (start, restart) = match stated.lifetime {
            Lifetime::Ephemeral => (Start::Manual, Restart::Never),
            Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
        };
        let subject = Subject::from(&stated.id);
        let keep = supervised(Docker, filled(stated.keep, start, restart), stated.port);
        unhonored(&subject, within, iter::empty(), keep, land(&Thing::Container(stated.id.clone()), &subject)).map(|(keep, on)| Container { keep, on, ..stated }).ok()
    });
    let scopes = grouped::<_, _, BTreeSet<_>>(daemons.iter().map(|daemon| (&daemon.id, [daemon.scope.unwrap_or(scope)])));
    let daemons = daemons.iter().cloned().map(|stated| {
        let scope = stated.scope.unwrap_or(scope);
        let (start, user) = match scope {
            Scope::User => (Start::Login, true),
            Scope::System => (Start::Boot, false),
        };
        let defaulted = filled(stated.keep, start, Restart::OnFailure);
        let Limits { memory, cpus, files } = stated.limits;
        let (supervisor, hosted) = match os {
            Os::Macos => (
                Launchd,
                [
                    memory.is_some().then_some(Field::Memory),
                    cpus.is_some().then_some(Field::Cpus),
                    (!user && files.is_some()).then_some(Field::Files),
                    (!stated.after.is_empty()).then_some(Field::After),
                ],
            ),
            Os::Linux => (
                Systemd,
                [
                    stated.logs.is_some().then_some(Field::Logs),
                    stated.after.iter().any(|prior| scopes.get(prior).is_some_and(|predecessors| !predecessors.contains(&scope))).then_some(Field::After),
                    None,
                    None,
                ],
            ),
        };
        let misstarted = match (scope, defaulted.start) {
            (Scope::User, Start::Boot) | (Scope::System, Start::Login) => true,
            (Scope::User, Start::Login | Start::Manual) | (Scope::System, Start::Boot | Start::Manual) => false,
        };
        let either = [misstarted.then_some(Field::Start), (user && stated.user.is_some()).then_some(Field::User)];
        let beyond = iter::chain(either, hosted).flatten().map(|field| (field, By::Supervisor(supervisor)));
        let keep = supervised(supervisor, defaulted, None);
        let subject = Subject::from(&stated.id);
        unhonored(&subject, within, beyond, keep, land(&Thing::Daemon(stated.id.clone()), &subject)).map(|(keep, on)| Daemon { keep, scope, on, ..stated }).ok()
    });
    let (containers, held): (Vec<_>, Vec<_>) = containers.partition_result();
    let (daemons, refused): (Vec<_>, Vec<_>) = daemons.partition_result();
    (containers, daemons, iter::chain(held, refused).flatten().collect())
}
