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

pub(crate) fn daemon(stated: &Daemon, os: Os, default: Scope) -> Validated<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, Refusal> {
    let Daemon { after, logs, limits: Limits { memory, cpus, files }, .. } = stated;
    let (at, scope) = (Site::from(&stated.id), stated.scope.unwrap_or(default));
    let keep = stated.supervision(scope);
    let (supervisor, unsupported): (_, &[(bool, &[&str])]) = match os {
        Os::Macos => ("launchd", &[
            (matches!(keep.attempts, Attempts::Count(_)), &["keep", "attempts"]),
            (keep.ready == Some(Ready::Notify), &["keep", "ready"]),
            (keep.stop.signal.is_some_and(|signal| signal != Signal::Term), &["keep", "stop", "signal"]),
            (memory.is_some(), &["limits", "memory"]),
            (cpus.is_some(), &["limits", "cpus"]),
            (files.is_some() && scope == Scope::System, &["limits", "files"]),
            (!after.is_empty(), &["after"]),
        ]),
        Os::Linux => ("systemd", &[(logs.is_some(), &["logs"])]),
    };
    let keep = addressed(keep, None);
    let unanswered = (keep.ready.is_none() && stated.keep.ready.is_some())
        .then(|| at.keys(&["keep", "ready"]).refuse("a daemon states no port. State the one that answers before the path, such as `:8080/health`"));
    let unsupported = unsupported.iter().filter(|(is_stated, _)| *is_stated).map(|(_, field)| at.keys(field).refuse(format!("{supervisor} cannot honor this value")));
    let refused = unsupported.chain(unanswered).collect();
    NEVec::try_from_vec(refused).map_or_else(|| Validated::Good(Daemon { keep, scope, ..stated.clone() }), Validated::Fail)
}
