use core::{future::ready, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bytesize::ByteSize;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::{Span, Timestamp, ToSpan, tz::TimeZone};
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, RecordedName, Segment};
use zirbana::resource::postgres::Structure;
use zirbana_postgres::Server;
use zirbana_postgres::installation::LOCK_TIMEOUT;
use zirbana_postgres::maintenance::{Action, Policy, Remainder, Repacking, Step};
use zirbana_postgres::partitions::Partitioning;
use zirbana_state::Scope;

use crate::DeploymentError;
use crate::continuity::recovery;
use crate::definition::target;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::services::RecordSource;
use crate::state::Snapshot;
use crate::state::record::Engine;
use crate::state::work::continuity::Database;
use crate::state::work::databases::Maintenance;
use crate::state::work::{Resource, databases};

// --- [TYPES] ---------------------------------------------------------------------------

enum Finding {
    Transient,
    Unresolved(String),
}

impl Finding {
    fn of(remainder: &Remainder, has_window: bool) -> Option<Self> {
        match remainder {
            Remainder::Postponed { step: Step { action: Action::Repack { .. }, .. } } if has_window => None,
            Remainder::Postponed { step: Step { action: Action::Repack { unused_bytes }, relation } } =>
                Some(Self::Unresolved(format!("found {} of unused space in {relation}. State `maintenance` on the environment for a time to rewrite it", ByteSize(*unused_bytes)))),
            remainder if remainder.is_transient() => Some(Self::Transient),
            remainder => Some(Self::Unresolved(Report::new(remainder).to_string())),
        }
    }
}

impl Maintenance {
    fn new(at: Timestamp, partitions: impl IntoIterator<Item = Partitioning>, findings: Vec<Finding>) -> Self {
        let (transient, unresolved): (Vec<()>, BTreeSet<String>) = findings.into_iter().partition_map(|finding| match finding {
            Finding::Transient => Either::Left(()),
            Finding::Unresolved(reason) => Either::Right(reason),
        });
        let repeated = if transient.is_empty() { 1.day() } else { 1.hour() };
        let retiring = partitions.into_iter().filter_map(|partitioning| match partitioning {
            Partitioning::Time { every, keep: Some(_), .. } => Some(Span::from(every)),
            Partitioning::Time { keep: None, .. } | Partitioning::Count { .. } => None,
        });
        let later = |span: Span| at.to_zoned_datetime(TimeZone::UTC).checked_add(span).map(|due| due.timestamp()).ok();
        Self { at, due: iter::once(repeated).chain(retiring).filter_map(later).min().unwrap_or(at), unresolved }
    }

    fn is_due(&self, opened: Option<Timestamp>, now: Timestamp) -> bool { self.due <= now || opened.is_some_and(|opened| self.at < opened) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DATABASES]

impl Snapshot {
    pub(super) fn owned_databases(&self) -> impl Iterator<Item = (Database, &Address)> {
        let servers = self.services.instances.iter().filter(|(name, held)| self.hosted_server(&held.address(name).child(Segment::Runtime)).is_none());
        let owned = servers.filter_map(|(name, held)| Some((name, held.ownership.as_deref().filter(|ownership| matches!(ownership.engine, Engine::Postgres(_)))?)));
        owned.flat_map(|(instance, ownership)| ownership.shares.iter().map(move |(name, owner)| (Database { instance: instance.clone(), name: name.clone() }, owner)))
    }

    fn settled_database(&self, owner: &Address) -> Option<&databases::Database> {
        let record = self.record(owner).filter(|record| record.open().is_none())?;
        databases::Database::work(&record.current.as_ref()?.work).filter(|_| !recovery::paused(self).contains(owner))
    }
}

impl Operator<'_> {
    fn is_in_service(&self, state: &Snapshot, instance: &Name) -> bool {
        let machine = state.writer(instance).ok().and_then(|server| server.machine).map(Id::name);
        let declared = self.environment.into_iter().flat_map(|environment| &environment.machines).find(|declared| Some(declared.id.name()) == machine);
        declared.is_some_and(|declared| state.availability(declared).accepts_work())
    }
}

fn opened(environment: &Environment, now: Timestamp) -> Option<Timestamp> { environment.maintenance.as_ref()?.window(now).map(|(opens, _)| opens) }

// --- [STRUCTURES]

pub(crate) async fn advance_structures(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let operator = Operator::connecting(run, document, Some(target::environment(document, environment)?), host);
    let state = operator.state().await?;
    let paused = recovery::paused(&state);
    let structured = state.owned_databases().filter_map(|(database, owner)| {
        let structure = databases::Database::work(state.work(owner)?)?.structure.as_ref()?;
        (!state.is_stopped() && !paused.contains(owner)).then_some((database.instance, [(database.name, owner, structure)]))
    });
    let advancing = stream::iter(grouped::<_, _, Vec<_>>(structured)).map(async |(instance, databases)| {
        let advanced = advance_on(run, &operator, &instance, databases).await;
        advanced.err().filter(|failure| operator.is_in_service(&state, &instance) || !failure.class().is_transient())
    });
    DeploymentError::all(advancing.buffer_unordered(run.parallel.get()).filter_map(ready).collect::<Vec<_>>().await)
}

