use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::join_all;
use itertools::{Itertools, chain};
use opentelemetry::KeyValue;
use serde::{Deserialize, Serialize};
use zirbana_service_manager::{ActiveState, ProcessState, ServiceId, ServiceStatus, supervision::Scope};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::metrics::{Instrument, Series, metrics, number};

use super::{Reading, Sampler, Subject};
use crate::DeploymentError;
use crate::machines::daemons::{manager, service_prefix};
use crate::plan::inventory::each;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Daemons {
    pub(crate) home: PathBuf,
    pub(crate) login: Option<String>,
    pub(crate) services: BTreeSet<ServiceId>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Sampler<'_> {
    pub(super) async fn installed(&self, home: Option<&Path>) -> (Daemons, Vec<Reading>) {
        let home = match home {
            Some(home) => Ok(home.to_owned()),
            None => self.sampling.within("read the login home", self.machine.home()).await,
        };
        let home = match home {
            Ok(home) => home,
            Err(error) => return (Daemons::default(), vec![self.subject([]).failed("daemon", error)]),
        };
        let (manager, prefix) = (manager(self.machine.clone(), &home), service_prefix(self.project));
        let listing = join_all(Scope::ALL.map(async |scope| {
            let installed = self.sampling.within("list installed daemons", manager.installed(&prefix, scope)).await;
            installed.map_err(|error| self.subject([attribute(scope)]).failed("daemon", error))
        }));
        let (installed, unlisted): (Vec<_>, Vec<_>) = listing.await.into_iter().partition_result();
        (Daemons { home, login: None, services: installed.into_iter().flatten().map(|unit| unit.service).collect() }, unlisted)
    }

    pub(super) async fn daemons(&self, Daemons { home, login, services }: &Daemons) -> Vec<Reading> {
        let (manager, prefix) = (manager(self.machine.clone(), home), service_prefix(self.project));
        let scopes = chain!([Scope::System], services.iter().map(|id| id.scope)).collect::<BTreeSet<_>>();
        let sampled = each(scopes, self.sampling.parallel, async |scope| {
            let supervisor = self.subject([attribute(scope)]);
            let expected = services.iter().filter(|id| id.scope == scope).map(|id| id.name.clone()).collect::<BTreeSet<_>>();
            let reported = Box::pin(self.sampling.within("sample the daemons", manager.statuses(scope, &prefix, expected.clone(), login.as_deref()))).await;
            let statuses = reported.and_then(|statuses| {
                let known = statuses.or_else(|| expected.is_empty().then(BTreeMap::new));
                known.ok_or_else(|| DeploymentError::Reported(format!("the {scope} supervisor is unavailable")))
            });
            let statuses = statuses.map_err(Arc::new);
            let listing = supervisor.reading("daemon", statuses.as_ref().map(BTreeMap::len).map_err(Arc::clone));
            let absent = expected.into_iter().map(|name| (name, ServiceStatus::default()));
            let current = statuses.map_or_default(|listed| absent.chain(listed).collect::<BTreeMap<_, _>>());
            let daemons = current.into_iter().map(|(instance, status)| {
                let name = instance.strip_prefix(&prefix).unwrap_or(&instance).to_owned();
                let daemon = Subject { identity: ServiceIdentity { name: Some(name), instance: Some(instance), ..self.identity.clone() }, ..supervisor.clone() };
                daemon.supervised(&status)
            });
            chain!([listing], daemons).collect::<Vec<_>>()
        });
        sampled.await.into_iter().flatten().collect()
    }
}

impl Subject {
    fn supervised(&self, status: &ServiceStatus) -> Reading {
        let measured = (status.active != Some(ActiveState::Other)).then(|| {
            let is_active = status.active.map_or(matches!(status.process, ProcessState::Running { .. }), |_| status.is_active());
            let restarts = Series { time: self.observed, start: None, name: "daemon.restarts", unit: "{restart}", instrument: Instrument::Counter };
            chain!(self.gauge("daemon.active", "1", number(is_active.into())), metrics(status.restarts.map(|count| restarts.point(number(count.into()), [])))).collect::<Vec<_>>()
        });
        self.reading("daemon", measured.ok_or_else(|| DeploymentError::Reported("the supervisor did not recognize the state of the daemon".to_owned())))
    }
}

fn attribute(scope: Scope) -> KeyValue { KeyValue::new("daemon.scope", scope.to_string()) }
