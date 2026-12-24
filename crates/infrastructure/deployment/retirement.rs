use core::error::Error;
use core::fmt;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana_docker::DockerError;
use zirbana_docker::containers::{is_running, labels};
use zirbana_state::records::{Fingerprint, Revision};

use self::discovery::{Discovery, Inputs, Runtime, operation};
use self::observation::present;
use self::report::{Effect, Location, Outcome, Stage};
use self::resources::Resources;
use crate::DeploymentError;
use crate::accounts::AccountError;
use crate::host::{Host, Run, processors};
use crate::journal::{NativeReceipt, OperationAction, OperationId, OperationTarget};
use crate::ownership::{WorkloadLabel, labelled, project};
use crate::provisioning::Provisioning;
use crate::remote::environment_store;
use crate::state::{Claim, Snapshot};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Selection {
    Obsolete { data: BTreeSet<String> },
    Workloads,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Retirement {
    backend: Name,
    environment: Name,
    selection: Selection,
    revision: Revision,
    basis: Fingerprint,
    engines: BTreeMap<Id<{ Kind::Machine }>, String>,
    actions: Vec<(OperationTarget, Effect)>,
    outcomes: Vec<Outcome>,
}

#[derive(Debug, Serialize)]
pub struct Applied {
    pub outcomes: Vec<Outcome>,
}

#[derive(Debug, thiserror::Error)]
pub enum RemovalError {
    #[error("the environment has unfinished deployment {0}")]
    Deploying(Revision),
    #[error("Docker engine changed from {expected} to {actual}")]
    DifferentEngine { expected: String, actual: String },
    #[error("the observed dependencies or ownership changed")]
    Drift,
    #[error("the provider has yet to establish that the machine is retired")]
    ProviderPending,
    #[error("{0}")]
    Refused(Cow<'static, str>),
    #[error(transparent)]
    Account(#[from] AccountError),
    #[error(transparent)]
    Docker(#[from] DockerError),
}

impl RemovalError {
    pub(crate) fn refused(reason: impl Into<Cow<'static, str>>) -> Self { Self::Refused(reason.into()) }
}

impl From<zirbana_accounts::ProviderError> for RemovalError {
    fn from(error: zirbana_accounts::ProviderError) -> Self { Self::Account(error.into()) }
}

impl From<RemovalError> for DeploymentError {
    fn from(error: RemovalError) -> Self { Self::Retirement(Box::new(error)) }
}

impl Retirement {
    pub fn actions(&self) -> impl Iterator<Item = (&OperationTarget, &Effect)> { self.actions.iter().map(|(target, effect)| (target, effect)) }

    #[must_use]
    pub fn outcomes(&self) -> &[Outcome] { &self.outcomes }

    pub fn partial(&self) -> bool { self.outcomes.iter().any(Outcome::blocks_retirement) }

    pub async fn apply(&self, run: &mut Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        (document.backend == self.backend)
            .then_some(())
            .ok_or_else(|| RemovalError::refused(format!("this retirement plan belongs to backend {}, current backend is {}", self.backend, document.backend)))?;
        let inputs = run.bounded(async || Inputs::read(document, &self.environment, host, &self.selection).await).await?;
        let storage = run.bounded(async || environment_store(document, host, &inputs.held).await).await?;
        let holder = host.claimant(format_args!("{} {}", OperationAction::Retire, self.environment));
        let claim = storage.open(&self.environment, &holder).await?;
        let deadline = run.readiness_deadline(document.timeout);
        let result = run
            .bounded(async || {
                claim.require_basis(self.basis).await?;
                if let (Selection::Obsolete { .. }, Some(pending)) = (&self.selection, claim.state().pending()) {
                    return Err(RemovalError::Deploying(pending.revision).into());
                }
                let project = project(&self.backend, &self.environment);
                let recorded = recorded(&claim.state(), inputs.named);
                let accounts = resources::accounts(document, inputs.named, &recorded, &claim.state(), host).await?;
                let removal = Resources { project: &project, backend: &self.backend, named: inputs.named, recorded: &recorded, accounts: &accounts };
                let live = inputs.discover(&removal, &claim.state(), &self.selection, self.revision, processors()?).await?;
                self.execute(&inputs, &removal, live, &claim, deadline).await
            })
            .await;
        crate::host::released(claim, result).await
    }

    async fn execute(
        &self,
        inputs: &Inputs<'_>,
        removal: &Resources<'_>,
        Discovery { machines, actions, mut outcomes, mut proposals }: Discovery,
        claim: &Claim,
        deadline: Instant,
    ) -> Result<Applied, DeploymentError> {
        let Resources { project, accounts, recorded, .. } = *removal;
        let excluded = inputs.named.retire_machines.iter().map(|request| request.machine.name()).collect::<BTreeSet<_>>();
        outcomes.extend(machines.iter().filter_map(|(machine, live)| match self.engines.get(machine) {
            Some(expected) if expected == &live.engine => None,
            Some(expected) => Some(unavailable(Location::Machine(machine.name().clone()), RemovalError::DifferentEngine { expected: expected.clone(), actual: live.engine.clone() })),
            None => Some(unavailable(Location::Machine(machine.name().clone()), RemovalError::Drift)),
        }));
        if matches!(self.selection, Selection::Workloads) {
            let serves = |live: &Runtime| live.view.containers.iter().any(|held| labelled(labels(held), WorkloadLabel::Ingress).is_some() && is_running(held));
            for (machine, runtime) in machines.iter().filter(|(machine, live)| self.engines.get(*machine) == Some(&live.engine) && serves(live)) {
                crate::ingress::detach(project, &runtime.docker, machine, claim, self.revision, deadline.saturating_duration_since(Instant::now())).await?;
            }
        }
        let mut failed = BTreeSet::new();
        for (target, observed) in &actions {
            let included = self.actions.iter().any(|(approved, _)| approved == target);
            if let (false, Effect::Docker(_) | Effect::Dns { .. } | Effect::Machine(_) | Effect::Resource { .. } | Effect::Supervisor) = (included, observed) {
                outcomes.push(unavailable(Location::Native(target.clone()), RemovalError::Drift));
            }
        }
        let mut clients = outcomes.iter().any(|outcome| outcome.blocks_provider(&excluded));
        let mut selected = self.actions.iter().collect::<Vec<_>>();
        selected.sort_by_key(|(_, effect)| effect.rank());
        for (target, expected) in selected {
            let current = actions.iter().find_map(|(found, effect)| (found == target).then_some(effect));
            let retired = async {
                match (target, expected) {
                    (OperationTarget::Route(domain), Effect::Dns { publication, records }) => {
                        let Some(Effect::Dns { publication: approved, records: observed }) = current else { return Err(RemovalError::Drift.into()) };
                        (publication == approved && observed.is_subset(records)).then_some(()).ok_or(RemovalError::Drift)?;
                        let proposal = proposals.remove(domain).ok_or(RemovalError::Drift)?;
                        publication.remove((recorded, project), proposal, accounts, claim, deadline.saturating_duration_since(Instant::now())).await?;
                        Ok::<_, DeploymentError>(Outcome::Removed(publication.operation.clone()))
                    }
                    (OperationTarget::Machine(machine), Effect::Supervisor) => {
                        let view = machines.get(machine).ok_or(RemovalError::Drift)?;
                        (matches!(current, Some(Effect::Supervisor)) && self.engines.get(machine) == Some(&view.engine)).then_some(()).ok_or(RemovalError::Drift)?;
                        Box::pin(supervisor::retire(&view.docker, machine.name(), project)).await?;
                        Ok(Outcome::SupervisorRetired(machine.name().clone()))
                    }
                    (OperationTarget::Machine(machine), Effect::Machine(expected)) => {
                        let Some(Effect::Machine(current)) = current else { return Err(RemovalError::Drift.into()) };
                        (expected == current || current.power.is_none() && &report::ProviderImpact { power: expected.power, ..current.clone() } == expected)
                            .then_some(())
                            .ok_or(RemovalError::Drift)?;
                        let blocked = clients || outcomes.iter().any(|outcome| outcome.blocks_provider(&excluded));
                        (!blocked || current.power.is_none()).then_some(()).ok_or_else(|| RemovalError::refused("cannot retire a service while another workload could still be using it"))?;
                        let request = inputs.named.retire_machines.iter().find(|request| &request.machine == machine).ok_or(RemovalError::Drift)?;
                        Ok(Outcome::Removed(provider::remove(request, accounts, current, &Provisioning { claim, revision: self.revision, deadline: Some(deadline) }).await?))
                    }
                    (OperationTarget::Container { machine, engine, identity } | OperationTarget::Network { machine, engine, identity }, effect) => {
                        let view = machines.get(machine).ok_or(RemovalError::Drift)?;
                        (&view.engine == engine).then_some(()).ok_or_else(|| RemovalError::DifferentEngine { expected: engine.clone(), actual: view.engine.clone() })?;
                        let docker = &view.docker;
                        let network = matches!(target, OperationTarget::Network { .. });
                        let recovering = match (effect, current) {
                            (Effect::Recover(id), Some(Effect::Recover(pending))) if id == pending && &id.target == target => Some(pending),
                            (Effect::Docker(_), Some(Effect::Recover(pending))) if &pending.target == target => Some(pending),
                            _ => None,
                        };
                        let (id, recovered) = match (recovering, effect) {
                            (Some(pending), _) => {
                                let absent = if network { docker.network(identity).await.map(|held| held.is_none()) } else { docker.container(identity).await.map(|held| held.is_none()) }
                                    .map_err(RemovalError::from)?;
                                absent.then_some(()).ok_or(RemovalError::Drift)?;
                                (pending.clone(), true)
                            }
                            (None, Effect::Docker(step)) => {
                                let approved = matches!(current, Some(Effect::Docker(found)) if step == found);
                                (approved || !present(&view.view, identity)).then_some(()).ok_or(RemovalError::Drift)?;
                                (!step.dependencies.iter().any(|id| failed.contains(&(machine, id.as_str()))))
                                    .then_some(())
                                    .ok_or_else(|| RemovalError::refused("an attached container could not be retired"))?;
                                (!clients || matches!(step.stage, Stage::Workload | Stage::Network))
                                    .then_some(())
                                    .ok_or_else(|| RemovalError::refused("cannot retire a service while another workload could still be using it"))?;
                                let id = operation(&claim.state(), target, self.revision);
                                claim.intend(&id, Timestamp::now(), Some(machine.clone())).await?;
                                if network { docker.remove_owned_network(project, identity).await } else { docker.remove_owned_container(project, identity).await }.map_err(RemovalError::from)?;
                                (id, false)
                            }
                            _ => return Err(RemovalError::Drift.into()),
                        };
                        claim.complete(&id, NativeReceipt::Removed, Timestamp::now()).await?;
                        Ok(if recovered { Outcome::Recovered(id) } else { Outcome::Removed(id) })
                    }
                    (_, Effect::Resource { resource }) => {
                        let same = matches!(current, Some(Effect::Resource { resource: found }) if found == resource || found.is_none());
                        same.ok_or(RemovalError::Drift)?;
                        let run = &Provisioning { claim, revision: self.revision, deadline: Some(deadline) };
                        if matches!(current, Some(Effect::Resource { resource: None }))
                            && matches!(target, OperationTarget::Disk(_) | OperationTarget::Snapshot(_) | OperationTarget::Image(_) | OperationTarget::ManagedDatabase(_) | OperationTarget::Address(_))
                        {
                            let id = run.operation(target, OperationAction::Retire);
                            run.forget(target).await?;
                            return Ok(Outcome::Recovered(id));
                        }
                        Ok(Outcome::Removed(removal.remove(target, machines.values().map(|runtime| &runtime.docker), run).await?))
                    }
                    _ => Err(RemovalError::Drift.into()),
                }
            }
            .await;
            match retired {
                Ok(outcome) => outcomes.push(outcome),
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(error) => {
                    clients |= matches!(expected, Effect::Supervisor);
                    let location = match target {
                        OperationTarget::Machine(machine) => Location::Machine(machine.name().clone()),
                        _ => Location::Native(target.clone()),
                    };
                    match target {
                        OperationTarget::Container { machine, identity, .. } => {
                            failed.insert((machine, identity.as_str()));
                            clients |= matches!(expected, Effect::Recover(_)) || matches!(expected, Effect::Docker(step) if step.stage == Stage::Workload);
                        }
                        OperationTarget::Network { machine, identity, .. } => {
                            failed.insert((machine, identity.as_str()));
                        }
                        _ => (),
                    }
                    outcomes.push(unavailable(location, error));
                }
            }
        }
        if matches!(self.selection, Selection::Workloads) && outcomes.iter().all(|outcome| !outcome.blocks_retirement()) {
            for (machine, runtime) in &machines {
                if let zirbana_docker::Host::Ssh(connection) = runtime.docker.host()
                    && let Err(error) = crate::continuity::schedule::unschedule((connection, machine.name()), project).await
                {
                    outcomes.push(unavailable(Location::Machine(machine.name().clone()), error));
                }
            }
        }
        let applied = Applied { outcomes };
        if matches!(self.selection, Selection::Workloads) && !applied.partial() {
            let retired = OperationId { revision: self.revision, target: OperationTarget::Release, action: OperationAction::Retire };
            claim
                .update(|state| {
                    let at = Timestamp::now();
                    state.abandon_release(at);
                    let journal = state.journal_mut();
                    journal.intend(&retired, at, None)?;
                    journal.complete(&retired, NativeReceipt::Removed, at)
                })
                .await?;
        }
        Ok(applied)
    }
}

impl Applied {
    pub fn partial(&self) -> bool { self.outcomes.iter().any(Outcome::blocks_retirement) }
}

impl fmt::Display for Retirement {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Retirement plan for {}.{}", self.backend, self.environment)?;
        self.actions().try_for_each(|(target, effect)| writeln!(out, "  {target}: {effect}"))?;
        self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}"))?;
        writeln!(out, "Removing a Docker container preserves its mounts. The disks of a retired machine follow their declared disposition. State history stays in place.")
    }
}

impl fmt::Display for Applied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}")) }
}

fn recorded(state: &Snapshot, named: &Environment) -> Environment { state.contents.declared.as_deref().cloned().unwrap_or_else(|| Environment::new(named.id.clone())) }

pub async fn plan(document: &Document, environment: &Name, host: &Host, selection: Selection) -> Result<Retirement, DeploymentError> {
    let inputs = Inputs::read(document, environment, host, &selection).await?;
    let storage = environment_store(document, host, &inputs.held).await?;
    let state = storage.read(environment).await?;
    if let (Selection::Obsolete { .. }, Some(pending)) = (&selection, state.pending()) {
        return Err(RemovalError::Deploying(pending.revision).into());
    }
    let revision = Revision::new(host.started);
    let project = project(&document.backend, environment);
    let recorded = recorded(&state, inputs.named);
    let accounts = resources::accounts(document, inputs.named, &recorded, &state, host).await?;
    let removal = Resources { project: &project, backend: &document.backend, named: inputs.named, recorded: &recorded, accounts: &accounts };
    let Discovery { machines, actions, outcomes, .. } = inputs.discover(&removal, &state, &selection, revision, processors()?).await?;
    let engines = machines.into_iter().map(|(machine, runtime)| (machine, runtime.engine)).collect();
    Ok(Retirement { backend: document.backend.clone(), environment: environment.clone(), selection, revision, basis: state.basis()?, engines, actions, outcomes })
}

fn unavailable(location: Location, error: impl Error) -> Outcome { Outcome::Unavailable { location, error: Report::new(error).to_string() } }

mod discovery;
mod observation;
pub(crate) mod provider;
pub mod report;
pub(crate) mod resources;
mod supervisor;
