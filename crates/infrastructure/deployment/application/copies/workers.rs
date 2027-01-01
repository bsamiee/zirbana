use core::convert;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use futures::future::join_all;
use itertools::Itertools;
use sqlx::PgConnection;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::resource::connection::Capability;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{JobsError, WorkerOrigin};

use super::process::{Process, Round};
use super::{Finding, Reconciler};
use crate::DeploymentError;
use crate::application::Platform;
use crate::operator::Operator;
use crate::services::RecordSource;
use crate::state::Snapshot;
use crate::state::release::Contents;
use crate::state::replicas::{Replicas, Service};
use crate::state::retention::OpenJobs;
use crate::state::work::continuity::Database;
use crate::state::work::databases;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Workers {
    pub returning: BTreeSet<Uuid>,
    leaving: BTreeSet<Uuid>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Process<'_> {
    pub(super) fn databases(&self) -> BTreeSet<Database> { self.releases.both().into_iter().flatten().flat_map(|release| self.state.received(&release.contents.app)).collect() }

    pub(super) fn workers(&self) -> Workers {
        let Replicas { members, drained, .. } = self.replicas;
        let working = members.values().filter(|member| matches!(member.service, Service::Starting { .. } | Service::Serving)).map(|member| member.release).collect::<BTreeSet<_>>();
        let leaving = members.values().map(|member| member.release).filter(|release| !working.contains(release)).collect();
        if self.status.is_down || self.databases().is_empty() { Workers::default() } else { Workers { returning: &working & drained, leaving } }
    }

    pub(super) fn origin(&self, release: Uuid) -> WorkerOrigin { WorkerOrigin { process: self.address.to_string(), release: release.to_string() } }
}

impl<P: Platform> Reconciler<'_, P> {
    pub(super) async fn busy(&self, process: &Process<'_>) -> Vec<Finding> {
        let databases = process.databases();
        let is_leaving = |round: Round| round.members.values().any(|member| matches!(member.service, Service::Leaving { .. }));
        if process.status.busy.is_some() || databases.is_empty() || !process.round(self.request.platform).is_ok_and(is_leaving) {
            return Vec::new();
        }
        let asking = databases.iter().map(async |database| self.ask(database, async |connection, schema| schema.statistics(connection).await).await);
        let workers = join_all(asking).await.into_iter().flatten().flat_map(|statistics| statistics.workers);
        vec![Finding::Busy(workers.filter(|worker| !worker.handling.is_empty()).filter_map(|worker| worker.replica).collect())]
    }

    pub(super) async fn mark(&self, processes: &[Process<'_>]) -> Result<HashSet<WorkerOrigin>, DeploymentError> {
        let marking = processes.iter().map(|process| (process, process.workers())).filter(|(_, Workers { returning, leaving })| !returning.is_empty() || !leaving.is_empty()).collect_vec();
        let recording = self.claimed.claim.update(|next| {
            let Snapshot { replicas, releases, .. } = next;
            for (process, Workers { leaving, .. }) in &marking {
                let Some(Replicas { members, drained, .. }) = replicas.get_mut(&process.address) else { continue };
                let present = process.releases.both().into_iter().flatten().map(|release| release.release).chain(members.values().map(|member| member.release)).collect::<BTreeSet<_>>();
                drained.extend(leaving);
                drained.retain(|release| present.contains(release) || releases.find(*release).is_some());
            }
        });
        recording.await?;

        let asked = marking.iter().flat_map(|(process, Workers { returning, leaving })| {
            let [leaving, returning] = [leaving, returning].map(|releases| releases.iter().map(|release| process.origin(*release)).collect_vec());
            process.databases().into_iter().map(move |database| (database, [(leaving.clone(), returning.clone())]))
        });
        let asking = grouped::<_, _, Vec<_>>(asked).into_iter().map(async |(database, origins)| {
            let (leaving, returning): (Vec<_>, Vec<_>) = origins.into_iter().unzip();
            let (leaving, returning) = (leaving.concat(), returning.concat());
            let open = self.ask(&database, async |connection, schema| schema.drain(connection, &leaving, &returning).await).await;
            (database, open.map(|open| open.into_iter().flat_map(|work| work.origins).collect_vec()).ok_or(leaving))
        });
        let answers = join_all(asking).await.into_iter().collect::<BTreeMap<_, _>>();
        let is_answered = |process: &Process<'_>| process.databases().iter().all(|database| answers.get(database).is_some_and(Result::is_ok));
        let resuming = self.claimed.claim.update(|next| {
            for (process, Workers { returning, .. }) in marking.iter().filter(|(process, _)| is_answered(process)) {
                next.replicas.get_mut(&process.address).into_iter().for_each(|replicas| replicas.drained.retain(|release| !returning.contains(release)));
            }
        });
        resuming.await?;
        Ok(answers.into_values().flat_map(|answer| answer.unwrap_or_else(convert::identity)).collect())
    }

    async fn ask<T>(&self, database: &Database, work: impl AsyncFn(&mut PgConnection, &Schema) -> Result<T, JobsError>) -> Option<T> {
        let asked = self.claimed.with_queues(self.claimed.claim.into(), database, work);
        asked.await.inspect_err(|error| tracing::warn!(%database, %error, "could not ask what its workers handle")).ok()
    }
}

impl Operator<'_> {
    pub(crate) async fn open_jobs(&self, state: &Snapshot, records: RecordSource<'_>) -> OpenJobs {
        let contents = state.archived().filter_map(|(_, request)| request.work_of::<Contents>());
        let databases = contents.flat_map(|contents| state.received(&contents.app)).collect::<BTreeSet<_>>();
        let asking = databases.iter().map(async |database| {
            let asked = self.with_queues(records, database, async |connection, schema| schema.open_work(connection).await);
            asked.await.inspect_err(|error| tracing::warn!(%database, %error, "could not ask which versions its open jobs need"))
        });
        join_all(asking).await.into_iter().collect()
    }
}

impl Snapshot {
    fn received(&self, app: &App) -> BTreeSet<Database> {
        let requests = app.resources.iter().filter(|(_, request)| request.capabilities().iter().any(|capability| *capability != Capability::Sender));
        let homes = requests.filter_map(|(key, request)| {
            let logical = request.address(&app.id, key);
            let message = self.work_of::<databases::Message>(&logical);
            let (instance, name) = self.services.home(message.map_or(&logical, |message| &message.store))?;
            Some(Database { instance: instance.clone().into(), name: name.to_owned() })
        });
        homes.collect()
    }
}
