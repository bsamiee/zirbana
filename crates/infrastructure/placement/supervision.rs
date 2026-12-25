use core::num::NonZero;

use validated::Validated;
use zirbana::app::process::{Attempts, Ready, Restart, Signal, Start, Supervision};
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Limits, Scope};
use zirbana::errors::{Refusal, Site};

use crate::resources::Os;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn container(stated: &Container) -> Validated<Container<Supervision<Start, Restart, NonZero<u16>>>, Refusal> {
    kept(&Site::from(&stated.id), stated.supervision(), stated.port, None).map(|keep| Container { keep, ..stated.clone() })
}

pub(crate) fn daemon(stated: &Daemon, os: Os, default: Scope) -> Validated<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, Refusal> {
    let Daemon { after, logs, limits: Limits { memory, cpus, files }, .. } = stated;
    let (at, scope) = (Site::from(&stated.id), stated.scope.unwrap_or(default));
    let keep = stated.supervision(scope);
    let unsupported: &[(bool, &[&str])] = match os {
        Os::Macos => &[
            (matches!(keep.attempts, Attempts::Count(_)), &["keep", "attempts"]),
            (keep.ready == Some(Ready::Notify), &["keep", "ready"]),
            (keep.stop.signal.is_some_and(|signal| signal != Signal::Term), &["keep", "stop", "signal"]),
            (memory.is_some(), &["limits", "memory"]),
            (cpus.is_some(), &["limits", "cpus"]),
            (files.is_some() && scope == Scope::System, &["limits", "files"]),
            (!after.is_empty(), &["after"]),
        ],
        Os::Linux => &[(logs.is_some(), &["logs"])],
    };
    let supervisor = match os {
        Os::Macos => "launchd",
        Os::Linux => "systemd",
    };
    let refused = unsupported.iter().filter(|(is_stated, _)| *is_stated).map(|(_, field)| at.keys(field).refuse(format!("{supervisor} cannot honor this value")));
    kept(&at, keep, None, refused.collect::<Vec<_>>()).map(|keep| Daemon { keep, scope, ..stated.clone() })
}

pub(crate) fn kept(at: &Site, keep: Supervision<Start, Restart>, port: Option<NonZero<u16>>, refused: impl IntoIterator<Item = Refusal>) -> Validated<Supervision<Start, Restart, NonZero<u16>>, Refusal> {
    let ready = keep.ready.map(|ready| ready.at(port).ok_or_else(|| at.keys(&["keep", "ready"]).refuse("its request names no port to ask"))).transpose();
    refused.into_iter().map(Err).collect::<Validated<(), _>>().map2(Validated::from(ready), |(), ready| Supervision { ready, ..keep })
}
