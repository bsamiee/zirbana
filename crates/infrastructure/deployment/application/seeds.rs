use core::num::NonZero;
use std::collections::BTreeSet;

use itertools::Either;
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana_docker::{Daemon, Docker, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::Instance;
use zirbana_postgres::docker::{Identity, identity};
use zirbana_provisioning::execution::{Outputs, Run, Step};
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};
use zirbana_provisioning::record::Record as Requests;

use super::task::{Attempt, DatabaseIdentity, Purpose};
use super::{image, task};
use crate::DeploymentError;
use crate::record::Record;
use crate::services::Services;
use crate::state::Claim;
use crate::storage::refused;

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
    let finished = async |_: (&Name, &str), owner: &Address, result: Result<(), DeploymentError>| settled(owner, result);
    services.reconcile(docker, record, retires, intended, finished).await
}

async fn intend(
    (document, instances): (&Document, &[Instance]),
    (instance, created): (&Name, &BTreeSet<String>),
    assigned: Option<(&BTreeSet<Id<{ Kind::App }>>, &Id<{ Kind::Machine }>)>,
    claim: &Claim,
) -> Result<(), DeploymentError> {
    let bindings = Bindings::new(instances);
    let requested = requests(document).filter(|(app, ..)| assigned.is_none_or(|(apps, _)| apps.contains(&app.id))).filter_map(|(app, process, _, key)| {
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

pub(super) async fn run(
    target @ (docker, _, project): (&Docker, &Daemon, &Project),
    (document, instances): (&Document, &[Instance]),
    (claim, record): (&Claim, &Record),
    image: &impl AsyncFn(&App) -> Result<image::Runnable, DeploymentError>,
    selected: &[Id<{ Kind::App }>],
) -> Result<Vec<(Name, DeploymentError)>, DeploymentError> {
    let bindings = Bindings::new(instances);
    let mut failures = Vec::<(Name, DeploymentError)>::new();
    for (app, name, process, request) in requests(document).filter(|(app, ..)| selected.contains(&app.id)) {
        if failures.iter().any(|(failed, _)| failed == app.id.name()) {
            continue;
        }
        let address = Address::from(&ProcessReference { app: app.id.clone(), process: name.clone() });
        let change = Change { address: address.clone(), action: Action::Run, reason: Reason::Requested, work: (), basis: claim.state().record(&address).and_then(Requests::basis), .. };
        let graph = Graph::new([change], []).map_err(|invalid| refused(&address, invalid.to_string()))?;
        let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: claim.into(), .. };
        let seeding = graph.execute(&run, async |step, ()| {
            let unbound = || DeploymentError::Unsupported { target: app.id.name().clone(), reason: format!("{name} has no bound database request {request}") };
            let bound = binding(app, &bindings, request)?.ok_or_else(unbound)?;
            match attempt((docker, project), record, bound, step).await? {
                Either::Left(outputs) => Ok(outputs),
                Either::Right(attempt) => {
                    let prepare = async { Ok((image(app).await?, super::configuration::local((document, project), app, instances, record)?)) };
                    Box::pin(task::run(target, app, (&name, process), prepare, None, (attempt, step))).await
                }
            }
        });
        failures.extend(crate::suppliers::failed(Box::pin(seeding).await).err().map(|error| (app.id.name().clone(), error)));
    }
    Ok(failures)
}

pub(crate) async fn attempt(
    (docker, project): (&Docker, &Project),
    record: &Record,
    (instance, name): (&Name, &str),
    step: &Step<'_, Address, DeploymentError>,
) -> Result<Either<Outputs, Attempt>, DeploymentError> {
    let Some(sent) = step.receipt::<Attempt>()? else { return Ok(Either::Left(step.standing().cloned().unwrap_or_default())) };
    let identity = match &sent.purpose {
        Purpose::Database { identity: Some(identity), .. } => *identity,
        _ => database_identity(docker, project, instance, name).await?,
    };
    check_cluster(record, instance, name, identity)?;
    Ok(Either::Right(Attempt { purpose: Purpose::Database { instance: instance.clone(), name: name.to_owned(), identity: Some(identity) }, ..sent }))
}

async fn database_identity(docker: &Docker, project: &Project, instance: &Name, database: &str) -> Result<DatabaseIdentity, DeploymentError> {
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
