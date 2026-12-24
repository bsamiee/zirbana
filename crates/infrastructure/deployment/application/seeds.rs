use std::collections::BTreeSet;

use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::sync::Mutex;
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::errors::grouped;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana_docker::{Daemon, Docker, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::Instance;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{DatabaseIdentity, NativeReceipt, Operation, OperationAction, OperationId, OperationTarget, Revision};

use super::{LaunchFailure, image, task};
use crate::DeploymentError;
use crate::record::{Deployed, Record};
use crate::services::Services;
use crate::services::postgres::tools;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn reconcile(
    services: &Services<'_>,
    (docker, record): (&Docker, &Record),
    omitted_receivers: &BTreeSet<String>,
    definition @ (_, instances): (&Document, &[Instance]),
    scope @ (_, assigned): (Revision, Option<(&BTreeSet<Id<{ Kind::App }>>, &Id<{ Kind::Machine }>)>),
    claim: &mut Claim<'_, Deployed>,
) -> Result<Vec<DeploymentError>, DeploymentError> {
    let shared = Mutex::new(&mut *claim);
    let (created, failures) = services.reconcile(docker, record, omitted_receivers, async |instance, created| intend(definition, (instance, created), scope, *shared.lock().await).await).await?;
    let pending = claim.state().journal().unsettled().filter_map(|(id, operation)| match (&id.target, id.action) {
        (OperationTarget::DatabaseSeed { instance, database }, OperationAction::Create)
            if operation.machine() == assigned.map(|(_, machine)| machine)
                && instances.iter().any(|held| held.name() == instance)
                && (failures.is_none() || created.contains(&(instance.clone(), database.clone()))) =>
        {
            let owner = latest_tasks(operation, instance).ok().flatten().and_then(|tasks| tasks.first().map(|task| task.app.name().clone()));
            Some((id.clone(), owner.unwrap_or_else(|| instance.clone())))
        }
        _ => None,
    });
    let pending = pending.collect::<Vec<_>>();
    let mut unrecorded = Vec::new();
    for (id, app) in pending {
        match repair(docker, services.project, claim, &id).await {
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            repaired => unrecorded.extend(repaired.err().map(|source| LaunchFailure { app, source: Box::new(source) })),
        }
    }
    Ok(failures.map(DeploymentError::Driver).into_iter().chain(NEVec::try_from_vec(unrecorded).map(DeploymentError::Applications)).collect())
}

async fn intend(
    (document, instances): (&Document, &[Instance]),
    (instance, created): (&Name, &BTreeSet<String>),
    (revision, assigned): (Revision, Option<(&BTreeSet<Id<{ Kind::App }>>, &Id<{ Kind::Machine }>)>),
    claim: &mut Claim<'_, Deployed>,
) -> Result<(), DeploymentError> {
    let bindings = Bindings::new(instances);
    let requested = requests(document).filter(|(app, ..)| assigned.is_none_or(|(apps, _)| apps.contains(&app.id))).filter_map(|(app, process, _, key)| {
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
                        let recorded = latest_tasks(operation, instance)?.unwrap_or_default();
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
                journal.receive(&id, NativeReceipt::ProviderOperation { locator: instance.to_string(), operation: serde_json::to_value(tasks)? })?;
            }
            Ok(())
        })
        .await
}

pub(crate) async fn repair(docker: &Docker, project: &Project, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let OperationTarget::DatabaseSeed { instance, database: native_name } = &id.target else { return Ok(false) };
    let Some(operation) = claim.state().journal().get(id).filter(|operation| operation.outcome().is_none()) else { return Ok(false) };
    let Some(tasks) = latest_tasks(operation, instance)? else { return Ok(false) };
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
            journal.complete(id, NativeReceipt::ProviderAllocation { identity: database.to_string(), receipt: serde_json::to_value(database)? }, now)?;
            Ok::<_, DeploymentError>(true)
        })
        .await
}

