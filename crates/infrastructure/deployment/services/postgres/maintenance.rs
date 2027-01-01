use core::{fmt, future::ready, iter};
use std::collections::BTreeMap;
use std::error::Report;

use bytesize::ByteSize;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::{Span, Timestamp, ToSpan, tz::TimeZone};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana::resource::postgres::Structure;
use zirbana_placement::services::DatabaseShare;
use zirbana_postgres::Server;
use zirbana_postgres::installation::LOCK_TIMEOUT;
use zirbana_postgres::maintenance::{self, Action, OutdatedIndexes, Policy, Remainder, Repacking, Step};
use zirbana_postgres::partitions::Partitioning;
use zirbana_state::Scope;

use crate::DeploymentError;
use crate::errors::failure::report;
use crate::operator::{Context, Operator};
use crate::state::work::continuity::Database;
use crate::state::work::databases::{Maintenance, Share};
use crate::state::{Basis, Snapshot, claimed};

// --- [TYPES] ---------------------------------------------------------------------------

#[report]
pub struct Rebuilt {
    databases: BTreeMap<String, OutdatedIndexes>,
}

impl fmt::Display for Rebuilt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.databases.is_empty().then(|| writeln!(f, "Every index is newer than the last update of its extension")).transpose()?;
        self.databases.iter().try_for_each(|(database, indexes)| writeln!(f, "{database} rebuilt {indexes}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DATABASES]

impl Snapshot {
    fn owned_databases(&self) -> impl Iterator<Item = (Database, &Address)> { self.services.databases().filter(|(database, _)| !self.is_hosted(&database.instance)) }

    fn settled_database(&self, owner: &Address) -> Option<&Share> {
        let record = self.record(owner).filter(|record| record.open().is_none())?;
        record.work_of::<Share>().filter(|_| !self.paused_by_restore().contains(owner))
    }
}

impl Operator<'_> {
    fn is_in_service(&self, state: &Snapshot, instance: &Name) -> bool {
        state.writing_machine(instance).and_then(|machine| self.require(machine).ok()).is_some_and(|declared| state.target(declared).accepts_work())
    }

    fn window_opened(&self, now: Timestamp) -> Option<Timestamp> { self.environment.maintenance.as_ref()?.window(now).map(|(opens, _)| opens) }
}

// --- [STRUCTURES]

impl Operator<'_> {
    pub(crate) async fn advance_partitions(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let paused = state.paused_by_restore();
        let serving = state.owned_databases().filter(|(_, owner)| !state.is_stopped() && !paused.contains(*owner));
        let structured = serving.filter_map(|(database, owner)| Some((database, owner, state.work_of::<Share>(owner)?.structure()?)));
        let structured = structured.collect::<Vec<_>>();
        let advancing = stream::iter(structured).map(async |(Database { instance, name }, owner, structure)| {
            let advancing = self.serve((&state).into(), &instance, async |target| advance(&*target.postgres()?, &name, structure, async |_, _| true).await);
            let failure = advancing.await.err().filter(|failure| self.is_in_service(&state, &instance) || !failure.class().is_transient());
            failure.map(|failure| failure.at(owner.clone()))
        });
        DeploymentError::all(advancing.buffer_unordered(self.run.parallel.get()).filter_map(ready).collect::<Vec<_>>().await)
    }
}

pub(super) async fn advance(server: &Server<'_>, database: &str, structure: &Structure, proceed: impl AsyncFn(&Step, &maintenance::Report) -> bool) -> Result<(), DeploymentError> {
    let policy = Policy { partitions: &structure.partitioned(), lock_timeout: structure.lock_timeout.into(), .. };
    let maintenance::Report { done, left } = server.advance(database, &policy, proceed).await?;
    done.iter().for_each(|step| tracing::info!(database, %step, "advanced"));
    let failures = left.into_iter().filter_map(|remainder| {
        let is_transient = remainder.is_transient();
        let Remainder::Failed { step, source } = remainder else { return None };
        (step.action == Action::Create || !is_transient).then(|| DeploymentError::from(source).during(step.to_string()))
    });
    DeploymentError::all(failures)
}

// --- [MAINTENANCE]

