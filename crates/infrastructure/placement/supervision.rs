use core::num::NonZero;

use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::app::process::{Attempts, Ready, Restart, Signal, Start, Supervision};
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Limits, Scope};
use zirbana::errors::{Refusal, Site};

use crate::resources::Os;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn addressed(keep: Supervision<Start, Restart>, port: Option<NonZero<u16>>) -> Supervision<Start, Restart, NonZero<u16>> {
    Supervision { ready: keep.ready.and_then(|ready| ready.at(port)), ..keep }
}

pub(crate) fn container(stated: &Container) -> Container<Supervision<Start, Restart, NonZero<u16>>> { Container { keep: addressed(stated.supervision(), stated.port), ..stated.clone() } }

pub(crate) fn daemon(stated: &Daemon, beside: &[Daemon], os: Os, default: Scope) -> Validated<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, Refusal> {
    let Daemon { after, logs, user, limits: Limits { memory, cpus, files }, .. } = stated;
    let (at, scope_of) = (Site::from(&stated.id), |daemon: &Daemon| daemon.scope.unwrap_or(default));
    let scope = scope_of(stated);
    let automatic = match scope {
        Scope::User => Start::Login,
        Scope::System => Start::Boot,
    };
    let keep = Supervision { start: stated.keep.start.unwrap_or(automatic), restart: stated.keep.restart.unwrap_or(Restart::OnFailure), ..stated.keep.clone() };
    let refused = match os {
        Os::Macos => unsupported(
            "launchd",
            &at,
            &[
                (matches!(keep.attempts, Attempts::Count(_)), &["keep", "attempts"]),
                (keep.ready == Some(Ready::Notify), &["keep", "ready"]),
                (keep.stop.signal.is_some_and(|signal| signal != Signal::Term), &["keep", "stop", "signal"]),
                (memory.is_some(), &["limits", "memory"]),
                (cpus.is_some(), &["limits", "cpus"]),
                (files.is_some() && scope == Scope::System, &["limits", "files"]),
                (!after.is_empty(), &["after"]),
            ],
        ),
        Os::Linux => unsupported("systemd", &at, &[(logs.is_some(), &["logs"]), (beside.iter().any(|prior| after.contains(&prior.id) && scope_of(prior) != scope), &["after"])]),
    };
    let misstarted = (![automatic, Start::Manual].contains(&keep.start)).then(|| at.keys(&["keep", "start"]).refuse(format!("a daemon of {scope} scope starts at {automatic}, or on request")));
    let misowned = (scope == Scope::User && user.is_some()).then(|| at.key("user").refuse("a daemon of user scope runs as the user whose service manager holds it"));
    let keep = addressed(keep, None);
    let unanswered = (keep.ready.is_none() && stated.keep.ready.is_some())
        .then(|| at.keys(&["keep", "ready"]).refuse("a daemon states no port. State the one that answers before the path, such as `:8080/health`"));
    let refused = refused.into_iter().chain(misstarted).chain(misowned).chain(unanswered);
    NEVec::try_from_vec(refused.collect()).map_or_else(|| Validated::Good(Daemon { keep, scope, ..stated.clone() }), Validated::Fail)
}

fn unsupported(supervisor: &str, at: &Site, settings: &[(bool, &[&str])]) -> Vec<Refusal> {
    settings.iter().filter(|(stated, _)| *stated).map(|(_, field)| at.keys(field).refuse(format!("{supervisor} cannot honor this value"))).collect()
}
