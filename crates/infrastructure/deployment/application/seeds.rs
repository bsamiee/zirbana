use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::sync::OnceCell;
use zirbana::app::App;
use zirbana::app::process::{Once, Process};
use zirbana::app::source::Source;
use zirbana::host::paths::{Directory, EngineHome, Location};
use zirbana::literal;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, LOCAL, ProcessReference};
use zirbana_docker::{Daemon, Docker, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Member;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::Instance;
use zirbana_state::environment::{Claim, ClaimStore, Snapshot};
use zirbana_state::journal::{DatabaseIdentity, NativeReceipt, Operation, OperationAction, OperationId, OperationTarget};
use zirbana_state::record::Record;
use zirbana_state::unit::Revision;

use super::{LaunchFailure, image, plain, process};
use crate::DeploymentError;
use crate::host::Host;
use crate::services::{database_identity, serving};

// --- [SEEDS] ---------------------------------------------------------------------------

pub(crate) async fn intend(
    document: &Document,
    instances: &[Instance],
    instance: &Name,
    plan: &crate::shares::SharePlan,
    revision: Revision,
    assigned: Option<(&BTreeSet<Id<{ Kind::App }>>, &Id<{ Kind::Machine }>)>,
    claim: &mut Claim<'_>,
) -> Result<(), DeploymentError> {
    let crate::shares::SharePlan::Databases(plan) = plan else { return Ok(()) };
    let created = plan
        .server
        .changes
        .iter()
        .filter_map(|step| match step {
            zirbana_postgres::DatabaseChange::CreateDatabase { database, .. } => Some(database.as_str()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let bindings = Bindings::new(instances);
    let mut operations = BTreeMap::<_, Vec<_>>::new();
    for (app, process, _, database) in requests(document).filter(|(app, ..)| assigned.is_none_or(|(apps, _)| apps.contains(&app.id))) {
        if let Some((owner, spelling)) = binding(app, &bindings, database)?
            && owner == instance
            && created.contains(spelling)
        {
            operations.entry(spelling.to_owned()).or_default().push(ProcessReference { app: app.id.clone(), process });
        }
    }
    if operations.is_empty() {
        Ok(())
    } else {
        claim
            .update(|state| {
                let journal = state.journal_mut();
                let now = Timestamp::now();
                let machine = assigned.map(|(_, machine)| machine);
                for (database, tasks) in operations {
                    let target = OperationTarget::DatabaseSeed { instance: instance.clone(), database: database.clone() };
                    match journal.unsettled_for(&target, OperationAction::Create) {
                        Some((prior_id, prior_op)) => {
                            if prior_op.machine() != machine {
                                return Err(DeploymentError::Unsupported {
                                    target: instance.clone(),
                                    reason: format!("database seed creation for {instance}/{database} is already pending on another machine ({prior_id})"),
                                });
                            }
                            let prior_tasks = latest_tasks(prior_op, instance)?.unwrap_or_default();
                            let prior_len = prior_tasks.len();
                            let mut merged = prior_tasks;
                            for task in tasks {
                                if !merged.contains(&task) {
                                    merged.push(task);
                                }
                            }
                            if merged.len() != prior_len {
                                let prior_id = prior_id.clone();
                                journal.receive(&prior_id, NativeReceipt::ProviderOperation { locator: instance.to_string(), operation: serde_json::to_value(merged)? })?;
                            }
                        }
                        None => {
                            let mut id = OperationId { revision, target, action: OperationAction::Create };
                            if journal.get(&id).is_some() {
                                id.revision = Revision::new(now);
                            }
                            journal.intend(&id, now, machine.cloned())?;
                            journal.receive(&id, NativeReceipt::ProviderOperation { locator: instance.to_string(), operation: serde_json::to_value(tasks)? })?;
                        }
                    }
                }
                Ok::<_, DeploymentError>(())
            })
            .await
    }
}

pub(crate) async fn acknowledge(
    (docker, project): (&Docker, &Project),
    document: &Document,
    instances: &[Instance],
    (created, reconciled): (&BTreeSet<(Name, String)>, bool),
    assigned: Option<(&BTreeSet<Id<{ Kind::App }>>, &Id<{ Kind::Machine }>)>,
    claim: &mut Claim<'_>,
) -> Result<(), DeploymentError> {
    let bindings = Bindings::new(instances);
    let requested = requests(document).filter(|(app, ..)| assigned.is_none_or(|(apps, _)| apps.contains(&app.id)));
    let mut failures = Vec::new();
    let mut owners = BTreeMap::new();
    for (app, _, _, database) in requested {
        match binding(app, &bindings, database) {
            Ok(Some(database)) => {
                owners.entry(database).or_insert(app.id.name());
            }
            Ok(None) => (),
            Err(source) => failures.push(LaunchFailure { app: app.id.name().clone(), source: Box::new(source) }),
        }
    }
    let machine = assigned.map(|(_, machine)| machine);
    let pending = claim
        .state()
        .journal()
        .unsettled()
        .filter_map(|(id, operation)| match (&id.target, id.action) {
            (OperationTarget::DatabaseSeed { instance, database }, OperationAction::Create)
                if operation.machine() == machine && instances.iter().any(|held| held.name() == instance) && (created.contains(&(instance.clone(), database.clone())) || reconciled) =>
            {
                let owner = owners
                    .get(&(instance, database.as_str()))
                    .map(|name| (*name).clone())
                    .or_else(|| latest_tasks(operation, instance).ok().flatten()?.into_iter().next().map(|task| task.app.name().clone()))
                    .unwrap_or_else(|| instance.clone());
                Some((id.clone(), owner))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    for (known, owner) in pending {
        match repair(docker, project, claim, &known).await {
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(source) => failures.push(LaunchFailure { app: owner, source: Box::new(source) }),
            Ok(_) => (),
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Applications(failures)))
}

pub(crate) async fn repair(docker: &Docker, project: &Project, claim: &mut Claim<'_>, id: &OperationId) -> Result<bool, DeploymentError> {
    let OperationTarget::DatabaseSeed { instance, database: spelling } = &id.target else { return Ok(false) };
    let Some(operation) = claim.state().journal().get(id).filter(|operation| operation.outcome().is_none()) else { return Ok(false) };
    let Some(tasks) = latest_tasks(operation, instance)? else { return Ok(false) };
    let machine = operation.machine().cloned();
    let database = database_identity(docker, project, instance, spelling).await?;
    claim
        .update(|state| {
            if state.journal().get(id).is_none_or(|current| current.outcome().is_some()) {
                return Ok(false);
            }
            check_cluster(&state.record, instance, spelling, database)?;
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
    target @ (docker, daemon, project): (&Docker, &Daemon, &Project),
    (document, host): (&Document, &Host),
    instances: &[Instance],
    record: &Record,
    bound: NonZero<usize>,
    selected: &[Id<{ Kind::App }>],
) -> Result<Vec<LaunchFailure>, DeploymentError> {
    let mut seeds = requests(document).filter(|(app, ..)| selected.contains(&app.id)).peekable();
    if seeds.peek().is_none() {
        return Ok(Vec::new());
    }
    claimed(document, host, async |claim| {
        let bindings = Bindings::new(instances);
        let (apps, snapshot) = (document.apps.iter().filter(|app| selected.contains(&app.id)).collect::<Vec<_>>(), OnceCell::new());
        let values = serving(record);
        let proxy = instances.iter().find(|instance| instance.category == zirbana::service::ServiceKind::ReverseProxy).map(Instance::name);
        let mut blocked = BTreeSet::new();
        let mut failures = Vec::new();
        for (app, name, process, request) in seeds {
            if blocked.contains(&app.id) {
                continue;
            }
            let outcome = async {
                let failure = |reason| DeploymentError::AppOption { app: app.id.name().clone(), reason };
                let (instance, spelling) = binding(app, &bindings, request)?.ok_or_else(|| failure(format!("{name} has no bound database request {request}")))?;
                let database = database_identity(docker, project, instance, spelling).await?;
                check_cluster(record, instance, spelling, database)?;
                let seed = OperationTarget::Seed { app: app.id.clone(), process: name.clone(), database };
                let operation = recorded(claim.state(), &seed).ok_or_else(|| failure(format!("{name} has no recorded intent for a newly created database")))?.0.clone();
                let prepare = async {
                    let input = match app.source {
                        Source::Image(_) => None,
                        Source::Base(_) | Source::Files(_) => Some(snapshot.get_or_try_init(|| image::input(host, &apps)).await?),
                    };
                    let image = image::image((docker, daemon), host, &document.backend, app, input, &plain(app, None), (None, bound)).await?;
                    let variables = super::runtime_values(document, app, instances, &values, proxy)?;
                    Ok((image, variables))
                };
                Box::pin(process::task(target, app, (&name, process), prepare, (None, None), &operation, claim)).await
            }
            .await;
            match outcome {
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(source) => {
                    blocked.insert(app.id.clone());
                    failures.push(LaunchFailure { app: app.id.name().clone(), source: Box::new(source) });
                }
                Ok(()) => (),
            }
        }
        Ok(failures)
    })
    .await
}

fn latest_tasks(entry: &Operation, instance: &Name) -> Result<Option<Vec<ProcessReference>>, DeploymentError> {
    entry
        .receipts()
        .iter()
        .rev()
        .find_map(|receipt| match receipt {
            NativeReceipt::ProviderOperation { locator, operation } if locator == instance.as_ref() => Some(serde_path_to_error::deserialize::<_, Vec<ProcessReference>>(operation)),
            _ => None,
        })
        .transpose()
        .map_err(DeploymentError::from)
}

pub(crate) fn check_cluster(record: &Record, instance: &Name, spelling: &str, database: DatabaseIdentity) -> Result<(), DeploymentError> {
    match record.instances.get(instance).and_then(|held| held.system_identifier) {
        Some(expected) if database.cluster != expected =>
            Err(DeploymentError::Unsupported { target: instance.clone(), reason: format!("database `{spelling}` reports cluster {}, expected recorded cluster {expected}", database.cluster) }),
        _ => Ok(()),
    }
}

fn requests(document: &Document) -> impl Iterator<Item = (&App, Name, &Process, &Key)> {
    document.apps.iter().flat_map(|app| {
        app.processes().filter_map(move |(name, process)| match &process.once {
            Once::Seed { database } => Some((app, name.clone(), process, database)),
            Once::Continuous | Once::Release => None,
        })
    })
}

pub(crate) fn binding<'instance>(app: &'instance App, bindings: &Bindings<'instance, Member>, database: &Key) -> Result<Option<(&'instance Name, &'instance str)>, DeploymentError> {
    match bindings.get(app, database) {
        Ok(Some(Binding::Service(bound))) => Ok(Some((bound.instance.name(), &bound.share.spelling))),
        Err(PlanError::Unbound { .. }) | Ok(Some(Binding::Process(_)) | None) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn recorded<'state>(state: &'state Snapshot, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    state.journal().latest_where(target, |id, _| id.action == OperationAction::Run)
}

pub(crate) async fn claimed<T>(document: &Document, host: &Host, apply: impl AsyncFnOnce(&mut Claim<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let home = EngineHome::User(&host.home).path(Location::Directory(Directory::Store));
    let store = ClaimStore::File { store: home, backend: document.backend.clone() };
    let mut claim = store.open(&literal!(Name, LOCAL), &host.claimant("record local seed progress")?).await?;
    let outcome = apply(&mut claim).await;
    crate::host::released(claim, outcome).await
}