pub(super) async fn run(
    target @ (docker, _, project): (&Docker, &Daemon, &Project),
    (document, instances): (&Document, &[Instance]),
    (claim, record): (&mut Claim<'_, Deployed>, &Record),
    image: &impl AsyncFn(&App) -> Result<image::Runnable, DeploymentError>,
    selected: &[Id<{ Kind::App }>],
) -> Result<Vec<LaunchFailure>, DeploymentError> {
    let bindings = Bindings::new(instances);
    let mut failures = Vec::<LaunchFailure>::new();
    for (app, name, process, request) in requests(document).filter(|(app, ..)| selected.contains(&app.id)) {
        if failures.iter().any(|failed| failed.app == *app.id.name()) {
            continue;
        }
        let seeding = async {
            let unbound = || DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("{name} has no bound database request {request}") };
            let (instance, native_name) = binding(app, &bindings, request)?.ok_or_else(unbound)?;
            let database = database_identity(docker, project, instance, native_name).await?;
            check_cluster(record, instance, native_name, database)?;
            let Some((operation, _)) = recorded(claim.state(), &OperationTarget::Seed { app: app.id.clone(), process: name.clone(), database }) else { return Ok(()) };
            let operation = operation.clone();
            let prepare = async { Ok((image(app).await?, super::configuration::local(document, app, instances, record)?)) };
            Box::pin(task::run(target, app, (&name, process), prepare, (None, None), &operation, claim)).await
        };
        match seeding.await {
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            seeded => failures.extend(seeded.err().map(|source| LaunchFailure { app: app.id.name().clone(), source: Box::new(source) })),
        }
    }
    Ok(failures)
}

fn latest_tasks(entry: &Operation, instance: &Name) -> Result<Option<BTreeSet<ProcessReference>>, DeploymentError> {
    entry
        .receipts()
        .iter()
        .rev()
        .find_map(|receipt| match receipt {
            NativeReceipt::ProviderOperation { locator, operation } if locator == instance.as_ref() => Some(serde_path_to_error::deserialize(operation)),
            _ => None,
        })
        .transpose()
        .map_err(DeploymentError::from)
}

pub(crate) async fn database_identity(docker: &Docker, project: &Project, instance: &Name, database: &str) -> Result<DatabaseIdentity, DeploymentError> {
    let unit = crate::ownership::unit(project, instance, None).map_err(PlanError::from)?;
    Ok(tools::database_identity(docker, &unit, database).await?)
}

pub(crate) fn check_cluster(record: &Record, instance: &Name, native_name: &str, database: DatabaseIdentity) -> Result<(), DeploymentError> {
    match record.instances.get(instance).and_then(|held| held.system_identifier) {
        Some(expected) if database.cluster != expected =>
            Err(DeploymentError::Unsupported { target: instance.clone(), reason: format!("database `{native_name}` reports cluster {}, expected recorded cluster {expected}", database.cluster) }),
        _ => Ok(()),
    }
}

fn requests(document: &Document) -> impl Iterator<Item = (&App, Name, &Process, &Key)> {
    document.apps.iter().flat_map(|app| {
        app.processes().filter_map(move |(name, process)| match &process.run {
            Trigger::Seed(database) => Some((app, name.clone(), process, database)),
            Trigger::Continuous | Trigger::Release => None,
        })
    })
}

pub(crate) fn binding<'instance>(app: &'instance App, bindings: &Bindings<'instance, ServiceEngine>, database: &Key) -> Result<Option<(&'instance Name, &'instance str)>, DeploymentError> {
    match bindings.get(app, database) {
        Ok(Some(Binding::Service(bound))) => Ok(Some((bound.instance.name(), &bound.share.native_name))),
        Err(PlanError::Unbound { .. }) | Ok(Some(Binding::Process(_)) | None) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn recorded<'state>(state: &'state Snapshot<Deployed>, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    state.journal().latest_where(target, |id, _| id.action == OperationAction::Run)
}
