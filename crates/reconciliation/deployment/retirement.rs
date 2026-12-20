use core::fmt;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::{Error, Report};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_docker::error::DockerError;
use zirbana_docker::network::retire_network;
use zirbana_docker::project::{Project, project};
use zirbana_docker::rollout::{gone, inspect_container, retire_container};
use zirbana_document::definition::Document;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::Name;
use zirbana_document::process::Ready;
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState, StateBasis};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationTarget};
use zirbana_vendors::compute::AllocationError;
use zirbana_vendors::account::Accounts;
use zirbana_vendors::error::VendorsError;

use self::discovery::{Discovery, Inputs, operation};
use self::observation::present;
use self::report::{Effect, Location, Outcome, Stage};
use crate::error::DeploymentError;
use crate::host::{Host, Run, processors};
use crate::remote::Storage;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Selection {
    Obsolete,
    Workloads,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Retirement {
    backend: Name,
    environment: Name,
    selection: Selection,
    revision: Revision,
    basis: StateBasis,
    engines: BTreeMap<Id<{ Kind::Machine }>, String>,
    actions: Vec<(OperationTarget, Effect)>,
    outcomes: Vec<Outcome>,
}

#[derive(Debug, Serialize)]
pub struct Applied {
    pub outcomes: Vec<Outcome>,
}

#[derive(Debug, thiserror::Error)]
pub enum RetirementError {
    #[error("this retirement plan belongs to backend {expected}, current backend is {actual}")]
    Backend { expected: Name, actual: Name },
    #[error("the environment has unfinished deployment {0}")]
    Deploying(Revision),
    #[error("the environment still declares routes or supervisor jobs")]
    Routed,
    #[error("workload retirement cannot retire a provider machine")]
    WorkloadsOnly,
    #[error("Docker engine did not provide an identity")]
    UnknownEngine,
    #[error("several machines resolve to Docker engine {0}")]
    RepeatedEngine(String),
    #[error("Docker engine changed from {expected} to {actual}")]
    DifferentEngine { expected: String, actual: String },
    #[error("the observed dependencies or ownership changed")]
    Drift,
    #[error("the prior allocation needs a machine declaration or a transfer before retirement")]
    UndeclaredMachine,
    #[error("cannot retire a service while another workload could still be using it")]
    Clients,
    #[error("an attached container could not be retired")]
    Attachment,
    #[error("the ingress machine is unavailable for DNS retirement")]
    UnknownIngress,
    #[error("the provider does not expose retirement of this machine")]
    Provider,
    #[error("the machine has no matching native allocation or adoption record for this account and location")]
    ProviderIdentity,
    #[error("the environment still assigns capacity to this machine")]
    Assigned,
    #[error("the provider deletes the root disk when retiring this machine")]
    RootStorage,
    #[error("retirement would erase durable storage for {owners:?}")]
    DurableStorage { owners: BTreeSet<Name> },
    #[error("an earlier retirement uses a different storage disposition")]
    StorageChanged,
    #[error("the provider has yet to establish that the machine is retired")]
    ProviderPending,
    #[error(transparent)]
    Allocation(#[from] AllocationError),
    #[error(transparent)]
    Vendor(#[from] VendorsError),
    #[error(transparent)]
    Docker(#[from] DockerError),
}

impl From<RetirementError> for DeploymentError {
    fn from(error: RetirementError) -> Self { Self::Retirement(Box::new(error)) }
}

impl Retirement {
    pub fn actions(&self) -> impl Iterator<Item = (&OperationTarget, &Effect)> { self.actions.iter().map(|(target, effect)| (target, effect)) }

    pub fn outcomes(&self) -> &[Outcome] { &self.outcomes }

    pub fn partial(&self) -> bool { self.outcomes.iter().any(Outcome::blocks_retirement) }

    pub async fn apply(&self, run: &mut Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        (document.backend == self.backend).then_some(()).ok_or_else(|| RetirementError::Backend { expected: self.backend.clone(), actual: document.backend.clone() })?;
        let inputs = run.bounded(async || Inputs::read(document, &self.environment, host, self.selection).await).await?;
        let storage = run.bounded(async || Storage::load(document, host, &inputs.held).await).await?;
        let holder = host.claimant(format_args!("{} {}", OperationAction::Retire, self.environment))?;
        let (mut state, mut lock) = storage.at(&self.backend).open(&self.environment, &holder).await?;
        let result = run
            .bounded(async || {
                lock.require_basis(self.basis).await?;
                let project = project(&self.backend, &self.environment);
                let accounts = Accounts::new(&inputs.held.names, inputs.native);
                let live = inputs.discover(&project, &accounts, &state, self.selection, self.revision, processors()?).await;
                self.execute((document, &inputs), (&project, &accounts), live, (&mut state, &mut lock)).await
            })
            .await;
        crate::host::released(lock, result).await
    }

    async fn execute(
        &self,
        (document, inputs): (&Document, &Inputs<'_>),
        (project, accounts): (&Project, &Accounts<'_>),
        Discovery { machines, actions, mut outcomes, mut proposals }: Discovery,
        (state, lock): (&mut EnvironmentState, &mut EnvironmentLock<'_>),
    ) -> Result<Applied, DeploymentError> {
        let within = Duration::from(document.timeout.unwrap_or_else(Ready::within));
        let excluded = inputs.named.retire_machines.iter().map(|request| request.machine.name()).collect::<BTreeSet<_>>();
        outcomes.extend(
            machines
                .iter()
                .filter(|(machine, live)| self.engines.get(*machine) != Some(&live.engine))
                .map(|(machine, _)| unavailable(Location::Machine(machine.name().clone()), RetirementError::Drift)),
        );
        let mut failed = BTreeSet::new();
        for (target, observed) in &actions {
            let included = self.actions.iter().any(|(approved, _)| approved == target);
            match (included, observed) {
                (false, Effect::Docker(_) | Effect::Dns { .. } | Effect::Machine(_)) => outcomes.push(unavailable(Location::Native(target.clone()), RetirementError::Drift)),
                _ => (),
            }
        }
        let mut clients = outcomes.iter().any(|outcome| outcome.blocks_provider(&excluded));
        let mut selected = self.actions.iter().collect::<Vec<_>>();
        selected.sort_by_key(|(_, effect)| match effect {
            Effect::Dns { .. } => (false, false, None),
            Effect::Recover(_) => (false, true, None),
            Effect::Docker(step) => (true, false, Some(step.stage)),
            Effect::Machine(_) => (true, true, None),
        });
        for (target, expected) in selected {
            let current = actions.iter().find_map(|(found, effect)| (found == target).then_some(effect));
            let retired = async {
                match (target, expected) {
                    (OperationTarget::Route(domain), Effect::Dns { publication, records }) => {
                        let Some(Effect::Dns { publication: approved, records: observed }) = current else { return Err(RetirementError::Drift.into()) };
                        (publication == approved && observed.is_subset(records)).then_some(()).ok_or(RetirementError::Drift)?;
                        let proposal = proposals.remove(domain).ok_or(RetirementError::Drift)?;
                        publication.remove((inputs.named, project), proposal, accounts, (state, lock), within).await?;
                        Ok::<_, DeploymentError>(Outcome::Removed(publication.operation.clone()))
                    }
                    (OperationTarget::Machine(machine), Effect::Machine(expected)) => {
                        let Some(Effect::Machine(current)) = current else { return Err(RetirementError::Drift.into()) };
                        (expected == current || current.power.is_none() && &report::ProviderImpact { power: expected.power, ..current.clone() } == expected)
                            .then_some(())
                            .ok_or(RetirementError::Drift)?;
                        let blocked = clients || outcomes.iter().any(|outcome| outcome.blocks_provider(&excluded));
                        (!blocked || current.power.is_none()).then_some(()).ok_or(RetirementError::Clients)?;
                        let request = inputs.named.retire_machines.iter().find(|request| &request.machine == machine).ok_or(RetirementError::Drift)?;
                        Ok(Outcome::Removed(provider::remove(request, accounts, current, state, lock, self.revision).await?))
                    }
                    (OperationTarget::Container { machine, engine, identity } | OperationTarget::Network { machine, engine, identity }, effect) => {
                        let view = machines.get(machine).ok_or(RetirementError::Drift)?;
                        (&view.engine == engine).then_some(()).ok_or_else(|| RetirementError::DifferentEngine { expected: engine.clone(), actual: view.engine.clone() })?;
                        let docker = &view.docker;
                        let network = matches!(target, OperationTarget::Network { .. });
                        let (id, recovered) = match (effect, current) {
                            (Effect::Recover(id), Some(Effect::Recover(pending))) if id == pending && &id.target == target => {
                                let absent = match network {
                                    true => gone(docker.inspect_network(identity, None).await).map(|held| held.is_none()),
                                    false => inspect_container(docker, identity).await.map(|held| held.is_none()),
                                }
                                .map_err(RetirementError::from)?;
                                absent.then_some(()).ok_or(RetirementError::Drift)?;
                                (id.clone(), true)
                            }
                            (Effect::Docker(step), sighting) => {
                                let approved = matches!(sighting, Some(Effect::Docker(found)) if step == found);
                                (approved || !present(&view.view, identity)).then_some(()).ok_or(RetirementError::Drift)?;
                                (!step.dependencies.iter().any(|id| failed.contains(&(machine, id.as_str())))).then_some(()).ok_or(RetirementError::Attachment)?;
                                (!clients || matches!(step.stage, Stage::Workload | Stage::Network)).then_some(()).ok_or(RetirementError::Clients)?;
                                let id = operation(state, target, self.revision);
                                lock.intend(state, &id, Timestamp::now(), Some(machine.clone())).await?;
                                match network {
                                    true => retire_network(docker, project, identity).await,
                                    false => retire_container(docker, project, identity).await,
                                }
                                .map_err(RetirementError::from)?;
                                (id, false)
                            }
                            _ => return Err(RetirementError::Drift.into()),
                        };
                        lock.complete(state, &id, NativeReceipt::Removed, Timestamp::now()).await?;
                        Ok(match recovered {
                            true => Outcome::Recovered(id),
                            false => Outcome::Removed(id),
                        })
                    }
                    _ => Err(RetirementError::Drift.into()),
                }
            }
            .await;
            match retired {
                Ok(outcome) => outcomes.push(outcome),
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(error) => {
                    let location = match target {
                        OperationTarget::Machine(machine) => Location::Machine(machine.name().clone()),
                        _ => Location::Native(target.clone()),
                    };
                    match target {
                        OperationTarget::Container { machine, identity, .. } | OperationTarget::Network { machine, identity, .. } => {
                            failed.insert((machine, identity.as_str()));
                            clients |= matches!(expected, Effect::Docker(step) if step.stage == Stage::Workload);
                        }
                        _ => (),
                    }
                    outcomes.push(unavailable(location, error));
                }
            }
        }
        let applied = Applied { outcomes };
        match (self.selection, applied.partial(), state.pending.take()) {
            (Selection::Workloads, false, Some(_)) => lock.save(state).await?,
            (_, _, pending) => state.pending = pending,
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
        writeln!(out, "Removing a Docker container preserves its mounts. Provider disks follow the declared disposition. State history stays in place.")
    }
}

impl fmt::Display for Applied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.outcomes.iter().try_for_each(|item| writeln!(out, "  {item}")) }
}

pub async fn plan(document: &Document, environment: &Name, host: &Host, selection: Selection) -> Result<Retirement, DeploymentError> {
    let inputs = Inputs::read(document, environment, host, selection).await?;
    let storage = Storage::load(document, host, &inputs.held).await?;
    let state = storage.at(&document.backend).read(environment).await?;
    if let (Selection::Obsolete, Some(pending)) = (selection, &state.pending) {
        return Err(RetirementError::Deploying(pending.revision).into());
    }
    let revision = Revision::new(host.started);
    let project = project(&document.backend, environment);
    let accounts = Accounts::new(&inputs.held.names, inputs.native);
    let Discovery { machines, actions, outcomes, .. } = inputs.discover(&project, &accounts, &state, selection, revision, processors()?).await;
    let engines = machines.into_iter().map(|(machine, runtime)| (machine, runtime.engine)).collect();
    Ok(Retirement { backend: document.backend.clone(), environment: environment.clone(), selection, revision, basis: state.basis()?, engines, actions, outcomes })
}

fn unavailable(location: Location, error: impl Error) -> Outcome { Outcome::Unavailable { location, error: Report::new(error).to_string() } }

mod discovery;
mod observation;
pub(crate) mod provider;
pub mod report;
