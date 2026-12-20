use core::fmt;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;

use jiff::Timestamp;
use secrecy::SecretString;
use serde::Serialize;
use zirbana_docker::endpoint::{Docker, dialed};
use zirbana_docker::group::recover_groups;
use zirbana_docker::project::{Project, project};
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::machine::{Machine, Server};
use zirbana_document::names::Name;
use zirbana_document::process::Ready;
use zirbana_state::bucket::{Holder, Revision};
use zirbana_state::environment::{DeploymentIdentity, EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::Accounts;

use super::receipts;
use crate::host::processors;
use crate::inventory::access_inputs;
use crate::remote::{Storage, server};
use crate::error::DeploymentError;
use crate::host::{Host, Run, released};
use crate::{application, ingress, network, retirement, storage};

// --- [RESULTS] -------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Adopted {
    pub environment: Name,
    pub machine: Id<{ Kind::Machine }>,
    pub ssh_host_key: String,
    pub allocation: Option<String>,
    pub changed: bool,
}

#[derive(Debug, Serialize)]
pub struct RepairReport {
    pub environment: Name,
    pub machine: Option<Name>,
    pub pending: Option<DeploymentIdentity>,
    pub committed: Option<DeploymentIdentity>,
    pub machines: BTreeMap<Name, Result<bool, String>>,
    pub operations: Vec<(OperationId, Result<OperationOutcome, String>)>,
}

impl RepairReport {
    #[must_use]
    pub fn partial(&self) -> bool { (self.machine.is_none() && self.pending.is_some()) || self.machines.values().any(Result::is_err) || self.operations.iter().any(|(_, result)| result.is_err()) }
}

impl fmt::Display for RepairReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Recovery of {}", self.environment)?;
        self.pending.iter().try_for_each(|identity| writeln!(out, "Pending release {}", identity.revision))?;
        self.committed.iter().try_for_each(|identity| writeln!(out, "Committed release {}", identity.revision))?;
        for (machine, result) in &self.machines {
            match result {
                Ok(true) => writeln!(out, "{machine} reconciled")?,
                Ok(false) => writeln!(out, "{machine} has no recorded identity")?,
                Err(reason) => writeln!(out, "{machine} pending ({reason})")?,
            }
        }
        self.operations.iter().try_for_each(|(id, result)| match result {
            Ok(OperationOutcome::Applied) => writeln!(out, "{id} applied"),
            Ok(OperationOutcome::Rejected { reason }) => writeln!(out, "{id} rejected ({reason})"),
            Err(reason) => writeln!(out, "{id} pending ({reason})"),
        })
    }
}

impl fmt::Display for Adopted {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let action = match self.changed {
            true => "Adopted",
            false => "Confirmed",
        };
        write!(out, "{action} {} in {}", self.machine, self.environment)?;
        self.allocation.iter().try_for_each(|id| write!(out, " ({id})"))?;
        writeln!(out)
    }
}

// --- [REPAIR] --------------------------------------------------------------------------

