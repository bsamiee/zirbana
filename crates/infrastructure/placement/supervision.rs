use core::num::NonZero;

use validated::Validated;
use zirbana::app::process::{Attempts, Ready, Restart, Signal, Start, Supervision};
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Limits, Scope};
use zirbana::errors::{Refusal, Site};

use crate::resources::Os;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn container(stated: &Container) -> Result<Container<Supervision<Start, Restart, NonZero<u16>>>, Refusal> {
    addressed(&Site::from(&stated.id), stated.supervision(), stated.port).map(|keep| Container { keep, ..stated.clone() })
}

pub(crate) fn daemon(stated: &Daemon, os: Os, default: Scope) -> Validated<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, Refusal> {
    let Daemon { after, logs, limits: Limits { memory, cpus, files }, .. } = stated;
    let (at, scope) = (Site::from(&stated.id), stated.scope.unwrap_or(default));
    let keep = stated.supervision(scope);
    let (supervisor, unsupported): (_, &[(bool, &[&str])]) = match os {
        Os::Macos => (
            "launchd",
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
        Os::Linux => ("systemd", &[(logs.is_some(), &["logs"])]),
    };
    let refused = unsupported.iter().filter(|(is_stated, _)| *is_stated).map(|(_, field)| Err(at.keys(field).refuse(format!("{supervisor} cannot honor this value"))));
    refused.collect::<Validated<(), _>>().map2(Validated::from(addressed(&at, keep, None)), |(), keep| Daemon { keep, scope, ..stated.clone() })
}

pub(crate) fn addressed(at: &Site, keep: Supervision<Start, Restart>, port: Option<NonZero<u16>>) -> Result<Supervision<Start, Restart, NonZero<u16>>, Refusal> {
    let unanswered = || at.keys(&["keep", "ready"]).refuse("no port answers this request. State one before its path, such as `:8080/health`");
    let ready = keep.ready.map(|ready| ready.at(port).ok_or_else(unanswered)).transpose()?;
    Ok(Supervision { ready, ..keep })
}
