use core::fmt;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;

use jiff::Timestamp;
use secrecy::SecretString;
use serde::Serialize;
use zirbana::definition::Document;
use zirbana::environment::Environment;
use zirbana::identity::{Id, Kind};
use zirbana::machine::{Machine, Server};
use zirbana::names::Name;
use zirbana::process::Ready;
use zirbana_docker::endpoint::{Docker, dialed};
use zirbana_docker::project::{Project, project};
use zirbana_docker::replacement::recover_project;
use zirbana_placement::secrets::{Scope, required};
use zirbana_state::environment::{Claim, DeploymentIdentity};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::{Holder, Revision};
use zirbana_vendors::account::Accounts;

use super::receipts;
use crate::host::{Host, Run, processors, released};
use crate::inventory::load_inputs;
use crate::remote::{environment_store, server};
use crate::{DeploymentError, application, ingress, network, retirement, storage};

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
        let action = if self.changed { "Adopted" } else { "Confirmed" };
        write!(out, "{action} {} in {}", self.machine, self.environment)?;
        self.allocation.iter().try_for_each(|id| write!(out, " ({id})"))?;
        writeln!(out)
    }
}

// --- [REPAIR] --------------------------------------------------------------------------

pub async fn repair(run: &mut Run, document: &Document, host: &Host, environment: &Name, selected: Option<&Name>) -> Result<RepairReport, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let targets = match selected {
        Some(name) if named.retire_machines.iter().any(|retired| retired.machine.name() == name) => Vec::new(),
        Some(name) => vec![declared_machine(named, name)?],
        None => named.machines.iter().filter(|machine| machine.uses_ssh()).collect(),
    };
    let project = project(&document.backend, environment);
    let within = document.timeout.map_or_else(|| Duration::from(Ready::within()), Duration::from);
    let owner = host.claimant(format_args!("state repair {environment}"))?;
    let deadline = run.readiness_deadline(document.timeout);
    locked(run, (document, named, host), owner, Scope::Repair, async |claim, accounts, names| {
        let bound = processors()?;
        let mut queued = claim
            .state()
            .journal()
            .unsettled()
            .filter(|(id, entry)| selected.is_none_or(|name| responsible(id, entry) == Some(name)))
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .collect::<Vec<_>>();
        queued.sort_by_key(|(_, entry)| entry.at());
        let mut pending = Vec::new();
        let mut deferred = Vec::new();
        let mut operations = Vec::with_capacity(queued.len());
        let context = Recovery { backend: &document.backend, named, accounts, project: &project, within };
        for (id, entry) in queued {
            let result = match claim.state().journal().get(&id).and_then(Operation::outcome).cloned() {
                Some(outcome) => Ok(outcome),
                None => match receipts::recorded(claim.state(), &id, &entry) {
                    Some(outcome) => {
                        claim.finish(&id, outcome.clone(), Timestamp::now()).await?;
                        Ok(outcome)
                    }
                    None if id.target == OperationTarget::Release && selected.is_none() && claim.state().pending().is_some_and(|held| held.revision == id.revision) => {
                        deferred.push((id, entry));
                        continue;
                    }
                    None if independent(&id) => context.operation(claim, None, &id, &entry).await?,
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
                let known = claim.state().hosts.contains_key(name) || claim.state().servers.contains_key(name);
                let Some(()) = known.then_some(()) else { return Ok(false) };
                let observed = server::repair(&project, target, accounts, names, claim, deadline).await?;
                let connection = match observed.connection {
                    Ok(Some(connection)) => connection,
                    _ if observed.instance.as_ref().is_some_and(zirbana_vendors::compute::Instance::stopped) => return Ok(true),
                    Ok(None) => return Err(DeploymentError::Unsupported { target: name.clone(), reason: "awaiting native allocation evidence".to_owned() }),
                    Err(error) => return Err(error),
                };
                let docker = dialed(&connection)?;
                claim.require_current().await?;
                let (groups, apps) = tokio::join!(recover_project(&docker, &project), Box::pin(application::replacement::recover(&docker, &project, bound)));
                engines.insert(name.clone(), docker);
                let failures = groups.err().map(DeploymentError::from).into_iter().chain(apps.err()).map(|error| (name.clone(), error)).collect();
                nonempty_collections::NEVec::try_from_vec(failures).map_or(Ok(true), |errors| Err(DeploymentError::Machines(errors)))
            }
            .await;
            machines.insert(name.clone(), isolated(connected)?);
        }
        for (id, entry) in pending {
            let docker = responsible(&id, &entry).and_then(|name| engines.get(name));
            let result = context.operation(claim, docker, &id, &entry).await?;
            operations.push((id, result));
        }
        let committed = match selected {
            None => commit(claim, &machines).await?,
            Some(_) => None,
        };
        for (id, entry) in deferred {
            let result = match claim.state().journal().get(&id).and_then(Operation::outcome).cloned() {
                Some(outcome) => Ok(outcome),
                None if matches!(entry.receipts().last(), Some(NativeReceipt::ReleaseGuard { .. })) => Err("the release has unfinished operations".to_owned()),
                None => context.operation(claim, None, &id, &entry).await?,
            };
            operations.push((id, result));
        }
        Ok(RepairReport { environment: environment.clone(), machine: selected.cloned(), pending: claim.state().pending().cloned(), committed, machines, operations })
    })
    .await
}