async fn advance_on(run: &Run, operator: &Operator<'_>, instance: &RecordedName, databases: Vec<(String, &Address, &Structure)>) -> Result<(), DeploymentError> {
    let advancing = operator.serve(run, RecordSource::Store, instance, async |target| {
        let server = target.postgres()?;
        let advancing = stream::iter(databases).map(async |(name, owner, structure)| {
            let created = if structure.partitions.is_empty() { Ok(()) } else { create(&server, &name, structure).await };
            let filled = fill(&server, &name, owner, structure).await;
            DeploymentError::all([created, filled].into_iter().filter_map(Result::err)).map_err(|failure| failure.at(owner.clone()))
        });
        DeploymentError::all(advancing.buffer_unordered(server.concurrency.get()).collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    });
    advancing.await
}

async fn fill(server: &Server<'_>, database: &str, owner: &Address, structure: &Structure) -> Result<(), DeploymentError> {
    let report = server.fill_columns(database, structure.lock_timeout.into()).await?;
    report.done.iter().for_each(|step| tracing::info!(%owner, %step, "went on with a backfill"));
    DeploymentError::all(report.left.into_iter().filter(|remainder| !remainder.is_transient()).filter_map(failed))
}

pub(super) async fn create(server: &Server<'_>, database: &str, structure: &Structure) -> Result<(), DeploymentError> {
    let report = server.create_partitions(database, &structure.partitioned(), structure.lock_timeout.into()).await?;
    DeploymentError::all(report.left.into_iter().filter_map(failed))
}

fn failed(remainder: Remainder) -> Option<DeploymentError> { if let Remainder::Failed { step, source } = remainder { Some(DeploymentError::from(source).during(step.to_string())) } else { None } }

// --- [MAINTENANCE]

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let named = target::environment(document, environment)?;
    let (operator, now) = (Operator::connecting(run, document, Some(named), host), Timestamp::now());
    let state = operator.state().await?;
    let owned = state.owned_databases().map(|(database, owner)| (owner, database)).collect::<BTreeMap<_, _>>();
    let former = state.maintenance.keys().filter(|owner| !owned.contains_key(owner)).cloned().collect::<Vec<_>>();
    if !former.is_empty() {
        record(run, &operator, former.into_iter().map(|owner| (owner, None)).collect()).await?;
    }
    let opened = opened(named, now);
    let due = owned.into_iter().map(|(owner, database)| (state.maintenance.get(owner), owner, database));
    let due = due.filter(|(last, ..)| !state.is_stopped() && last.is_none_or(|last| last.is_due(opened, now))).sorted_by_key(|(last, ..)| last.map(|last| last.due));
    let servers = grouped::<_, _, Vec<_>>(due.map(|(_, owner, database)| (database.instance.clone(), [(database, owner)])));
    let run = &run.unlimited();
    let maintaining = stream::iter(servers.into_values()).map(async |databases| {
        let maintained = stream::iter(databases).map(Ok).try_for_each(async |(database, owner)| maintain(run, &operator, named, &database, owner).await);
        maintained.await.err().filter(|failure| !failure.class().is_transient())
    });
    DeploymentError::all(maintaining.buffer_unordered(run.parallel.get()).filter_map(ready).collect::<Vec<_>>().await)
}

async fn maintain(run: &Run, operator: &Operator<'_>, environment: &Environment, database: &Database, owner: &Address) -> Result<(), DeploymentError> {
    let (state, at) = (operator.state().await?, Timestamp::now());
    let Some(recorded) = state.settled_database(owner).filter(|_| operator.is_in_service(&state, &database.instance)) else { return Ok(()) };
    let databases::Database { structure, limits, .. } = recorded;
    let partitions = structure.as_ref().map_or_default(Structure::partitioned);
    let lock_timeout = structure.as_ref().map_or(LOCK_TIMEOUT, |structure| structure.lock_timeout.into());
    let policy = Policy { partitions: &partitions, repacking: Some(Repacking { unused_space: limits.unused_space, .. }), lock_timeout };
    let proceed = async |step: &Step, _: &zirbana_postgres::maintenance::Report| match step.action {
        Action::Repack { .. } => opened(environment, Timestamp::now()).is_some(),
        Action::Detach | Action::Drop => operator.state().await.is_ok_and(|current| current.settled_database(owner) == Some(recorded)),
        Action::Create | Action::Fill | Action::Retain | Action::Refresh | Action::Analyze => true,
    };
    let maintaining = operator.serve(run, RecordSource::Store, &database.instance, async |target| Ok(target.postgres()?.maintain(&database.name, &policy, proceed).await?));
    let (findings, unreached) = match maintaining.await {
        Ok(report) => {
            report.done.iter().for_each(|step| tracing::info!(%owner, %step, "maintained"));
            (report.left.iter().filter_map(|remainder| Finding::of(remainder, environment.maintenance.is_some())).collect::<Vec<_>>(), None)
        }
        Err(ended @ DeploymentError::Ended { .. }) => return Err(ended),
        Err(failure) if failure.class().is_transient() => {
            let former = state.maintenance.get(owner).into_iter().flat_map(|last| last.unresolved.iter().cloned().map(Finding::Unresolved));
            (iter::once(Finding::Transient).chain(former).collect(), Some(failure))
        }
        Err(failure) => (vec![Finding::Unresolved(Report::new(&failure).to_string())], None),
    };
    let maintenance = Maintenance::new(at, partitions.values().copied(), findings);
    record(run, operator, BTreeMap::from([(owner.clone(), Some(maintenance))])).await?;
    unreached.map_or(Ok(()), Err)
}

async fn record(run: &Run, operator: &Operator<'_>, maintained: BTreeMap<Address, Option<Maintenance>>) -> Result<(), DeploymentError> {
    let scope = Scope::write(maintained.keys().map(Address::operation));
    let recording = operator.claimed(run, scope, "record the maintenance of databases", async |claim| {
        let recording = claim.update(|draft| {
            maintained.into_iter().for_each(|(owner, maintenance)| match maintenance {
                Some(maintenance) => drop(draft.maintenance.insert(owner, maintenance)),
                None => drop(draft.maintenance.remove(&owner)),
            });
            Ok(())
        });
        recording.await
    });
    recording.await
}
