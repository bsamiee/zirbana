use core::error::Error;
use core::fmt;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::DockerError;
use zirbana_docker::containers::{is_running, labels};
use zirbana_state::StateFailure;
use zirbana_state::records::{Fingerprint, Revision};

use self::discovery::{Discovery, Inputs, Runtime};
use self::observation::present;
use self::report::{Effect, Location, Outcome, Stage, Target};
use self::resources::Resources;
use crate::DeploymentError;
use crate::accounts::AccountError;
use crate::host::{Host, Run};
use crate::ownership::{WorkloadLabel, labelled};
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
    pub(crate) environment: Name,
    selection: Selection,
    basis: Fingerprint,
    engines: BTreeMap<Id<{ Kind::Machine }>, String>,
    actions: Vec<(Target, Effect)>,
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
    pub fn actions(&self) -> impl Iterator<Item = (&Target, &Effect)> { self.actions.iter().map(|(target, effect)| (target, effect)) }

    #[must_use]
    pub fn outcomes(&self) -> &[Outcome] { &self.outcomes }

    pub fn partial(&self) -> bool { self.outcomes.iter().any(Outcome::blocks_retirement) }

    pub async fn apply(&self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        (document.backend == self.backend)
            .then_some(())
            .ok_or_else(|| RemovalError::refused(format!("this retirement plan belongs to backend {}, current backend is {}", self.backend, document.backend)))?;
        let inputs = Inputs::read(run, document, &self.environment, host, &self.selection).await?;
        inputs
            .operator
            .claimed(run, format_args!("destroy {}", self.environment), async |claim| {
                claim.require_basis(self.basis).await?;
                if let (Selection::Obsolete { .. }, Some(pending)) = (&self.selection, claim.state().pending()) {
                    return Err(RemovalError::Deploying(pending.revision).into());
                }
                let recorded = recorded(&claim.state(), inputs.named);
                let accounts = resources::accounts(document, inputs.named, &recorded, &claim.state(), host).await?;
                let removal = Resources { project: &inputs.operator.project, backend: &self.backend, named: inputs.named, recorded: &recorded, accounts: &accounts };
                let live = inputs.discover(&removal, &claim.state(), &self.selection, run.parallel).await?;
                self.execute(&inputs, &removal, live, claim).await
            })
            .await
    }

    async fn execute(&self, inputs: &Inputs<'_>, removal: &Resources<'_>, Discovery { machines, actions, mut outcomes }: Discovery, claim: &Claim) -> Result<Applied, DeploymentError> {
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
                crate::ingress::detach(project, &runtime.docker, machine, &claim.state()).await?;
            }
        }
        let connections = crate::machines::connections::Connections::new(&inputs.operator.host.home, project, recorded, accounts, &inputs.operator.held.names);
        let dockers = machines.iter().map(|(machine, runtime)| (machine.clone(), runtime.docker.clone())).collect::<BTreeMap<_, _>>();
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
                    (Target::Resource(address), Effect::Dns { records }) => {
                        let is_reviewed = matches!(current, Some(Effect::Dns { records: observed }) if observed.is_subset(records));
                        is_reviewed.ok_or(RemovalError::Drift)?;
                        removal.remove(address.clone(), serde_json::Value::Null, claim, &connections, &dockers).await?;
                    }
                    (Target::Daemons(machine), Effect::Supervisor) => {
                        let view = machines.get(machine).ok_or(RemovalError::Drift)?;
                        (matches!(current, Some(Effect::Supervisor)) && self.engines.get(machine) == Some(&view.engine)).ok_or(RemovalError::Drift)?;
                        Box::pin(supervisor::retire(&view.docker, machine.name(), project)).await?;
                    }
                    (Target::Resource(address), Effect::Machine(expected)) => {
                        let Some(Effect::Machine(current)) = current else { return Err(RemovalError::Drift.into()) };
                        (expected == current || current.power.is_none() && &report::ProviderImpact { power: expected.power, ..current.clone() } == expected).ok_or(RemovalError::Drift)?;
                        let blocked = clients || outcomes.iter().any(|outcome| outcome.blocks_provider(&excluded));
                        (!blocked || current.power.is_none()).ok_or_else(|| RemovalError::refused("cannot retire a service while another workload could still be using it"))?;
                        let request = inputs.named.retire_machines.iter().find(|request| Address::from(&request.machine) == *address).ok_or(RemovalError::Drift)?;
                        let (owned, _) = provider::owned(request, &claim.state())?;
                        let is_same = (&owned.identity.id, &owned.identity.immutable, request.storage) == (&current.id, &current.immutable_id, current.storage);
                        is_same.ok_or(RemovalError::Drift)?;
                        removal.remove(address.clone(), serde_json::to_value(request)?, claim, &connections, &dockers).await?;
                    }
                    (Target::Container { machine, id } | Target::Network { machine, id }, Effect::Docker(step)) => {
                        let view = machines.get(machine).ok_or(RemovalError::Drift)?;
                        let reviewed = self.engines.get(machine).ok_or(RemovalError::Drift)?;
                        (view.engine == *reviewed).ok_or_else(|| RemovalError::DifferentEngine { expected: reviewed.clone(), actual: view.engine.clone() })?;
                        let is_approved = matches!(current, Some(Effect::Docker(found)) if step == found);
                        if current.is_none() && !present(&view.view, id) {
                            return Ok(Outcome::Absent(target.clone()));
                        }
                        is_approved.ok_or(RemovalError::Drift)?;
                        (!step.dependencies.iter().any(|needed| failed.contains(&(machine, needed.as_str())))).ok_or_else(|| RemovalError::refused("an attached container could not be retired"))?;
                        (!clients || matches!(step.stage, Stage::Workload | Stage::Network))
                            .ok_or_else(|| RemovalError::refused("cannot retire a service while another workload could still be using it"))?;
                        claim.require_current().await?;
                        view.docker.remove_owned(project, id).await.map_err(RemovalError::from)?;
                    }
                    (Target::Resource(address), Effect::Resource { resource }) => {
                        let same = matches!(current, Some(Effect::Resource { resource: found }) if found == resource || found.is_none());
                        same.ok_or(RemovalError::Drift)?;
                        removal.remove(address.clone(), serde_json::Value::Null, claim, &connections, &dockers).await?;
                        if matches!(current, Some(Effect::Resource { resource: None })) {
                            return Ok(Outcome::Absent(target.clone()));
                        }
                    }
                    _ => return Err(RemovalError::Drift.into()),
                }
                Ok::<_, DeploymentError>(Outcome::Removed(target.clone()))
            }
            .await;
            match retired {
                Ok(outcome) => outcomes.push(outcome),
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(error) => {
                    clients |= matches!(expected, Effect::Supervisor);
                    let location = match (target, expected) {
                        (Target::Daemons(machine), _) => Location::Machine(machine.name().clone()),
                        (Target::Resource(address), Effect::Machine(_)) if let [Segment::Machine(machine)] = address.segments() => Location::Machine(machine.clone()),
                        _ => Location::Native(target.clone()),
                    };
                    if let Target::Container { machine, id } | Target::Network { machine, id } = target {
                        failed.insert((machine, id.as_str()));
                        clients |= matches!(expected, Effect::Docker(step) if step.stage == Stage::Workload);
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
            let ending = claim.update(|state| {
                state.abandon_release();
                state.records.retain(|address, _| !matches!(address.segments(), [Segment::App(_), Segment::Release] | [Segment::Container(_), Segment::Ingress]));
                Ok::<_, StateFailure>(())
            });
            ending.await?;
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

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, selection: Selection) -> Result<Retirement, DeploymentError> {
    let inputs = Inputs::read(run, document, environment, host, &selection).await?;
    let state = inputs.operator.state().await?;
    if let (Selection::Obsolete { .. }, Some(pending)) = (&selection, state.pending()) {
        return Err(RemovalError::Deploying(pending.revision).into());
    }
    let recorded = recorded(&state, inputs.named);
    let accounts = resources::accounts(document, inputs.named, &recorded, &state, host).await?;
    let removal = Resources { project: &inputs.operator.project, backend: &document.backend, named: inputs.named, recorded: &recorded, accounts: &accounts };
    let Discovery { machines, actions, outcomes } = inputs.discover(&removal, &state, &selection, run.parallel).await?;
    let engines = machines.into_iter().map(|(machine, runtime)| (machine, runtime.engine)).collect();
    Ok(Retirement { backend: document.backend.clone(), environment: environment.clone(), selection, basis: state.basis()?, engines, actions, outcomes })
}

fn unavailable(location: Location, error: impl Error) -> Outcome { Outcome::Unavailable { location, error: Report::new(error).to_string() } }

mod discovery;
mod observation;
pub(crate) mod provider;
pub mod report;
pub(crate) mod resources;
mod supervisor;
