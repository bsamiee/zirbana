use std::collections::BTreeSet;

use futures::future::OptionFuture;
use itertools::Either;
use tokio::sync::Mutex;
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
use crate::services::Services;
use crate::state::Claim;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Contents<'run> {
    pub docker: &'run Docker,
    pub document: &'run Document,
    pub instances: &'run [Instance],
    pub assigned: Option<(BTreeSet<Id<{ Kind::App }>>, &'run Id<{ Kind::Machine }>)>,
    pub proxies: &'run Mutex<()>,
    pub claim: &'run Claim,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Contents<'_> {
    pub(crate) async fn reconcile(&self, services: &Services<'_>, retires: bool, settled: impl Fn(&Address, Result<(), DeploymentError>)) -> Result<(), DeploymentError> {
        let _writing = OptionFuture::from(services.shares_a_proxy().then(|| self.proxies.lock())).await;
        let record = self.claim.state().contents.record.clone();
        let failures = services.reconcile(self.docker, &record, retires, async |instance, created| self.intend(instance, created).await, settled).await?;
        DeploymentError::all(failures.into_iter().map(|(_, error)| error))
    }

    async fn intend(&self, instance: &Name, created: &BTreeSet<String>) -> Result<(), DeploymentError> {
        let bindings = Bindings::new(self.instances);
        let seeded = self
            .document
            .apps
            .iter()
            .filter(|app| self.assigned.as_ref().is_none_or(|(apps, _)| apps.contains(&app.id)))
            .flat_map(|app| app.processes().filter_map(move |(name, process)| if let Trigger::Seed(key) = &process.run { Some((app, name, key)) } else { None }));
        let requested = seeded.filter_map(|(app, process, key)| {
            let attempt = |(owner, database): (&Name, &str)| {
                let purpose = Purpose::Database { instance: owner.clone(), name: database.to_owned(), identity: None };
                let task = Address::from(&ProcessReference { app: app.id.clone(), process: process.clone() });
                (owner == instance && created.contains(database)).then(|| (task, Attempt::new(purpose, self.assigned.as_ref().map(|(_, machine)| (*machine).clone()))))
            };
            binding(app, &bindings, key).map(|bound| bound.and_then(attempt)).transpose()
        });
        let requested = requested.map(|attempt| attempt.and_then(|(address, attempt)| Ok((address, serde_json::to_value(attempt)?)))).collect::<Result<Vec<_>, DeploymentError>>()?;
        let intending = (!requested.is_empty()).then(|| {
            self.claim.update(|state| {
                requested.into_iter().for_each(|(address, attempt)| _ = state.records.entry(address).or_default().intend(Action::Run, serde_json::Value::Null, attempt));
                Ok(())
            })
        });
        OptionFuture::from(intending).await.unwrap_or(Ok(()))
    }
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

fn binding<'instance>(app: &'instance App, bindings: &Bindings<'instance, ServiceEngine>, database: &Key) -> Result<Option<(&'instance Name, &'instance str)>, DeploymentError> {
    match bindings.get(app, database) {
        Ok(Some(Binding::Service(bound))) => Ok(Some((bound.instance.name(), bound.share.object()))),
        Err(PlanError::Unbound { .. }) | Ok(Some(Binding::Process(_)) | None) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
