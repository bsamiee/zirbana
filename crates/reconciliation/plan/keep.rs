use core::num::NonZero;
use core::{iter, time};

use zirbana_document::Supervisor::{Docker, Launchd, Systemd};
use zirbana_document::{Attempts, By, Container, Daemon, Field, Http, Lifetime, Limits, Os, Probe, Ready, Refusal, Restart, Scope, Signal, Start, Subject, Supervisor, Thing};

use crate::Keep;
use crate::resolution::split;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const HOUSEKEEPING_MINUTES: u8 = 15;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn supervised(supervisor: Supervisor, keep: zirbana_document::Keep<Start, Restart>, port: Option<NonZero<u16>>) -> (Option<Keep>, impl Iterator<Item = (Field, By)>) {
    const START_INTERVAL: time::Duration = time::Duration::from_secs(5);
    let notified = matches!(keep.ready, Some(Ready::Notify));
    let unbounded = match &keep.ready {
        Some(Ready::Probe { probe, within }) => {
            let length = time::Duration::from(*within);
            length <= START_INTERVAL || (matches!(probe, Probe::Exec(_)) && length > time::Duration::from_nanos(serde_jcs::MAX_SAFE_INTEGER))
        }
        Some(Ready::Notify) | None => false,
    };
    let restarted = match (keep.start, keep.restart) {
        (Start::Login, Restart::Never | Restart::OnFailure | Restart::Always) | (Start::Boot, Restart::Never | Restart::OnFailure) => true,
        (Start::Boot, Restart::Always) | (Start::Manual, Restart::Never | Restart::OnFailure | Restart::Always) => false,
    };
    let counted = match (keep.attempts, keep.restart) {
        (Attempts::Count(_), Restart::Never | Restart::Always) => true,
        (Attempts::Count(_), Restart::OnFailure) | (Attempts::Unlimited, Restart::Never | Restart::OnFailure | Restart::Always) => false,
    };
    let signalled = keep.stop.signal.is_some_and(|signal| signal != Signal::Term);
    let ported = |probe: Probe| match probe {
        Probe::Http(Http { port: stated, path }) => stated.or(port).map(|reached| Probe::Http(Http { port: reached, path })),
        Probe::Tcp(at) => Some(Probe::Tcp(at)),
        Probe::Exec(command) => Some(Probe::Exec(command)),
    };
    let ready = match keep.ready {
        None => Some(None),
        Some(Ready::Notify) => Some(Some(Ready::Notify)),
        Some(Ready::Probe { probe: stated, within }) => ported(stated).map(|probe| Some(Ready::Probe { probe, within })),
    };
    let unported = ready.is_none();
    let rows = match supervisor {
        Docker => vec![(Field::Start, restarted), (Field::Attempts, counted), (Field::Ready, notified || unported), (Field::Within, unbounded)],
        Launchd => vec![(Field::Attempts, matches!(keep.attempts, Attempts::Count(_))), (Field::Ready, notified || unported), (Field::Signal, signalled)],
        Systemd => vec![(Field::Ready, unported)],
    };
    let resolved = ready.map(|probed| Keep { ready: probed, ..keep });
    (resolved, rows.into_iter().filter_map(move |(field, refused)| refused.then_some((field, By::Supervisor(supervisor)))))
}

pub(crate) fn kept<On>(
    containers: &[Container],
    daemons: &[Daemon],
    os: Os,
    scope: Scope,
    within: &Subject,
    land: impl Fn(&Thing, &Subject) -> Result<On, Refusal>,
) -> (Vec<Container<Keep, On>>, Vec<Daemon<Keep, Scope, On>>, Vec<Refusal>) {
    fn unhonored<At>(subject: &Subject, within: &Subject, faults: impl Iterator<Item = (Field, By)>, keep: Option<Keep>, landing: Result<At, Refusal>) -> (Option<(Keep, At)>, Vec<Refusal>) {
        let (landed, unplaced) = landing.map_or_else(|refused| (None, Some(refused)), |on| (Some(on), None));
        let faulted = faults.map(|(field, by)| Refusal::Unhonored { subject: subject.clone().into(), field, by, within: within.clone().into() });
        (keep.zip(landed), faulted.chain(unplaced).collect())
    }
    let filled = |stated: zirbana_document::Keep, start: Start, restart: Restart| zirbana_document::Keep { start: stated.start.unwrap_or(start), restart: stated.restart.unwrap_or(restart), ..stated };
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
            Os::Linux => (Systemd, Vec::new()),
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
    let (containers, held) = split(containers);
    let (daemons, refused) = split(daemons);
    (containers, daemons, iter::chain(held, refused).collect())
}