impl Operator<'_> {
    pub(crate) async fn maintain_databases(&self) -> Result<(), DeploymentError> {
        let (state, now) = (self.state().await?, Timestamp::now());
        let owned = state.owned_databases().map(|(database, owner)| (owner, database)).collect::<BTreeMap<_, _>>();
        let former = state.maintenance.keys().filter(|owner| !owned.contains_key(owner)).map(|owner| (owner.clone(), None)).collect::<BTreeMap<_, _>>();
        if !former.is_empty() {
            self.record_maintenance(former).await?;
        }
        let opened = self.window_opened(now);
        let due = owned.into_iter().map(|(owner, database)| (state.maintenance.get(owner), owner, database));
        let due = due.filter(|(last, ..)| !state.is_stopped() && last.is_none_or(|last| last.is_due(opened, now))).sorted_by_key(|(last, ..)| last.map(|last| last.due));
        let servers = grouped::<_, _, Vec<_>>(due.map(|(_, owner, database)| (database.instance.clone(), [(database, owner)])));
        let unlimited = self.run.unlimited();
        let operator = self.with_run(&unlimited);
        let maintaining = stream::iter(servers.into_values()).map(async |databases| {
            let maintained = stream::iter(databases).map(Ok).try_for_each(async |(database, owner)| operator.maintain(&database, owner).await);
            maintained.await.err().filter(|failure| !failure.class().is_transient())
        });
        DeploymentError::all(maintaining.buffer_unordered(self.run.parallel.get()).filter_map(ready).collect::<Vec<_>>().await)
    }

    async fn maintain(&self, database: &Database, owner: &Address) -> Result<(), DeploymentError> {
        let (state, at) = (self.state().await?, Timestamp::now());
        let Some(recorded) = state.settled_database(owner).filter(|_| self.is_in_service(&state, &database.instance)) else { return Ok(()) };
        let Some(DatabaseShare { structure, limits, .. }) = recorded.kind.try_as_database_ref() else { return Ok(()) };
        let partitions = structure.as_ref().map_or_default(Structure::partitioned);
        let lock_timeout = structure.as_ref().map_or(LOCK_TIMEOUT, |structure| structure.lock_timeout.into());
        let policy = Policy { partitions: &partitions, repacking: Some(Repacking { unused_space: limits.unused_space, .. }), lock_timeout };
        let proceed = async |step: &Step, _: &maintenance::Report| match step.action {
            Action::Repack { .. } => self.window_opened(Timestamp::now()).is_some(),
            Action::Detach | Action::Drop => self.state().await.is_ok_and(|current| current.settled_database(owner) == Some(recorded)),
            Action::Create | Action::Fill | Action::Retain | Action::Refresh | Action::Analyze | Action::Vacuum => true,
        };
        let maintaining = self.serve((&state).into(), &database.instance, async |target| Ok(target.postgres()?.maintain(&database.name, &policy, proceed).await?));
        let waits = |remainder: &&Remainder| self.environment.maintenance.is_some() && matches!(remainder, Remainder::Postponed { step: Step { action: Action::Repack { .. }, .. } });
        let reason = |remainder: &Remainder| match remainder {
            Remainder::Postponed { step: Step { action: Action::Repack { unused_bytes }, relation } } =>
                Some(format!("found {} of unused space in {relation}. State `maintenance` on the environment for a time to rewrite it", ByteSize(*unused_bytes))),
            remainder => (!remainder.is_transient()).then(|| Report::new(remainder).to_string()),
        };
        let (unresolved, unreached) = match maintaining.await {
            Ok(report) => {
                report.done.iter().for_each(|step| tracing::info!(%owner, %step, "maintained"));
                (report.left.iter().filter(|remainder| !waits(remainder)).map(reason).collect::<Vec<_>>(), None)
            }
            Err(ended) if ended.cancel().is_some() => return Err(ended),
            Err(failure) if failure.class().is_transient() => {
                let former = state.maintenance.get(owner).into_iter().flat_map(|last| last.unresolved.iter().cloned().map(Some));
                (iter::once(None).chain(former).collect(), Some(failure))
            }
            Err(failure) => (vec![Some(failure.to_string())], None),
        };
        let maintenance = Maintenance::new(at, partitions.values().copied(), &unresolved);
        self.record_maintenance(BTreeMap::from([(owner.clone(), Some(maintenance))])).await?;
        unreached.map_or(Ok(()), Err)
    }

    async fn record_maintenance(&self, maintained: BTreeMap<Address, Option<Maintenance>>) -> Result<(), DeploymentError> {
        let scope = Scope::write(maintained.keys().map(Address::operation));
        let recording = self.claimed(scope, "record the maintenance of databases", async |claimed| {
            let recording = claimed.claim.update(|draft| {
                draft.maintenance.retain(|owner, _| !maintained.contains_key(owner));
                draft.maintenance.extend(maintained.into_iter().filter_map(|(owner, maintenance)| Some((owner, maintenance?))));
            });
            Ok(recording.await?)
        });
        recording.await
    }
}