async fn commit(claim: &mut Claim<'_>, machines: &BTreeMap<Name, Result<bool, String>>) -> Result<Option<DeploymentIdentity>, DeploymentError> {
    let Some(pending) = claim.state().pending() else { return Ok(None) };
    let blocked = machines.values().any(Result::is_err)
        || claim.state().journal().unsettled().any(|(id, _)| matches!(id.target, OperationTarget::Ingress(_) | OperationTarget::Route(_) | OperationTarget::Tunnel { .. }));
    if blocked {
        return Ok(None);
    }
    let sealed = claim
        .state()
        .journal()
        .for_revision(pending.revision)
        .try_fold(None, |release, (id, entry)| match (&id.target, id.action, entry.receipts().last(), entry.outcome()) {
            (OperationTarget::Release, OperationAction::Apply | OperationAction::Rollback, Some(NativeReceipt::ReleaseGuard { digest }), None | Some(OperationOutcome::Applied))
                if release.is_none() =>
                Some(Some((id.clone(), digest.clone()))),
            (OperationTarget::Release, _, _, _) => None,
            (_, _, _, Some(OperationOutcome::Applied)) => Some(release),
            _ => None,
        })
        .flatten();
    let Some((id, digest)) = sealed else { return Ok(None) };
    Ok(Some(claim.update(|draft| draft.commit_release(&id, digest, Timestamp::now())).await?))
}

struct Recovery<'context> {
    backend: &'context Name,
    named: &'context Environment,
    accounts: &'context Accounts,
    project: &'context Project,
    within: Duration,
}

impl Recovery<'_> {
    async fn operation(&self, claim: &mut Claim<'_>, docker: Option<&Docker>, id: &OperationId, entry: &Operation) -> Result<Result<OperationOutcome, String>, DeploymentError> {
        if let Some(outcome) = claim.state().journal().get(id).and_then(Operation::outcome) {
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
                | OperationTarget::GuestForwarding(_)
                | OperationTarget::Peering { .. }
                | OperationTarget::Nat { .. },
                _,
            ) => {
                let connection = match docker.map(Docker::reach) {
                    Some(zirbana_docker::endpoint::Reach::Machine(connection)) => Some(connection),
                    _ => None,
                };
                network::repair(self.backend, self.named, self.accounts, claim, id, connection).await
            }
            (OperationTarget::Disk(_) | OperationTarget::Snapshot(_) | OperationTarget::Address(_) | OperationTarget::Image(_), _) => storage::repair(self.named, self.accounts, claim, id).await,
            (OperationTarget::ManagedDatabase(_), OperationAction::Create | OperationAction::Resize) => crate::hosted::repair(self.accounts, claim, id).await,
            (OperationTarget::DatabaseSeed { .. }, OperationAction::Create) => match docker {
                Some(docker) => application::seeds::repair(docker, self.project, claim, id).await,
                None => return Ok(Err("the database machine is unavailable".to_owned())),
            },
            (OperationTarget::Route(_), _) => ingress::dns::repair((self.named, self.project), self.accounts, claim, id, self.within).await,
            (OperationTarget::Tunnel { .. }, _) => Box::pin(ingress::edge::repair(self.named, self.accounts, claim, id)).await,
            (OperationTarget::Machine(_), OperationAction::Retire) | (OperationTarget::Retirement(_), _) =>
                tokio::time::timeout(self.within, retirement::provider::repair(self.named, self.accounts, claim, id))
                    .await
                    .map_err(|_| DeploymentError::from(retirement::RemovalError::ProviderPending))
                    .and_then(core::convert::identity),
            (OperationTarget::Ingress(_), _) => match docker {
                Some(docker) => ingress::repair(self.project, docker, claim, id).await,
                None => return Ok(Err("the recorded ingress Docker daemon is unavailable".to_owned())),
            },
            _ => return receipts::settle(self.project, claim, docker, id, entry).await,
        };
        Ok(isolated(recovered)?.and_then(|proved| {
            proved
                .then(|| claim.state().journal().get(id).and_then(Operation::outcome).cloned())
                .flatten()
                .ok_or_else(|| "the owning service has no confirmed completion evidence for this operation".to_owned())
        }))
    }
}

fn isolated<T>(result: Result<T, DeploymentError>) -> Result<Result<T, String>, DeploymentError> {
    match result {
        Err(error @ DeploymentError::Store(_)) => Err(error),
        Err(error) => Ok(Err(Report::new(error).to_string())),
        Ok(value) => Ok(Ok(value)),
    }
}

