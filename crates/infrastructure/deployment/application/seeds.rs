use std::collections::BTreeSet;

use futures::future::OptionFuture;
use jiff::Timestamp;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::errors::grouped;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana_docker::{Docker, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::Instance;
use zirbana_postgres::docker::{Identity, identity};
use zirbana_state::records::Revision;

use crate::DeploymentError;
use crate::journal::{DatabaseIdentity, NativeReceipt, Operation, OperationAction, OperationId, OperationTarget};
use crate::record::Record;
use crate::services::Services;
use crate::state::{Claim, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn reconcile(
    services: &Services<'_>,
    (docker, record): (&Docker, &Record),
    definition: (&Document, &[Instance]),
    scope @ (_, assigned): (Revision, Option<(&BTreeSet<Id<{ Kind::App }>>, &Id<{ Kind::Machine }>)>),
    retires: bool,
    claim: &Claim,
    settled: impl AsyncFn(&Address, Result<(), DeploymentError>),
) -> Result<Vec<(Address, DeploymentError)>, DeploymentError> {
    let seeded = async |instance: &Name, database: &str| {
        let target = OperationTarget::DatabaseSeed { instance: instance.clone(), database: database.to_owned() };
        let state = claim.state();
        let pending = state.journal().unsettled_for(&target, OperationAction::Create).filter(|(_, held)| held.machine() == assigned.map(|(_, machine)| machine));
        OptionFuture::from(pending.map(|(id, _)| repair(docker, services.project, claim, id))).await.transpose().map(drop)
    };
    let intended = async |instance: &Name, created: &BTreeSet<String>| intend(definition, (instance, created), scope, claim).await;
    let finished = async |(instance, database): (&Name, &str), owner: &Address, result: Result<(), DeploymentError>| {
        let result = match result {
            Ok(()) => seeded(instance, database).await,
            failed => failed,
        };
        settled(owner, result).await;
    };
    services.reconcile(docker, record, retires, intended, finished).await
}

async fn intend(
    (document, instances): (&Document, &[Instance]),
    (instance, created): (&Name, &BTreeSet<String>),
    (revision, assigned): (Revision, Option<(&BTreeSet<Id<{ Kind::App }>>, &Id<{ Kind::Machine }>)>),
    claim: &Claim,
) -> Result<(), DeploymentError> {
    let bindings = Bindings::new(instances);
    let requested = requests(document).filter(|(app, ..)| assigned.is_none_or(|(apps, _)| apps.contains(&app.id))).filter_map(|(app, process, key)| {
        let task = |(owner, database): (&Name, &str)| (owner == instance && created.contains(database)).then(|| (database.to_owned(), [ProcessReference { app: app.id.clone(), process }]));
        binding(app, &bindings, key).map(|bound| bound.and_then(task)).transpose()
    });
    let requested = grouped::<_, _, BTreeSet<_>>(requested.collect::<Result<Vec<_>, _>>()?);
    if requested.is_empty() {
        return Ok(());
    }
    claim
        .update(|state| {
            let (journal, now, machine) = (state.journal_mut(), Timestamp::now(), assigned.map(|(_, machine)| machine));
            for (database, mut tasks) in requested {
                let target = OperationTarget::DatabaseSeed { instance: instance.clone(), database };
                let id = match journal.unsettled_for(&target, OperationAction::Create) {
                    Some((id, operation)) if operation.machine() != machine => {
                        let reason = format!("{target} is already pending on another machine ({id})");
                        return Err(DeploymentError::Unsupported { target: instance.clone(), reason });
                    }
                    Some((id, operation)) => {
                        let recorded = latest_tasks(operation).cloned().unwrap_or_default();
                        if tasks.is_subset(&recorded) {
                            continue;
                        }
                        tasks.extend(recorded);
                        id.clone()
                    }
                    None => {
                        let id = OperationId { revision, target, action: OperationAction::Create };
                        let id = if journal.get(&id).is_some() { OperationId { revision: Revision::new(now), ..id } } else { id };
                        journal.intend(&id, now, machine.cloned())?;
                        id
                    }
                };
                journal.receive(&id, NativeReceipt::SeedTasks(tasks))?;
            }
            Ok(())
        })
        .await
}

pub(crate) async fn repair(docker: &Docker, project: &Project, claim: &Claim, id: &OperationId) -> Result<bool, DeploymentError> {
    let OperationTarget::DatabaseSeed { instance, database: native_name } = &id.target else { return Ok(false) };
    let held = claim.state();
    let Some(operation) = held.journal().get(id).filter(|operation| operation.outcome().is_none()) else { return Ok(false) };
    let Some(tasks) = latest_tasks(operation).cloned() else { return Ok(false) };
    let machine = operation.machine().cloned();
    let database = database_identity(docker, project, instance, native_name).await?;
    claim
        .update(|state| {
            if state.journal().get(id).is_none_or(|current| current.outcome().is_some()) {
                return Ok(false);
            }
            check_cluster(&state.contents.record, instance, native_name, database)?;
            let now = Timestamp::now();
            let intents = tasks
                .into_iter()
                .filter_map(|ProcessReference { app, process }| {
                    let target = OperationTarget::Seed { app, process, database };
                    recorded(state, &target).is_none().then_some(OperationId { revision: id.revision, target, action: OperationAction::Run })
                })
                .collect::<Vec<_>>();
            let journal = state.journal_mut();
            for task in intents {
                journal.intend(&task, now, machine.clone())?;
            }
            journal.complete(id, NativeReceipt::Database(database), now)?;
            Ok::<_, DeploymentError>(true)
        })
        .await
}

pub(crate) async fn requested(
    (docker, project): (&Docker, &Project),
    app: &App,
    (process, key): (&Name, &Key),
    instances: &[Instance],
    state: &Snapshot,
) -> Result<Option<OperationId>, DeploymentError> {
    let unbound = || DeploymentError::Unsupported { target: app.id.name().clone(), reason: format!("{process} has no bound database request {key}") };
    let (instance, native_name) = binding(app, &Bindings::new(instances), key)?.ok_or_else(unbound)?;
    let database = database_identity(docker, project, instance, native_name).await?;
    check_cluster(&state.contents.record, instance, native_name, database)?;
    Ok(recorded(state, &OperationTarget::Seed { app: app.id.clone(), process: process.clone(), database }).map(|(id, _)| id.clone()))
}

fn latest_tasks(entry: &Operation) -> Option<&BTreeSet<ProcessReference>> {
    entry.receipts().iter().rev().find_map(|receipt| if let NativeReceipt::SeedTasks(tasks) = receipt { Some(tasks) } else { None })
}

pub(crate) async fn database_identity(docker: &Docker, project: &Project, instance: &Name, database: &str) -> Result<DatabaseIdentity, DeploymentError> {
    let unit = crate::ownership::unit(project, instance, None)?;
    let Identity { system: cluster, oid } = identity(docker, &unit, database).await?;
    Ok(DatabaseIdentity { cluster, oid })
}

fn check_cluster(record: &Record, instance: &Name, native_name: &str, database: DatabaseIdentity) -> Result<(), DeploymentError> {
    match record.instances.get(instance).and_then(|held| held.system_identifier) {
        Some(expected) if database.cluster != expected =>
            Err(DeploymentError::Unsupported { target: instance.clone(), reason: format!("database `{native_name}` reports cluster {}, expected recorded cluster {expected}", database.cluster) }),
        _ => Ok(()),
    }
}

fn requests(document: &Document) -> impl Iterator<Item = (&App, Name, &Key)> {
    document.apps.iter().flat_map(|app| {
        app.processes().filter_map(move |(name, process)| match &process.run {
            Trigger::Seed(database) => Some((app, name.clone(), database)),
            Trigger::Continuous | Trigger::Release => None,
        })
    })
}

fn binding<'instance>(app: &'instance App, bindings: &Bindings<'instance, ServiceEngine>, database: &Key) -> Result<Option<(&'instance Name, &'instance str)>, DeploymentError> {
    match bindings.get(app, database) {
        Ok(Some(Binding::Service(bound))) => Ok(Some((bound.instance.name(), &bound.share.native_name))),
        Err(PlanError::Unbound { .. }) | Ok(Some(Binding::Process(_)) | None) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn recorded<'state>(state: &'state Snapshot, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    state.journal().latest_where(target, |id, _| id.action == OperationAction::Run)
}