pub async fn repair(run: &mut Run, document: &Document, host: &Host, environment: &Name, machine: Option<&Name>) -> Result<RepairReport, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let targets = match machine {
        Some(name) if named.retire_machines.iter().any(|retired| retired.machine.name() == name) => Vec::new(),
        Some(name) => vec![declared_machine(named, name)?],
        None => named.machines.iter().filter(|machine| machine.uses_ssh()).collect(),
    };
    let project = project(&document.backend, environment);
    let within = document.timeout.map_or_else(|| Duration::from(Ready::within()), Duration::from);
    let owner = host.claimant(format_args!("state repair {environment}"))?;
    locked(run, (document, named, host), owner, async |state, claim, accounts, names| {
        let bound = processors()?;
        let mut queued =
            state.journal().unsettled().filter(|(id, entry)| machine.is_none_or(|name| responsible(id, entry) == Some(name))).map(|(id, entry)| (id.clone(), entry.clone())).collect::<Vec<_>>();
        queued.sort_by_key(|(_, entry)| entry.at());
        let mut pending = Vec::new();
        let mut operations = Vec::with_capacity(queued.len());
        let committed = match machine {
            None => commit(state, claim).await?,
            Some(_) => None,
        };
        let context = Recovery { backend: &document.backend, named, accounts, project: &project, within };
        for (id, entry) in queued {
            let result = match state.journal().get(&id).and_then(Operation::outcome).cloned() {
                Some(outcome) => Ok(outcome),
                None => match receipts::recorded(state, &id, &entry) {
                    Some(outcome) => {
                        claim.finish(state, &id, outcome.clone(), Timestamp::now()).await?;
                        Ok(outcome)
                    }
                    None if independent(&id) => context.operation(state, claim, None, &id, &entry).await?,
                    None => {
                        pending.push((id, entry));
                        continue;
                    }
                },
            };
            operations.push((id, result));
        }
        let mut machines = BTreeMap::new();
        let mut engines = BTreeMap::new();
        for target in targets {
            let name = target.id.name();
            if operations.iter().any(|(id, outcome)| {
                matches!((&id.target, id.action, outcome),
                    (OperationTarget::Machine(machine), OperationAction::Retire, Ok(OperationOutcome::Applied)) if *machine == target.id)
            }) {
                continue;
            }
            let connected = async {
                let known = state.hosts.contains_key(name) || state.servers.contains_key(name);
                let Some(()) = known.then_some(()) else { return Ok(false) };
                let observed = server::repair(&project, target, accounts, names, state, claim).await?;
                let connection = match observed.connection {
                    Ok(Some(connection)) => connection,
                    _ if observed.instance.as_ref().is_some_and(zirbana_vendors::compute::Instance::stopped) => return Ok(true),
                    Ok(None) => return Err(DeploymentError::Unsupported { target: name.clone(), reason: "awaiting native allocation evidence".to_owned() }),
                    Err(error) => return Err(error),
                };
                let docker = dialed(&connection)?;
                claim.save(state).await?;
                let (groups, apps) = tokio::join!(recover_groups(&docker, &project), application::replacement::recover(&docker, &project, bound));
                engines.insert(name.clone(), docker);
                let failures = groups.err().map(DeploymentError::from).into_iter().chain(apps.err()).map(|error| (name.clone(), error)).collect();
                nonempty_collections::NEVec::try_from_vec(failures).map_or(Ok(true), |errors| Err(DeploymentError::Machines(errors)))
            }
            .await;
            machines.insert(name.clone(), isolated(connected)?);
        }
        for (id, entry) in pending {
            let docker = responsible(&id, &entry).and_then(|name| engines.get(name));
            let result = context.operation(state, claim, docker, &id, &entry).await?;
            operations.push((id, result));
        }
        Ok(RepairReport { environment: environment.clone(), machine: machine.cloned(), pending: state.pending.clone(), committed, machines, operations })
    })
    .await
}

async fn commit(state: &mut EnvironmentState, claim: &mut EnvironmentLock<'_>) -> Result<Option<DeploymentIdentity>, DeploymentError> {
    let sealed = state.pending.as_ref().and_then(|identity| {
        state.journal().iter().find_map(|(id, entry)| match (&id.target, id.action, entry.receipts().last(), entry.outcome()) {
            (OperationTarget::Release, OperationAction::Apply | OperationAction::Rollback, Some(NativeReceipt::ReleaseGuard { .. }), None | Some(OperationOutcome::Applied))
                if id.revision == identity.revision =>
                Some((identity.clone(), id.clone(), entry.outcome().is_none())),
            _ => None,
        })
    });
    let Some((identity, id, pending)) = sealed else { return Ok(None) };
    match pending {
        true => claim.finish(state, &id, OperationOutcome::Applied, Timestamp::now()).await?,
        false => (),
    }
    claim.applied(state, identity.clone()).await?;
    Ok(Some(identity))
}

