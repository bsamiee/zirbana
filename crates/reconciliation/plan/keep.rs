use core::iter;
use core::num::NonZero;

use zirbana_document::host::Supervisor::{Docker, Launchd, Systemd};
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::host::{Os, Scope, Supervisor};
use zirbana_document::identity::Thing;
use zirbana_document::local::{Container, Daemon, Limits};
use zirbana_document::process::{Attempts, Http, Keep, Lifetime, Probe, Ready, Restart, Signal, Start};

use crate::resources::split;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const HOUSEKEEPING_MINUTES: u8 = 15;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn supervised(supervisor: Supervisor, keep: Keep<Start, Restart>, port: Option<NonZero<u16>>) -> (Option<Keep<Start, Restart, NonZero<u16>>>, impl Iterator<Item = (Field, By)>) {
    let notified = matches!(keep.ready, Some(Ready::Notify));
    let restarted = match (keep.start, keep.restart) {
        (Start::Login, Restart::Never | Restart::OnFailure | Restart::Always) | (Start::Boot, Restart::Never | Restart::OnFailure) => true,
        (Start::Boot, Restart::Always) | (Start::Manual, Restart::Never | Restart::OnFailure | Restart::Always) => false,
    };
    let counted = match (keep.attempts, keep.restart) {
        (Attempts::Count(_), Restart::Never | Restart::Always) => true,
        (Attempts::Count(_), Restart::OnFailure) | (Attempts::Unlimited, Restart::Never | Restart::OnFailure | Restart::Always) => false,
    };
    let signalled = keep.stop.signal.is_some_and(|signal| signal != Signal::Term);
    let ready = keep
        .ready
        .map(|ready| -> Result<_, ()> {
            match ready {
                Ready::Notify => Ok(Ready::Notify),
                Ready::Probe { probe, within } => {
                    let probe = match probe {
                        Probe::Http(Http { port: stated, path }) => Probe::Http(Http { port: stated.or(port).ok_or(())?, path }),
                        Probe::Tcp(at) => Probe::Tcp(at),
                        Probe::Exec(command) => Probe::Exec(command),
                    };
                    Ok(Ready::Probe { probe, within })
                }
            }
        })
        .transpose();
    let unported = ready.is_err();
    let rows = match supervisor {
        Docker => vec![(Field::Start, restarted), (Field::Attempts, counted), (Field::Ready, notified || unported)],
        Launchd => vec![(Field::Attempts, matches!(keep.attempts, Attempts::Count(_))), (Field::Ready, notified || unported), (Field::Signal, signalled)],
        Systemd => vec![(Field::Ready, unported)],
    };
    let resolved = ready.ok().map(|ready| Keep { ready, ..keep });
    (resolved, rows.into_iter().filter_map(move |(field, refused)| refused.then_some((field, By::Supervisor(supervisor)))))
}

pub(crate) fn kept<On>(
    containers: &[Container],
    daemons: &[Daemon],
    os: Os,
    scope: Scope,
    within: &Subject,
    land: impl Fn(&Thing, &Subject) -> Result<On, Refusal>,
) -> (Vec<Container<Keep<Start, Restart, NonZero<u16>>, On>>, Vec<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope, On>>, Vec<Refusal>) {
    fn unhonored<At>(
        subject: &Subject,
        within: &Subject,
        faults: impl Iterator<Item = (Field, By)>,
        keep: Option<Keep<Start, Restart, NonZero<u16>>>,
        landing: Result<At, Refusal>,
    ) -> (Option<(Keep<Start, Restart, NonZero<u16>>, At)>, Vec<Refusal>) {
        let (landed, unplaced) = landing.map_or_else(|refused| (None, Some(refused)), |on| (Some(on), None));
        let faulted = faults.map(|(field, by)| Refusal::Unhonored { subject: subject.clone().into(), field, by, within: within.clone().into() });
        (keep.zip(landed), faulted.chain(unplaced).collect())
    }
    let filled = |stated: Keep, start: Start, restart: Restart| Keep { start: stated.start.unwrap_or(start), restart: stated.restart.unwrap_or(restart), ..stated };
    let containers = containers.iter().cloned().map(|stated| {
        let (start, restart) = match stated.lifetime {
            Lifetime::Ephemeral => (Start::Manual, Restart::Never),
            Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
        };
        let subject = Subject::from(&stated.id);
        let (resolved, faults) = supervised(Docker, filled(stated.keep, start, restart), stated.port);
        let (landed, refused) = unhonored(&subject, within, faults, resolved, land(&Thing::Container(stated.id.clone()), &subject));
        (landed.map(|(keep, on)| Container { keep, on, ..stated }), refused)
    });
    let daemons = daemons.iter().cloned().map(|stated| {
        let scope = stated.scope.unwrap_or(scope);
        let (start, user) = match scope {
            Scope::User => (Start::Login, true),
            Scope::System => (Start::Boot, false),
        };
        let defaulted = filled(stated.keep, start, Restart::OnFailure);
        let Limits { memory, cpus, files } = stated.limits;
        let (supervisor, hosted) = match os {
            Os::Macos => (Launchd, vec![(Field::Memory, memory.is_some()), (Field::Cpus, cpus.is_some()), (Field::Files, !user && files.is_some()), (Field::After, !stated.after.is_empty())]),
            Os::Linux => (Systemd, vec![(Field::Logs, stated.logs.is_some())]),
        };
        let misstarted = match (scope, defaulted.start) {
            (Scope::User, Start::Boot) | (Scope::System, Start::Login) => true,
            (Scope::User, Start::Login | Start::Manual) | (Scope::System, Start::Boot | Start::Manual) => false,
        };
        let either = [(Field::Start, misstarted), (Field::User, user && stated.user.is_some())];
        let beyond = iter::chain(either, hosted).filter_map(|(field, refused)| refused.then_some((field, By::Supervisor(supervisor))));
        let (resolved, faults) = supervised(supervisor, defaulted, None);
        let subject = Subject::from(&stated.id);
        let (landed, refused) = unhonored(&subject, within, faults.chain(beyond), resolved, land(&Thing::Daemon(stated.id.clone()), &subject));
        (landed.map(|(keep, on)| Daemon { keep, scope, on, ..stated }), refused)
    });
    let (containers, mut held) = split(containers);
    let (daemons, refused) = split(daemons);
    held.extend(refused);
    (containers, daemons, held)
}
