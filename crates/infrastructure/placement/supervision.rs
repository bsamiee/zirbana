use core::num::NonZero;

use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::app::process::{Lifecycle, Liveness};
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Readiness, Supervision};
use zirbana::errors::{Refusal, Site};
use zirbana::reference::Kind;
use zirbana_service_manager::supervision::{Attempts, Field, Limits, Manager, Restart, Scope, ServiceReload, Signal, Start};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn resolve_container(declared: &Container) -> Container<Lifecycle<NonZero<u16>>> { Container { keep: declared.keep.clone().at(declared.port), ..declared.clone() } }

pub(crate) fn resolve_daemon(declared: &Daemon, manager: Manager, default: Scope) -> Validated<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, Refusal> {
    let Daemon { after, logs, limits: Limits { memory, cpus, files }, .. } = declared;
    let (at, scope) = (Site::from(&declared.id), declared.scope.unwrap_or(default));
    let keep = declared.supervision(scope);
    let fields: [(_, _, &[&str]); _] = [
        (Field::Attempts, matches!(keep.attempts, Attempts::Count(_)), &["keep", "attempts"]),
        (Field::Notify, keep.ready == Some(Readiness::Notify), &["keep", "ready"]),
        (Field::Watchdog, matches!(keep.live, Some(Liveness::Notify(_))), &["keep", "live"]),
        (Field::NotifyReload, keep.reload == Some(ServiceReload::Notify), &["keep", "reload"]),
        (Field::StopSignal, keep.stop.signal.is_some_and(|signal| signal != Signal::Term), &["keep", "stop", "signal"]),
        (Field::Memory, memory.is_some(), &["limits", "memory"]),
        (Field::Cpus, cpus.is_some(), &["limits", "cpus"]),
        (Field::OpenFiles, files.is_some(), &["limits", "files"]),
        (Field::After, after.iter().any(|earlier| earlier.kind() == Kind::Daemon), &["after"]),
        (Field::Logs, logs.is_some(), &["logs"]),
    ];
    let unsupported = fields.into_iter().filter(|&(field, is_declared, _)| is_declared && !manager.honors(scope, field));
    let refused = unsupported.map(|(_, _, path)| at.keys(path).refuse(format!("{manager} cannot honor this value")));
    NEVec::try_from_vec(refused.collect()).map_or_else(|| Validated::Good(Daemon { keep, scope, ..declared.clone() }), Validated::Fail)
}
