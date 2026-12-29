use core::num::NonZero;

use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::app::process::Lifecycle;
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Readiness, Supervision};
use zirbana::errors::{Refusal, Site};
use zirbana::reference::Kind;
use zirbana_service_manager::supervision::{Attempts, Field, Limits, Manager, Restart, Scope, ServiceReload, Signal, Start};

use crate::resources::Os;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn resolve_container(stated: &Container) -> Container<Lifecycle<NonZero<u16>>> { Container { keep: stated.keep.clone().at(stated.port), ..stated.clone() } }

pub(crate) fn resolve_daemon(stated: &Daemon, os: Os, default: Scope) -> Validated<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, Refusal> {
    let Daemon { after, logs, limits: Limits { memory, cpus, files }, .. } = stated;
    let manager = match os {
        Os::Macos => Manager::Launchd,
        Os::Linux => Manager::Systemd,
    };
    let (at, scope) = (Site::from(&stated.id), stated.scope.unwrap_or(default));
    let keep = stated.supervision(scope);
    let settings: [(_, _, &[&str]); _] = [
        (Field::Attempts, matches!(keep.attempts, Attempts::Count(_)), &["keep", "attempts"]),
        (Field::Notify, keep.ready == Some(Readiness::Notify), &["keep", "ready"]),
        (Field::NotifyReload, keep.reload == Some(ServiceReload::Notify), &["keep", "reload"]),
        (Field::StopSignal, keep.stop.signal.is_some_and(|signal| signal != Signal::Term), &["keep", "stop", "signal"]),
        (Field::Memory, memory.is_some(), &["limits", "memory"]),
        (Field::Cpus, cpus.is_some(), &["limits", "cpus"]),
        (Field::OpenFiles, files.is_some(), &["limits", "files"]),
        (Field::After, after.iter().any(|earlier| earlier.kind() == Kind::Daemon), &["after"]),
        (Field::Logs, logs.is_some(), &["logs"]),
    ];
    let ready = keep.ready.and_then(|ready| match ready {
        Readiness::Notify => Some(Readiness::Notify),
        Readiness::Probe(probe) => probe.at(None).map(Readiness::Probe),
    });
    let keep = Supervision { ready, ..keep };
    let unanswered = (keep.ready.is_none() && stated.keep.ready.is_some())
        .then(|| at.keys(&["keep", "ready"]).refuse("a daemon states no port. State the one that answers before the path, such as `:8080/health`"));
    let unsupported =
        settings.into_iter().filter(|&(field, is_stated, _)| is_stated && !manager.honors(scope, field)).map(|(_, _, path)| at.keys(path).refuse(format!("{manager} cannot honor this value")));
    let refused = unsupported.chain(unanswered).collect();
    NEVec::try_from_vec(refused).map_or_else(|| Validated::Good(Daemon { keep, scope, ..stated.clone() }), Validated::Fail)
}
