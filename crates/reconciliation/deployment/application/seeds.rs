use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::sync::OnceCell;
use zirbana_docker::endpoint::{Daemon, Docker};
use zirbana_docker::project::Project;
use zirbana_document::catalog::Member;
use zirbana_document::literal;
use zirbana_document::application::{App, Once, Process};
use zirbana_document::application::source::Source;
use zirbana_document::definition::Document;
use zirbana_document::identity::{Id, Kind, LOCAL, ProcessReference};
use zirbana_document::names::{Key, Name};
use zirbana_plan::connection::{Binding, Bindings};
use zirbana_document::host::paths::{EngineHome, Location, Directory};
use zirbana_plan::services::Instance;
use zirbana_plan::PlanError;
use zirbana_state::unit::Revision;
use zirbana_state::environment::{Claim, Snapshot, ClaimStore};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::record::Record;

use super::{LaunchFailure, image, plain, process};
use crate::services::{database_identity, serving};
use crate::DeploymentError;
use crate::host::Host;

// --- [SEEDS] ----------------------------------------------------------------------------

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
    let created = plan.steps.iter().filter_map(|step| match step {
        zirbana_shares::postgres::Change::CreateDatabase { name, .. } => Some(name.as_str()),
        _ => None,
    }).collect::<BTreeSet<_>>();
    let bindings = Bindings::new(instances);
    let mut operations = BTreeMap::<_, Vec<_>>::new();
    for (app, process, _, database) in requests(document).filter(|(app, ..)| assigned.is_none_or(|(apps, _)| apps.contains(&app.id))) {
        if let Some((owner, spelling)) = binding(app, &bindings, database)? && owner == instance && created.contains(spelling) {
            operations.entry(spelling.to_owned()).or_default().push(ProcessReference { app: app.id.clone(), process });
        }
    }
    if operations.is_empty() { Ok(()) } else { claim.update(|state| {
        let journal = state.journal_mut();
        let now = Timestamp::now();
        for (database, tasks) in operations {
            let target = OperationTarget::DatabaseSeed { instance: instance.clone(), database };
            if journal.unsettled_for(&target, OperationAction::Create).is_none() {
                let id = OperationId { revision, target, action: OperationAction::Create };
                journal.intend(&id, now, assigned.map(|(_, machine)| machine.clone()))?;
                journal.receive(&id, NativeReceipt::ProviderOperation { locator: instance.to_string(), operation: serde_json::to_value(tasks)? })?;
            }
        }
        Ok::<_, DeploymentError>(())
    }).await }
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
            Ok(Some(database)) => { owners.entry(database).or_insert(app.id.name()); }
            Ok(None) => (),
            Err(source) => failures.push(LaunchFailure { app: app.id.name().clone(), source: Box::new(source) }),
        }
    }
    for ((instance, spelling), owner) in owners {
        let written: Result<_, DeploymentError> = try {
            let creation = OperationTarget::DatabaseSeed { instance: instance.clone(), database: spelling.to_owned() };
            let known = claim.state().journal().unsettled_for(&creation, OperationAction::Create).map(|(id, _)| id.clone());
            if let Some(known) = known && (created.contains(&(instance.clone(), spelling.to_owned())) || reconciled) {
                repair(docker, project, claim, &known).await?;
            }
        };
        match written {
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(source) => failures.push(LaunchFailure { app: owner.clone(), source: Box::new(source) }),
            Ok(()) => (),
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Applications(failures)))
}

pub(crate) async fn repair(docker: &Docker, project: &Project, claim: &mut Claim<'_>, id: &OperationId) -> Result<bool, DeploymentError> {
    let OperationTarget::DatabaseSeed { instance, database } = &id.target else { return Ok(false) };
    let Some(operation) = claim.state().journal().get(id).filter(|operation| operation.outcome().is_none()) else { return Ok(false) };
    let Some(tasks) = operation.receipts().iter().find_map(|receipt| match receipt {
        NativeReceipt::ProviderOperation { locator, operation } if locator == instance.as_ref() => Some(serde_path_to_error::deserialize::<_, Vec<ProcessReference>>(operation)),
        _ => None,
    }).transpose()? else { return Ok(false) };
    let machine = operation.machine().cloned();
    let database = database_identity(docker, project, instance, database).await?;
    claim.update(|state| {
        let now = Timestamp::now();
        let intents = tasks.into_iter().filter_map(|ProcessReference { app, process }| {
            let target = OperationTarget::Seed { app, process, database };
            recorded(state, &target).is_none().then_some(OperationId { revision: id.revision, target, action: OperationAction::Run })
        }).collect::<Vec<_>>();
        let journal = state.journal_mut();
        for operation in intents {
            journal.intend(&operation, now, machine.clone())?;
        }
        journal.complete(id, NativeReceipt::ProviderAllocation { identity: database.to_string(), receipt: serde_json::to_value(database)? }, now)?;
        Ok::<_, DeploymentError>(true)
    }).await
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
        let snapshot = OnceCell::new();
        let values = serving(record);
        let proxy = instances.iter().find(|instance| instance.category == zirbana_document::category::Category::ReverseProxy).map(Instance::name);
        let mut blocked = BTreeSet::new();
        let mut failures = Vec::new();
        for (app, name, process, database) in seeds {
            if blocked.contains(&app.id) {
                continue;
            }
            let outcome = async {
                let failure = |reason| DeploymentError::AppOption { app: app.id.name().clone(), reason };
                let (instance, spelling) = binding(app, &bindings, database)?.ok_or_else(|| failure(format!("{name} has no bound database request {database}")))?;
                let database = database_identity(docker, project, instance, spelling).await?;
                let seed = OperationTarget::Seed { app: app.id.clone(), process: name.clone(), database };
                let (operation, held) = recorded(claim.state(), &seed).ok_or_else(|| failure(format!("{name} has no recorded intent for a newly created database")))?;
                match held.outcome() {
                    Some(OperationOutcome::Applied) => return Ok(()),
                    Some(OperationOutcome::Rejected { reason }) => return Err(failure(reason.clone())),
                    None => (),
                }
                let operation = operation.clone();
                let input = match app.source {
                    Source::Image(_) => None,
                    Source::Base(_) | Source::Files(_) => Some(snapshot.get_or_try_init(|| image::input(&host.home, &host.root)).await?),
                };
                let image = image::image((docker, daemon), host, &document.backend, app, input, &plain(app, None), (None, bound)).await?;
                let variables = super::runtime_values(document, app, instances, &values, proxy)?;
                process::task(target, app, (&name, process), &image, &variables, None, None, &operation, claim).await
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
