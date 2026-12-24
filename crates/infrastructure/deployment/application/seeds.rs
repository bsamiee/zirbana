use std::collections::BTreeSet;

use itertools::Either;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana_docker::{Docker, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::Instance;
use zirbana_postgres::docker::{Identity, identity};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::Action;

use super::task::{Attempt, DatabaseIdentity, Purpose, Task};
use crate::DeploymentError;
use crate::record::Record;
use crate::services::Services;
use crate::state::Claim;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn reconcile(
    services: &Services<'_>,
    (docker, record): (&Docker, &Record),
    definition: (&Document, &[Instance]),
    assigned: Option<(&BTreeSet<Id<{ Kind::App }>>, &Id<{ Kind::Machine }>)>,
    retires: bool,
    claim: &Claim,
    settled: impl Fn(&Address, Result<(), DeploymentError>),
) -> Result<Vec<(Address, DeploymentError)>, DeploymentError> {
    let intended = async |instance: &Name, created: &BTreeSet<String>| intend(definition, (instance, created), assigned, claim).await;
    services.reconcile(docker, record, retires, intended, settled).await
}

async fn intend(
    (document, instances): (&Document, &[Instance]),
    (instance, created): (&Name, &BTreeSet<String>),
    assigned: Option<(&BTreeSet<Id<{ Kind::App }>>, &Id<{ Kind::Machine }>)>,
    claim: &Claim,
) -> Result<(), DeploymentError> {
    let bindings = Bindings::new(instances);
    let requested = requests(document).filter(|(app, ..)| assigned.is_none_or(|(apps, _)| apps.contains(&app.id))).filter_map(|(app, process, key)| {
        let task = |(owner, database): (&Name, &str)| {
            let purpose = Purpose::Database { instance: owner.clone(), name: database.to_owned(), identity: None };
            (owner == instance && created.contains(database))
                .then(|| (Address::from(&ProcessReference { app: app.id.clone(), process }), Attempt::new(purpose, assigned.map(|(_, machine)| machine.clone()))))
        };
        binding(app, &bindings, key).map(|bound| bound.and_then(task)).transpose()
    });
    let requested = requested.collect::<Result<Vec<_>, _>>()?;
    if requested.is_empty() {
        return Ok(());
    }
    claim
        .update(|state| {
            requested.into_iter().try_for_each(|(address, attempt)| {
                let attempt = serde_json::to_value(attempt)?;
                state.records.entry(address).or_default().intend(Action::Run, serde_json::Value::Null, attempt);
                Ok(())
            })
        })
        .await
}

pub(super) async fn attempt(task: &Task<'_>, key: &Key, step: &Step<'_, Address, DeploymentError>) -> Result<Either<Outputs, Attempt>, DeploymentError> {
    let Some(sent) = step.receipt::<Attempt>()? else { return Ok(Either::Left(step.standing().cloned().unwrap_or_default())) };
    let unbound = || DeploymentError::Unsupported { target: task.app.id.name().clone(), reason: format!("{} has no bound database request {key}", task.name) };
    let (instance, name) = binding(task.app, &Bindings::new(task.instances), key)?.ok_or_else(unbound)?;
    let identity = match &sent.purpose {
        Purpose::Database { identity: Some(identity), .. } => *identity,
        _ => database_identity(task.host.docker, task.host.project, instance, name).await?,
    };
    let recorded = task.record.instances.get(instance).and_then(|held| held.system_identifier).filter(|&expected| expected != identity.cluster);
    recorded.map_or(Ok(()), |expected| {
        Err(DeploymentError::Unsupported { target: instance.clone(), reason: format!("database `{name}` reports cluster {}, expected recorded cluster {expected}", identity.cluster) })
    })?;
    Ok(Either::Right(Attempt { purpose: Purpose::Database { instance: instance.clone(), name: name.to_owned(), identity: Some(identity) }, ..sent }))
}

pub(crate) async fn database_identity(docker: &Docker, project: &Project, instance: &Name, database: &str) -> Result<DatabaseIdentity, DeploymentError> {
    let unit = crate::ownership::unit(project, instance, None)?;
    let Identity { system: cluster, oid } = identity(docker, &unit, database).await?;
    Ok(DatabaseIdentity { cluster, oid })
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
        Ok(Some(Binding::Service(bound))) => Ok(Some((bound.instance.name(), bound.share.object()))),
        Err(PlanError::Unbound { .. }) | Ok(Some(Binding::Process(_)) | None) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