struct Recovery<'context> {
    backend: &'context Name,
    named: &'context Environment,
    accounts: &'context Accounts<'context>,
    project: &'context Project,
    within: Duration,
}

impl Recovery<'_> {
    async fn operation(
        &self,
        state: &mut EnvironmentState,
        claim: &mut EnvironmentLock<'_>,
        docker: Option<&Docker>,
        id: &OperationId,
        entry: &Operation,
    ) -> Result<Result<OperationOutcome, String>, DeploymentError> {
        if let Some(outcome) = state.journal().get(id).and_then(Operation::outcome) {
            return Ok(Ok(outcome.clone()));
        }
        let recovered = match (&id.target, id.action) {
            (
                OperationTarget::VirtualNetwork(_)
                | OperationTarget::Subnet { .. }
                | OperationTarget::SubnetRoute { .. }
                | OperationTarget::SubnetRouteAttachment { .. }
                | OperationTarget::SubnetRouteTable { .. }
                | OperationTarget::Gateway(_)
                | OperationTarget::Peering { .. }
                | OperationTarget::Nat { .. },
                _,
            ) => network::repair(self.backend, self.named, self.accounts, state, claim, id).await,
            (OperationTarget::Disk(_) | OperationTarget::Snapshot(_) | OperationTarget::Address(_) | OperationTarget::Image(_), _) =>
                storage::repair(self.named, self.accounts, state, claim, id).await,
            (OperationTarget::Route(_), _) => ingress::dns::repair((self.named, self.project), self.accounts, state, claim, id, self.within).await,
            (OperationTarget::Tunnel { .. }, _) => ingress::edge::repair(self.named, self.accounts, state, claim, id).await,
            (OperationTarget::Machine(_), OperationAction::Retire) => retirement::provider::repair(self.named, self.accounts, state, claim, id).await,
            (OperationTarget::Ingress(_), _) => match docker {
                Some(docker) => ingress::repair(self.project, docker, state, claim, id).await,
                None => return Ok(Err("the recorded ingress Docker daemon is unavailable".to_owned())),
            },
            _ => return receipts::settle(self.project, state, claim, docker, id, entry).await,
        };
        Ok(isolated(recovered)?.and_then(|proved| proved.then_some(OperationOutcome::Applied).ok_or_else(|| "the owning service has no confirmed completion evidence for this operation".to_owned())))
    }
}

fn isolated<T>(result: Result<T, DeploymentError>) -> Result<Result<T, String>, DeploymentError> {
    match result {
        Err(error @ DeploymentError::Store(_)) => Err(error),
        Err(error) => Ok(Err(Report::new(error).to_string())),
        Ok(value) => Ok(Ok(value)),
    }
}

fn independent(id: &OperationId) -> bool {
    match (&id.target, id.action) {
        (OperationTarget::Machine(_), OperationAction::Retire) => true,
        (
            OperationTarget::Task { .. }
            | OperationTarget::Seed { .. }
            | OperationTarget::Machine(_)
            | OperationTarget::Container { .. }
            | OperationTarget::Network { .. }
            | OperationTarget::Ingress(_),
            _,
        ) => false,
        _ => true,
    }
}

fn responsible<'entry>(id: &'entry OperationId, entry: &'entry Operation) -> Option<&'entry Name> {
    match &id.target {
        OperationTarget::Machine(machine)
        | OperationTarget::Gateway(machine)
        | OperationTarget::GuestForwarding(machine)
        | OperationTarget::Ingress(machine)
        | OperationTarget::Process { machine, .. }
        | OperationTarget::Container { machine, .. }
        | OperationTarget::Network { machine, .. } => Some(machine.name()),
        OperationTarget::ArtifactReplica { at, .. } => Some(at),
        _ => entry.machine().map(Id::name),
    }
}

// --- [ADOPTION] ------------------------------------------------------------------------