impl Maintenance {
    fn new(at: Timestamp, partitions: impl IntoIterator<Item = Partitioning>, unresolved: &[Option<String>]) -> Self {
        let repeated = if unresolved.contains(&None) { 1.hour() } else { 1.day() };
        let retiring = partitions.into_iter().filter_map(|partitioning| match partitioning {
            Partitioning::Time { every, keep: Some(_), .. } => Some(Span::from(every)),
            Partitioning::Time { keep: None, .. } | Partitioning::Count { .. } => None,
        });
        let later = |span: Span| at.to_zoned_datetime(TimeZone::UTC).checked_add(span).map(|due| due.timestamp()).ok();
        Self { at, due: iter::once(repeated).chain(retiring).filter_map(later).min().unwrap_or(at), unresolved: unresolved.iter().flatten().cloned().collect() }
    }

    fn is_due(&self, opened: Option<Timestamp>, now: Timestamp) -> bool { self.due <= now || opened.is_some_and(|opened| self.at < opened) }
}

// --- [INDEXES]

impl Context<'_> {
    pub async fn rebuild_indexes(&self, selected: Option<&Database>) -> Result<(Rebuilt, Vec<DeploymentError>), DeploymentError> {
        let (state, name) = (self.state().await?, self.name());
        let databases = state.owned_databases().filter(|(database, _)| selected.is_none_or(|selected| selected == database));
        let databases = databases.map(|(database, owner)| (database, owner.clone())).collect::<BTreeMap<_, _>>();
        if let Some(database) = selected.filter(|_| databases.is_empty()) {
            return Err(DeploymentError::refused(database, "no machine of the environment runs a managed PostgreSQL database of this name"));
        }
        let servers = databases.keys().map(|database| claimed(&state.services.address(&database.instance)));
        let basis = Basis::of(&state, Scope::write(databases.values()).reading(servers))?;
        let rebuilding = self.reviewed(basis.scope.clone(), format!("reindex {name}"), async |review| {
            let held = review.state();
            basis.require(&held, name)?;
            let claimed = review.accept().await?;
            let work = stream::iter(&databases).then(async |(database, owner)| {
                let rebuilding = self.serve((&*held).into(), &database.instance, async |target| {
                    let server = target.postgres()?;
                    let Some(outdated) = server.outdated_indexes(&database.name, &[]).await? else { return Ok(None) };
                    let names = outdated.indexes.iter().map(|index| index.name.clone()).collect::<Vec<_>>();
                    claimed.claim.require_current().await?;
                    server.rebuild_indexes(&database.name, &names).await?;
                    Ok(Some((database.to_string(), outdated)))
                });
                rebuilding.await.map_err(|error| error.at(owner.clone())).transpose()
            });
            let mut rebuilding = Box::pin(work.filter_map(ready)).take_until(Box::pin(self.run.interrupted()));
            let outcomes = rebuilding.by_ref().collect::<Vec<_>>().await;
            let interrupted = rebuilding.take_result().map(|cancel| Err(self.run.ended(cancel)));
            let (databases, failures): (BTreeMap<_, _>, Vec<_>) = outcomes.into_iter().chain(interrupted).partition_result();
            let failures = if databases.is_empty() { DeploymentError::all(failures).map(|()| Vec::new())? } else { failures };
            Ok((Rebuilt { databases }, failures))
        });
        rebuilding.await
    }
}