const fn independent(id: &OperationId) -> bool {
    match (&id.target, id.action) {
        (OperationTarget::Machine(_), OperationAction::Retire) => true,
        (
            OperationTarget::Task { .. }
            | OperationTarget::Seed { .. }
            | OperationTarget::DatabaseSeed { .. }
            | OperationTarget::Machine(_)
            | OperationTarget::Container { .. }
            | OperationTarget::Network { .. }
            | OperationTarget::GuestForwarding(_)
            | OperationTarget::Ingress(_),
            _,
        ) => false,
        _ => true,
    }
}

fn responsible<'entry>(id: &'entry OperationId, entry: &'entry Operation) -> Option<&'entry Name> { entry.responsible_machine(id) }

// --- [ADOPTION] ------------------------------------------------------------------------

pub async fn adopt(run: &mut Run, document: &Document, host: &Host, environment: &Name, machine: &Name) -> Result<Adopted, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let machine = declared_machine(named, machine)?;
    let project = project(&document.backend, environment);
    let owner = host.claimant(format_args!("state adopt {environment} {}", machine.id.name()))?;
    let deadline = run.readiness_deadline(document.timeout);
    locked(run, (document, named, host), owner, Scope::Access, async |claim, accounts, names| {
        let name = machine.id.name();
        let (ssh_host_key, changed) = match machine.server {
            None => adopt_ssh(&project, machine, accounts, names, claim).await?,
            Some(Server::Existing { .. }) => {
                let recorded = claim.state().hosts.contains_key(name)
                    && claim.state().servers.get(name).and_then(|server| server.operation.as_ref()).and_then(|id| claim.state().journal().get(id)).and_then(Operation::outcome)
                        == Some(&OperationOutcome::Applied);
                let host_key = server::adopt(machine, Revision::new(Timestamp::now()), accounts, names, claim, deadline).await?;
                (host_key, !recorded)
            }
            Some(_) => return Err(DeploymentError::Unsupported { target: machine.id.name().clone(), reason: "adoption requires a declared existing machine".to_owned() }),
        };
        let allocation = claim.state().servers.get(name).and_then(|server| server.id.clone());
        Ok(Adopted { environment: environment.clone(), machine: machine.id.clone(), ssh_host_key, allocation, changed })
    })
    .await
}

async fn locked<T>(
    run: &mut Run,
    (document, named, host): (&Document, &Environment, &Host),
    owner: Holder,
    scope: Scope<'_>,
    work: impl AsyncFnOnce(&mut Claim<'_>, &Accounts, &BTreeMap<String, SecretString>) -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let (held, native, storage) = run
        .bounded(async || {
            let (held, _, native) = load_inputs(document, named, required(document, named, scope), host).await;
            let storage = environment_store(document, host, &held).await?;
            Ok::<_, DeploymentError>((held, native, storage))
        })
        .await?;
    let mut claim = storage.open(named.id.name(), &owner).await?;
    let accounts = Accounts::new(&held.names, native);
    let outcome = run.bounded(async || work(&mut claim, &accounts, &held.names).await).await;
    released(claim, outcome).await
}

async fn adopt_ssh(project: &Project, machine: &Machine, accounts: &Accounts, names: &BTreeMap<String, SecretString>, claim: &mut Claim<'_>) -> Result<(String, bool), DeploymentError> {
    let name = machine.id.name();
    let connection = server::observe(project, machine, accounts, names, claim.state()).await?.connected(name)?;
    let host_key = server::enrolled(machine, claim.state(), &connection)?;
    let target = OperationTarget::Machine(machine.id.clone());
    let unfinished = claim.state().journal().iter().find(|(id, entry)| id.target == target && id.action == OperationAction::Adopt && entry.outcome().is_none()).map(|(id, _)| id.clone());
    let (id, changed) = match (unfinished, claim.state().hosts.contains_key(name)) {
        (Some(id), held) => (id, !held),
        (None, true) => return Ok((host_key, false)),
        (None, false) => (OperationId { revision: Revision::new(Timestamp::now()), target, action: OperationAction::Adopt }, true),
    };
    claim
        .update(|state| {
            let now = Timestamp::now();
            state.hosts.insert(name.clone(), host_key.clone());
            let journal = state.journal_mut();
            journal.intend(&id, now, Some(machine.id.clone()))?;
            journal.complete(&id, NativeReceipt::Machine { identity: host_key.clone(), action: None }, now)
        })
        .await?;
    Ok((host_key, changed))
}

fn declared_machine<'definition>(environment: &'definition Environment, name: &Name) -> Result<&'definition Machine, DeploymentError> {
    environment
        .machines
        .iter()
        .find(|machine| machine.id.name() == name && machine.uses_ssh())
        .ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no declared server or direct SSH host with this name", environment.id) })
}
