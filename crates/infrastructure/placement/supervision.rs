use core::num::NonZero;
use std::collections::BTreeSet;

use itertools::Itertools;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::app::process::{Attempts, Http, Probe, Ready, Restart, Signal, Start, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::daemon::{Daemon, Limits, Scope};
use zirbana::errors::{Refusal, Site, grouped};
use zirbana::hosting::WorkloadSelector;

use crate::resources::Os;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub(crate) enum Supervisor {
    Docker,
    #[display("launchd")]
    Launchd,
    #[display("systemd")]
    Systemd,
}

impl Supervisor {
    pub(crate) fn refuse(self, at: &Site, field: &[&str]) -> Refusal { at.keys(field).refuse(format!("{self} cannot honor this value")) }

    pub(crate) fn keeps(self, at: &Site, keep: Supervision<Start, Restart>, port: Option<NonZero<u16>>) -> Validated<Supervision<Start, Restart, NonZero<u16>>, Refusal> {
        let ready = match keep.ready {
            None => Ok(None),
            Some(Ready::Notify) => (self == Self::Systemd).then_some(Some(Ready::Notify)).ok_or(()),
            Some(Ready::Probe { probe, within }) => match probe {
                Probe::Http(Http { port: stated, path }) => stated.or(port).map(|port| Probe::Http(Http { port, path })).ok_or(()),
                Probe::Tcp(accepting) => Ok(Probe::Tcp(accepting)),
                Probe::Exec(command) => Ok(Probe::Exec(command)),
            }
            .map(|probe| Some(Ready::Probe { probe, within })),
        };
        let counted = matches!(keep.attempts, Attempts::Count(_));
        let started = matches!((keep.start, keep.restart), (Start::Login, _) | (Start::Boot, Restart::Never | Restart::OnFailure));
        let refused = [
            (self == Self::Docker && started).then_some(&["keep", "start"][..]),
            (self == Self::Launchd && counted || self == Self::Docker && counted && keep.restart != Restart::OnFailure).then_some(&["keep", "attempts"]),
            (self == Self::Launchd && keep.stop.signal.is_some_and(|signal| signal != Signal::Term)).then_some(&["keep", "stop", "signal"]),
        ];
        let refused = refused.into_iter().flatten().map(|field| Err(self.refuse(at, field))).collect::<Validated<(), _>>();
        refused.map2(Validated::from(ready.map_err(|()| self.refuse(at, &["keep", "ready"]))), |(), ready| Supervision { ready, ..keep })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn supervised<On>(
    containers: &[Container],
    daemons: &[Daemon],
    os: Os,
    scope: Scope,
    place: impl Fn(WorkloadSelector) -> Result<On, Refusal>,
) -> (Vec<Container<Supervision<Start, Restart, NonZero<u16>>, On>>, Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, On>>, Vec<Refusal>) {
    let filled = |stated: Supervision, start: Start, restart: Restart| Supervision { start: stated.start.unwrap_or(start), restart: stated.restart.unwrap_or(restart), ..stated };
    let containers = containers.iter().cloned().map(|stated| {
        let (start, restart) = match stated.lifetime {
            Lifetime::Ephemeral => (Start::Manual, Restart::Never),
            Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable => (Start::Boot, Restart::Always),
        };
        let keep = Supervisor::Docker.keeps(&Site::from(&stated.id), filled(stated.keep, start, restart), stated.port);
        settled(keep, place(WorkloadSelector::Container(stated.id.clone())), None).map(|(keep, on)| Container { keep, on, ..stated })
    });
    let scopes = grouped::<_, _, BTreeSet<_>>(daemons.iter().map(|daemon| (&daemon.id, [daemon.scope.unwrap_or(scope)])));
    let daemons = daemons.iter().cloned().map(|stated| {
        let scope = stated.scope.unwrap_or(scope);
        let user = scope == Scope::User;
        let kept = filled(stated.keep, if user { Start::Login } else { Start::Boot }, Restart::OnFailure);
        let Limits { memory, cpus, files } = stated.limits;
        let (supervisor, hosted) = match os {
            Os::Macos => (
                Supervisor::Launchd,
                [
                    memory.is_some().then_some(&["limits", "memory"][..]),
                    cpus.is_some().then_some(&["limits", "cpus"]),
                    (!user && files.is_some()).then_some(&["limits", "files"]),
                    (!stated.after.is_empty()).then_some(&["after"]),
                ],
            ),
            Os::Linux => {
                let elsewhere = stated.after.iter().any(|prior| scopes.get(prior).is_some_and(|predecessors| !predecessors.contains(&scope)));
                (Supervisor::Systemd, [stated.logs.is_some().then_some(&["logs"][..]), elsewhere.then_some(&["after"]), None, None])
            }
        };
        let misstarted = matches!((scope, kept.start), (Scope::User, Start::Boot) | (Scope::System, Start::Login));
        let owned = [misstarted.then_some(&["keep", "start"][..]), (user && stated.user.is_some()).then_some(&["user"])];
        let at = Site::from(&stated.id);
        let refused = owned.into_iter().chain(hosted).flatten().map(|field| supervisor.refuse(&at, field));
        settled(supervisor.keeps(&at, kept, None), place(WorkloadSelector::Daemon(stated.id.clone())), refused).map(|(keep, on)| Daemon { keep, scope, on, ..stated })
    });
    let (containers, held): (Vec<_>, Vec<_>) = containers.partition_result();
    let (daemons, refused): (Vec<_>, Vec<_>) = daemons.partition_result();
    (containers, daemons, held.into_iter().chain(refused).flatten().collect())
}

pub(crate) fn settled<Keep, On>(keep: Validated<Keep, Refusal>, on: Result<On, Refusal>, refused: impl IntoIterator<Item = Refusal>) -> Result<(Keep, On), NEVec<Refusal>> {
    refused.into_iter().map(Err).collect::<Validated<(), _>>().map3(keep, Validated::from(on), |(), keep, on| (keep, on)).ok()
}
