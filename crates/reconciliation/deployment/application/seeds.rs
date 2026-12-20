use core::num::NonZero;
use std::collections::BTreeSet;

use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::sync::OnceCell;
use zirbana_docker::endpoint::{Daemon, Docker};
use zirbana_docker::project::Project;
use zirbana_document::literal;
use zirbana_document::application::{App, Once, Process};
use zirbana_document::application::source::Source;
use zirbana_document::definition::Document;
use zirbana_document::identity::{Id, Kind, LOCAL};
use zirbana_document::names::{Key, Name};
use zirbana_plan::connection::{Binding, bindings};
use zirbana_plan::folder::{EngineHome, Own, Subfolder, kept};
use zirbana_plan::instances::Instance;
use zirbana_plan::error::PlanError;
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState, EnvironmentStore};
use zirbana_state::journal::{Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::record::Record;

use super::{ApplicationFailure, image, plain, process};
use crate::services::{database_identity, serving};
use crate::error::DeploymentError;
use crate::host::Host;

// --- [SEEDS] ----------------------------------------------------------------------------

pub(crate) async fn register((docker, project): (&Docker, &Project), (document, host): (&Document, &Host), instances: &[Instance], created: &BTreeSet<(Name, String)>) -> Result<(), DeploymentError> {
    if created.is_empty() || requests(document).next().is_none() {
        return Ok(());
    }
    claimed(document, host, async |state, lock| acknowledge((docker, project), document, instances, created, Revision::new(host.started), None, (state, lock)).await).await
}

pub(crate) async fn acknowledge(
    (docker, project): (&Docker, &Project),
    document: &Document,
    instances: &[Instance],
    created: &BTreeSet<(Name, String)>,
    revision: Revision,
    assigned: Option<(&BTreeSet<Id<{ Kind::App }>>, &Id<{ Kind::Machine }>)>,
    (state, lock): (&mut EnvironmentState, &mut EnvironmentLock<'_>),
) -> Result<(), DeploymentError> {
    let requested = requests(document).filter(|(app, ..)| assigned.is_none_or(|(apps, _)| apps.contains(&app.id)));
    let mut failures = Vec::new();
    for (app, name, _, database) in requested {
        let written: Result<_, DeploymentError> = try {
            let Some((instance, spelling)) = binding(app, instances, database)?.filter(|&(instance, name)| created.contains(&(instance.clone(), name.to_owned()))) else { continue };
            let database = database_identity(docker, project, instance, spelling).await.map_err(DeploymentError::from)?;
            let target = OperationTarget::Seed { app: app.id.clone(), process: name, database };
            if recorded(state, &target).is_none() {
                let operation = OperationId { revision, target, action: OperationAction::Run };
                lock.intend(state, &operation, Timestamp::now(), assigned.map(|(_, machine)| machine.clone())).await.map_err(DeploymentError::from)?;
            }
        };
        match written {
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(source) => failures.push(ApplicationFailure { app: app.id.name().clone(), source: Box::new(source) }),
            Ok(()) => (),
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Applications(failures)))
}

pub(super) async fn run(
    target @ (docker, daemon, project): (&Docker, &Daemon, &Project),
    (document, host): (&Document, &Host),
    instances: &[Instance],
    record: &Record,
    bound: NonZero<usize>,
    selected: &[Id<{ Kind::App }>],
) -> Result<Vec<ApplicationFailure>, DeploymentError> {
    let mut seeds = requests(document).filter(|(app, ..)| selected.contains(&app.id)).peekable();
    if seeds.peek().is_none() {
        return Ok(Vec::new());
    }
    claimed(document, host, async |state, lock| {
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
                let (instance, spelling) = binding(app, instances, database)?.ok_or_else(|| failure(format!("{name} has no bound database request {database}")))?;
                let database = database_identity(docker, project, instance, spelling).await?;
                let seed = OperationTarget::Seed { app: app.id.clone(), process: name.clone(), database };
                let (operation, held) = recorded(state, &seed).ok_or_else(|| failure(format!("{name} has no recorded intent for a newly created database")))?;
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
                process::task(target, app, (&name, process), &image, &variables, None, None, &operation, state, lock).await
            }
            .await;
            match outcome {
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(source) => {
                    blocked.insert(app.id.clone());
                    failures.push(ApplicationFailure { app: app.id.name().clone(), source: Box::new(source) });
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

pub(crate) fn binding<'instance>(app: &'instance App, instances: &'instance [Instance], database: &Key) -> Result<Option<(&'instance Name, &'instance str)>, DeploymentError> {
    match bindings(app, instances).find_map(|(key, _, bound)| (key == database).then_some(bound)) {
        Some(Ok(Binding::Service(bound))) => Ok(Some((bound.instance.name(), &bound.share.spelling))),
        Some(Err(PlanError::Unbound { .. }) | Ok(Binding::Process(_))) | None => Ok(None),
        Some(Err(error)) => Err(error.into()),
    }
}

pub(crate) fn recorded<'state>(state: &'state EnvironmentState, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    state.journal().iter().find(|(id, _)| id.target == *target && id.action == OperationAction::Run)
}

async fn claimed<T>(document: &Document, host: &Host, apply: impl AsyncFnOnce(&mut EnvironmentState, &mut EnvironmentLock<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let home = kept(EngineHome::User(&host.home), Own::In(Subfolder::Store));
    let store = EnvironmentStore::File { store: &home, backend: &document.backend };
    let (mut state, mut lock) = store.open(&literal!(Name, LOCAL), &host.claimant("record local seed progress")?).await?;
    let outcome = apply(&mut state, &mut lock).await;
    crate::host::released(lock, outcome).await
}