pub async fn adopt(run: &mut Run, document: &Document, host: &Host, environment: &Name, machine: &Name) -> Result<Adopted, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let machine = declared_machine(named, machine)?;
    let project = project(&document.backend, environment);
    let owner = host.claimant(format_args!("state adopt {environment} {}", machine.id.name()))?;
    locked(run, (document, named, host), owner, async |state, claim, accounts, names| {
        let name = machine.id.name();
        let (ssh_host_key, changed) = match machine.server {
            None => adopt_ssh(&project, machine, accounts, names, state, claim).await?,
            Some(Server::Existing { .. }) => {
                let recorded = state.hosts.contains_key(name)
                    && state.servers.get(name).and_then(|server| server.operation.as_ref()).and_then(|id| state.journal().get(id)).and_then(Operation::outcome) == Some(&OperationOutcome::Applied);
                let host_key = server::adopt(machine, Revision::new(Timestamp::now()), accounts, names, state, claim).await?;
                (host_key, !recorded)
            }
            Some(_) => return Err(DeploymentError::Unsupported { target: machine.id.name().clone(), reason: "adoption requires a declared existing machine".to_owned() }),
        };
        let allocation = state.servers.get(name).and_then(|server| server.id.clone());
        Ok(Adopted { environment: environment.clone(), machine: machine.id.clone(), ssh_host_key, allocation, changed })
    })
    .await
}

async fn locked<T>(
    run: &mut Run,
    (document, named, host): (&Document, &Environment, &Host),
    owner: Holder,
    work: impl AsyncFnOnce(&mut EnvironmentState, &mut EnvironmentLock<'_>, &Accounts<'_>, &BTreeMap<String, SecretString>) -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let (held, native, storage) = run
        .bounded(async || {
            let (held, native) = access_inputs(document, named, host).await;
            let storage = Storage::load(document, host, &held).await?;
            Ok::<_, DeploymentError>((held, native, storage))
        })
        .await?;
    let (mut state, mut claim) = storage.at(&document.backend).open(named.id.name(), &owner).await?;
    let accounts = Accounts::new(&held.names, native);
    let outcome = run.bounded(async || work(&mut state, &mut claim, &accounts, &held.names).await).await;
    released(claim, outcome).await
}

async fn adopt_ssh(
    project: &Project,
    machine: &Machine,
    accounts: &Accounts<'_>,
    names: &BTreeMap<String, SecretString>,
    state: &mut EnvironmentState,
    claim: &mut EnvironmentLock<'_>,
) -> Result<(String, bool), DeploymentError> {
    let name = machine.id.name();
    let connection = server::observe(project, machine, accounts, names, state).await?.connected(name)?;
    let host_key = server::enrolled(machine, state, &connection)?;
    let target = OperationTarget::Machine(machine.id.clone());
    let unfinished = state.journal().iter().find(|(id, entry)| id.target == target && id.action == OperationAction::Adopt && entry.outcome().is_none()).map(|(id, _)| id.clone());
    let (id, changed) = match (unfinished, state.hosts.contains_key(name)) {
        (Some(id), held) => (id, !held),
        (None, true) => return Ok((host_key, false)),
        (None, false) => (OperationId { revision: Revision::new(Timestamp::now()), target, action: OperationAction::Adopt }, true),
    };
    claim.intend(state, &id, Timestamp::now(), Some(machine.id.clone())).await?;
    state.hosts.insert(name.clone(), host_key.clone());
    claim.receive(state, &id, NativeReceipt::Machine { identity: host_key.clone(), action: None }).await?;
    claim.finish(state, &id, OperationOutcome::Applied, Timestamp::now()).await?;
    Ok((host_key, changed))
}

fn declared_machine<'definition>(environment: &'definition Environment, name: &Name) -> Result<&'definition Machine, DeploymentError> {
    environment
        .machines
        .iter()
        .find(|machine| machine.id.name() == name && machine.uses_ssh())
        .ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no declared server or direct SSH host with this name", environment.id) })
}
