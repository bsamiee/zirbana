use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::{OptionFuture, join_all};
use itertools::{Itertools, chain};
use opentelemetry::KeyValue;
use serde::{Deserialize, Serialize};
use zirbana::daemon::HostDuty;
use zirbana_service_manager::liveness::{Kind, Record, Records};
use zirbana_service_manager::{ActiveState, ProcessState, ServiceId, ServiceStatus, supervision::Scope};
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge};
use zirbana_telemetry::metrics::number;

use super::{Reading, Sampler, Source, Subject};
use crate::host::each;
use crate::host::ownership::Component;
use crate::machines::daemons::{UnitName, manager, service_prefix};
use crate::machines::supervisor;
use crate::observation::{unit, workload};
use crate::operator::Context;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Daemons {
    pub(crate) home: PathBuf,
    pub(crate) login: Option<String>,
    pub(crate) services: BTreeSet<ServiceId>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Sampler<'_> {
    pub(super) async fn installed(&self, context: &Context<'_>) -> (Daemons, Vec<Reading>) {
        let home = match context.environment {
            None => Ok(context.host.home.clone()),
            Some(_) => self.within(Source::Daemon, self.machine.home()).await,
        };
        let home = match home {
            Ok(home) => home,
            Err(error) => return (Daemons::default(), vec![self.subject([]).failed(Source::Daemon, error)]),
        };
        let (manager, prefix) = (manager(self.machine.clone(), &home), service_prefix(self.project));
        let listing = join_all(Scope::ALL.map(async |scope| {
            let installed = self.within(Source::Daemon, manager.installed(&prefix, scope)).await;
            installed.map_err(|error| self.subject([attribute(scope)]).failed(Source::Daemon, error))
        }));
        let (installed, unlisted): (Vec<_>, Vec<_>) = listing.await.into_iter().partition_result();
        (Daemons { home, login: None, services: installed.into_iter().flatten().map(|unit| unit.service).collect() }, unlisted)
    }

    pub(super) async fn supervised(&self, Daemons { home, login, services }: &Daemons) -> Vec<Reading> {
        let (manager, prefix, supervisor) = (manager(self.machine.clone(), home), service_prefix(self.project), UnitName::from(HostDuty::Supervisor).service_name(self.project));
        let reading = services.iter().any(|id| id.name == supervisor).then(|| self.within(Source::Liveness, supervisor::recorded(&self.machine, self.project)));
        let records = OptionFuture::from(reading).await.transpose().map(Option::unwrap_or_default);
        let scopes = chain!([Scope::System], services.iter().map(|id| id.scope)).collect::<BTreeSet<_>>();
        let sampled = each(scopes, self.parallel, async |scope| {
            let supervisor = self.subject([attribute(scope)]);
            let expected = services.iter().filter(|id| id.scope == scope).map(|id| id.name.clone()).collect::<BTreeSet<_>>();
            let reported = Box::pin(self.within(Source::Daemon, manager.statuses(scope, &prefix, login.as_deref()))).await;
            let statuses = reported.and_then(|statuses| {
                let known = statuses.or_else(|| expected.is_empty().then(BTreeMap::new));
                known.ok_or_else(|| DeploymentError::reported(FailureClass::Unavailable, format!("the {scope} supervisor is unavailable")))
            });
            let listed = match statuses {
                Ok(listed) => listed,
                Err(error) => return vec![supervisor.failed(Source::Daemon, error)],
            };
            let listing = supervisor.measured(Source::Daemon, listed.len());
            let current = expected.into_iter().map(|name| (name, ServiceStatus::default())).chain(listed).collect::<BTreeMap<_, _>>();
            let daemons = current.into_iter().map(|(instance, status)| {
                let hangs = records.as_ref().ok().map(|records| records.of(Kind::Service).get(&instance).map_or(0, |record| record.restarts));
                Subject { identity: unit(&self.identity, self.project, &instance), ..supervisor.clone() }.daemon(&status, hangs)
            });
            chain!([listing], daemons).collect::<Vec<_>>()
        });
        let sampled = sampled.await;
        let restarted = records.iter().flat_map(Records::iter).map(|program| self.restarted(program));
        let unread = records.as_ref().err().map(|error| self.subject([]).failed(Source::Liveness, error));
        chain!(sampled.into_iter().flatten(), restarted, unread).collect()
    }

    fn restarted(&self, Record { name, labels, restarts, .. }: &Record) -> Reading {
        let identity = match Component::read(Some(labels)) {
            Some(component) => workload(&self.identity, Some(&component), Some(name), None),
            None => unit(&self.identity, self.project, name),
        };
        let program = Subject::new(identity, []);
        program.measured(Source::Liveness, program.metrics([("liveness.restarts", "{restart}", Counter, Some(number((*restarts).into())))]))
    }
}

impl Subject {
    fn daemon(&self, status: &ServiceStatus, hangs: Option<u32>) -> Reading {
        let measured = (status.active != Some(ActiveState::Other)).then(|| {
            let is_active = status.active.map_or(matches!(status.process, ProcessState::Running { .. }), |_| status.is_active());
            let restarts = status.restarts.zip(hangs).map(|(crashes, hangs)| number(crashes.saturating_add(hangs).into()));
            self.metrics([("daemon.active", "1", Gauge, Some(number(is_active.into()))), ("daemon.restarts", "{restart}", Counter, restarts)])
        });
        self.reading(Source::Daemon, measured.ok_or_else(|| DeploymentError::reported(FailureClass::Unavailable, "the supervisor did not recognize the state of the daemon")))
    }
}

fn attribute(scope: Scope) -> KeyValue { KeyValue::new("daemon.scope", scope.to_string()) }
