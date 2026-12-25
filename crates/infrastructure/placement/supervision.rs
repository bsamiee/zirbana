use core::num::NonZero;

use validated::Validated;
use zirbana::app::process::{Attempts, Http, Probe, Ready, Restart, Signal, Start, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::daemon::{Daemon, Limits, Scope};
use zirbana::errors::{Refusal, Site};

use crate::resources::Os;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn container(stated: &Container) -> Validated<Container<Supervision<Start, Restart, NonZero<u16>>>, Refusal> {
    let (start, restart) = match stated.lifetime {
        Lifetime::Ephemeral => (Start::Manual, Restart::Never),
        Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
    };
    kept_by_docker(&Site::from(&stated.id), filled(&stated.keep, start, restart), stated.port).map(|keep| Container { keep, ..stated.clone() })
}

pub(crate) fn kept_by_docker(at: &Site, keep: Supervision<Start, Restart>, port: Option<NonZero<u16>>) -> Validated<Supervision<Start, Restart, NonZero<u16>>, Refusal> {
    let refused = unsupported(
        "Docker",
        at,
        &[
            (matches!((keep.start, keep.restart), (Start::Login, _) | (Start::Boot, Restart::Never | Restart::OnFailure)), &["keep", "start"]),
            (matches!(keep.attempts, Attempts::Count(_)) && keep.restart != Restart::OnFailure, &["keep", "attempts"]),
            (keep.ready == Some(Ready::Notify), &["keep", "ready"]),
        ],
    );
    kept(at, keep, port, refused)
}

pub(crate) fn daemon(stated: &Daemon, beside: &[Daemon], os: Os, default: Scope) -> Validated<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, Refusal> {
    let Daemon { after, logs, user, limits: Limits { memory, cpus, files }, .. } = stated;
    let (at, scope_of) = (Site::from(&stated.id), |daemon: &Daemon| daemon.scope.unwrap_or(default));
    let scope = scope_of(stated);
    let automatic = match scope {
        Scope::User => Start::Login,
        Scope::System => Start::Boot,
    };
    let keep = filled(&stated.keep, automatic, Restart::OnFailure);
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
    kept(&at, keep, None, refused.into_iter().chain(misstarted).chain(misowned)).map(|keep| Daemon { keep, scope, ..stated.clone() })
}

fn filled(stated: &Supervision, start: Start, restart: Restart) -> Supervision<Start, Restart> {
    Supervision { start: stated.start.unwrap_or(start), restart: stated.restart.unwrap_or(restart), ..stated.clone() }
}

fn unsupported(supervisor: &str, at: &Site, settings: &[(bool, &[&str])]) -> Vec<Refusal> {
    settings.iter().filter(|(stated, _)| *stated).map(|(_, field)| at.keys(field).refuse(format!("{supervisor} cannot honor this value"))).collect()
}

fn kept(at: &Site, keep: Supervision<Start, Restart>, port: Option<NonZero<u16>>, refused: impl IntoIterator<Item = Refusal>) -> Validated<Supervision<Start, Restart, NonZero<u16>>, Refusal> {
    let ready = keep.ready.map(|ready| addressed(at, ready, port)).transpose();
    refused.into_iter().map(Err).collect::<Validated<(), _>>().map2(Validated::from(ready), |(), ready| Supervision { ready, ..keep })
}

fn addressed(at: &Site, ready: Ready, port: Option<NonZero<u16>>) -> Result<Ready<NonZero<u16>>, Refusal> {
    Ok(match ready {
        Ready::Notify => Ready::Notify,
        Ready::Probe { probe: Probe::Tcp(accepting), within } => Ready::Probe { probe: Probe::Tcp(accepting), within },
        Ready::Probe { probe: Probe::Exec(command), within } => Ready::Probe { probe: Probe::Exec(command), within },
        Ready::Probe { probe: Probe::Http(Http { port: stated, path }), within } => {
            let port = stated.or(port).ok_or_else(|| at.keys(&["keep", "ready"]).refuse(format!("no port answers this request. State one before its path, such as `:8080{path}`")))?;
            Ready::Probe { probe: Probe::Http(Http { port, path }), within }
        }
    })
}
