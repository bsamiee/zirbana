use core::fmt;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;

use jiff::Timestamp;
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use zirbana::environment::Environment;
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_compute::machines::PowerState;
use zirbana_docker::{Docker, Project};
use zirbana_provisioning::execution::{ChangeError, Execution, Failure, Fault};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::record::Request;

use super::receipts;
use crate::accounts::Accounts;
use crate::accounts::requirements::Scope;
use crate::host::{Host, Run};
use crate::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::machines::connections::{Connections, enrolled};
use crate::machines::servers;
use crate::network::Topology;
use crate::operator::Operator;
use crate::state::{Claim, DeploymentIdentity};
use crate::suppliers::{Suppliers, change};
use crate::{DeploymentError, application, ingress};

// --- [VALUES] --------------------------------------------------------------------------

const OBSERVES_WITHIN: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Adoption {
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
    pub resources: BTreeMap<Address, Result<(), String>>,
    pub operations: Vec<(OperationId, Result<OperationOutcome, String>)>,
}

impl RepairReport {
    #[must_use]
    pub fn partial(&self) -> bool {
        (self.machine.is_none() && self.pending.is_some())
            || self.machines.values().any(Result::is_err)
            || self.resources.values().any(Result::is_err)
            || self.operations.iter().any(|(_, result)| result.is_err())
    }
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
        self.resources.iter().try_for_each(|(address, result)| match result {
            Ok(()) => writeln!(out, "{address} settled"),
            Err(reason) => writeln!(out, "{address} pending ({reason})"),
        })?;
        self.operations.iter().try_for_each(|(id, result)| match result {
            Ok(OperationOutcome::Applied) => writeln!(out, "{id} applied"),
            Ok(OperationOutcome::Rejected { reason }) => writeln!(out, "{id} rejected ({reason})"),
            Err(reason) => writeln!(out, "{id} pending ({reason})"),
        })
    }
}

impl fmt::Display for Adoption {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let action = if self.changed { "Adopted" } else { "Confirmed" };
        write!(out, "{action} {} in {}", self.machine, self.environment)?;
        self.allocation.iter().try_for_each(|id| write!(out, " ({id})"))?;
        writeln!(out)
    }
}

struct Recovery<'context> {
    named: &'context Environment,
    accounts: &'context Accounts,
    project: &'context Project,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REPAIR]

pub async fn repair(run: &Run, document: &Document, host: &Host, environment: &Name, selected: Option<&Name>) -> Result<RepairReport, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let targets = match selected {
        Some(name) if named.retire_machines.iter().any(|retired| retired.machine.name() == name) => Vec::new(),
        Some(name) => vec![declared_machine(named, name)?],
        None => named.machines.iter().filter(|machine| machine.uses_ssh()).collect(),
    };
    let operator = Operator::open(run, document, Some(named), host, Scope::Repair).await?;
    operator
        .claimed(run, format_args!("state repair {environment}"), async |claim| {
            let (accounts, project, connections) = (&operator.accounts, &operator.project, &operator.connections(named));
            let resources = settle(run, &operator, named, claim, selected).await?;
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
            let context = Recovery { named, accounts, project };
            for (id, entry) in queued {
                let result = match claim.state().journal().get(&id).and_then(Operation::outcome).cloned() {
                    Some(outcome) => Ok(outcome),
                    None => match receipts::recorded(&id, &entry) {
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
                let connected = async {
                    let known = claim.state().contents.hosts.contains_key(name) || claim.state().held(&(&target.id).into())?.is_some();
                    let Some(()) = known.then_some(()) else { return Ok(false) };
                    let observed = Box::pin(servers::observe(connections, target, &claim.state())).await?;
                    let connection = match observed.connection {
                        Ok(Some(connection)) => connection,
                        _ if observed.instance.as_ref().is_some_and(|instance| instance.observed.power == PowerState::Stopped) => return Ok(true),
                        Ok(None) => return Err(DeploymentError::Unsupported { target: name.clone(), reason: "awaiting native allocation evidence".to_owned() }),
                        Err(error) => return Err(error),
                    };
                    let docker = Docker::connect(zirbana_docker::Host::from(&connection))?;
                    claim.require_current().await?;
                    let recovered = docker.recover_replacements(project, |_| true).await;
                    engines.insert(name.clone(), docker);
                    recovered.map(|()| true).map_err(DeploymentError::from)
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
            Ok(RepairReport { environment: environment.clone(), machine: selected.cloned(), pending: claim.state().pending().cloned(), committed, machines, resources, operations })
        })
        .await
}

async fn settle(run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim, selected: Option<&Name>) -> Result<BTreeMap<Address, Result<(), String>>, DeploymentError> {
    let state = claim.state();
    let recorded = state.contents.declared.as_deref().unwrap_or(named);
    let concerns = |address: &Address| {
        let is_machine = |name: &Name| address.segments().first() == Some(&Segment::Machine(name.clone()));
        let is_used =
            |name: &Name| recorded.assets().any(|asset| asset.address().contains(address) && [asset.machine(), asset.attachment()].into_iter().flatten().any(|machine| machine.name() == name));
        selected.is_none_or(|name| is_machine(name) || is_used(name))
    };
    let open = state.records.iter().filter(|(address, _)| concerns(address)).filter_map(|(address, record)| Some((address, record.open()?))).collect::<Vec<_>>();
    let changes = open.iter().map(|(address, request)| Change { within: None, ..request.resumed((*address).clone()) });
    let graph = Graph::new(changes, []).map_err(|invalid| DeploymentError::Reported(invalid.to_string()))?;
    let suppliers = Suppliers {
        topology: Topology { backend: &operator.document.backend, environment: recorded, accounts: &operator.accounts },
        connections: &operator.connections(recorded),
        project: &operator.project,
        ingress: recorded.ingress.as_ref(),
        claim,
        dockers: &BTreeMap::new(),
    };
    let stop = CancellationToken::new();
    stop.cancel();
    let Execution { completed, mut failed, .. } = suppliers.execute(graph, stop, run.parallel).await;
    for address in open.iter().filter(|(address, request)| request.action == Action::Remove && completed.contains_key(*address)).map(|(address, _)| *address) {
        suppliers.forget(address).await?;
    }
    let settled = |(address, _): &(&Address, &Request<Address>)| {
        let result = match failed.remove(*address) {
            None if completed.contains_key(*address) => Ok(()),
            None => Err("the request is recorded and was never sent. Resume the deployment to submit it".to_owned()),
            Some(Failure::Effect(DeploymentError::Change(ChangeError { fault: Fault::Unfinished(_), request, .. })) | Failure::Change(ChangeError { fault: Fault::Unfinished(_), request, .. })) =>
                Err(format!("its supplier shows no finished result for request {}. Run `apply` to continue it", request.map_or_default(|id| id.to_string()))),
            Some(failure) => Err(Report::new(failure).to_string()),
        };
        ((*address).clone(), result)
    };
    Ok(open.iter().map(settled).collect())
}

async fn commit(claim: &Claim, machines: &BTreeMap<Name, Result<bool, String>>) -> Result<Option<DeploymentIdentity>, DeploymentError> {
    let state = claim.state();
    let Some(pending) = state.pending() else { return Ok(None) };
    let blocked = machines.values().any(Result::is_err)
        || claim.state().journal().unsettled().any(|(id, _)| matches!(id.target, OperationTarget::Ingress { .. } | OperationTarget::Route(_)))
        || claim.state().records.values().any(|record| record.open().is_some());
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
                Some(Some((id.clone(), *digest))),
            (OperationTarget::Release, _, _, _) => None,
            (_, _, _, Some(OperationOutcome::Applied)) => Some(release),
            _ => None,
        })
        .flatten();
    let Some((id, digest)) = sealed else { return Ok(None) };
    Ok(Some(claim.update(|draft| draft.commit_release(&id, digest, Timestamp::now())).await?))
}

impl Recovery<'_> {
    async fn operation(&self, claim: &Claim, docker: Option<&Docker>, id: &OperationId, entry: &Operation) -> Result<Result<OperationOutcome, String>, DeploymentError> {
        if let Some(outcome) = claim.state().journal().get(id).and_then(Operation::outcome) {
            return Ok(Ok(outcome.clone()));
        }
        let recovered = match (&id.target, id.action) {
            (OperationTarget::DatabaseSeed { .. }, OperationAction::Create) => match docker {
                Some(docker) => application::seeds::repair(docker, self.project, claim, id).await,
                None => return Ok(Err("the database machine is unavailable".to_owned())),
            },
            (OperationTarget::Route(_), _) => ingress::dns::repair((self.named, self.project), self.accounts, claim, id, OBSERVES_WITHIN).await,
            (OperationTarget::Ingress { .. }, _) => match docker {
                Some(docker) => ingress::repair(self.project, docker, claim, id).await,
                None => return Ok(Err("the recorded ingress Docker daemon is unavailable".to_owned())),
            },
            _ => return receipts::settle(self.project, claim, docker, id, entry).await,
        };
        Ok(isolated(recovered)?.and_then(|proved| {
            proved.then(|| claim.state().journal().get(id).and_then(Operation::outcome).cloned()).flatten().ok_or_else(|| match id.action {
                OperationAction::Retire => "removal is unconfirmed. Run `destroy` again to review what remains".to_owned(),
                _ => "the operation has no confirmed outcome".to_owned(),
            })
        }))
    }
}

fn isolated<T>(result: Result<T, DeploymentError>) -> Result<Result<T, String>, DeploymentError> { Ok(DeploymentError::contained(result)?.map_err(|error| Report::new(error).to_string())) }

const fn independent(id: &OperationId) -> bool {
    !matches!(
        id.target,
        OperationTarget::Task { .. }
            | OperationTarget::Seed { .. }
            | OperationTarget::DatabaseSeed { .. }
            | OperationTarget::Machine(_)
            | OperationTarget::Container { .. }
            | OperationTarget::Network { .. }
            | OperationTarget::Ingress { .. }
    )
}

fn responsible<'entry>(id: &'entry OperationId, entry: &'entry Operation) -> Option<&'entry Name> { entry.responsible_machine(id) }

// --- [ADOPTION]

pub async fn adopt(run: &Run, document: &Document, host: &Host, environment: &Name, machine: &Name) -> Result<Adoption, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let machine = declared_machine(named, machine)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Access).await?;
    operator
        .claimed(run, format_args!("state adopt {environment} {}", machine.id.name()), async |claim| {
            let connections = &operator.connections(named);
            let name = machine.id.name();
            let (ssh_host_key, changed) = match (&machine.origin, &machine.capacity) {
                (_, Capacity::Ssh(_)) => adopt_ssh(connections, machine, claim).await?,
                (Origin::Existing(_) | Origin::Adopt(_), _) => {
                    let state = claim.state();
                    let address = Address::from(&machine.id);
                    let recorded = state.contents.hosts.contains_key(name) && state.held(&address)?.is_some();
                    let suppliers = Suppliers {
                        topology: Topology { backend: &document.backend, environment: named, accounts: &operator.accounts },
                        connections,
                        project: &operator.project,
                        ingress: None,
                        claim,
                        dockers: &BTreeMap::new(),
                    };
                    let action = if state.held(&address)?.is_some() { Action::Update } else { Action::Adopt };
                    suppliers.settle(change(&state, address, action, servers::work(machine)?)).await?;
                    let connection = servers::first_login(connections, machine, &claim.state()).await?;
                    let host_key = enrolled(machine, &claim.state(), &connection)?;
                    servers::record_host(claim, name, host_key.clone()).await?;
                    (host_key, !recorded)
                }
                (Origin::Create, _) => return Err(DeploymentError::Unsupported { target: machine.id.name().clone(), reason: "adoption requires a machine declared with `adopt`".to_owned() }),
            };
            let allocation = claim.state().held(&(&machine.id).into())?.map(|held| held.identity.id);
            Ok(Adoption { environment: environment.clone(), machine: machine.id.clone(), ssh_host_key, allocation, changed })
        })
        .await
}

async fn adopt_ssh(connections: &Connections<'_>, machine: &Machine, claim: &Claim) -> Result<(String, bool), DeploymentError> {
    let (name, state) = (machine.id.name(), claim.state());
    let connection = connections.client(machine, &state).await?;
    let host_key = enrolled(machine, &state, &connection)?;
    let is_changed = !state.contents.hosts.contains_key(name);
    if is_changed {
        servers::record_host(claim, name, host_key.clone()).await?;
    }
    Ok((host_key, is_changed))
}

fn declared_machine<'definition>(environment: &'definition Environment, name: &Name) -> Result<&'definition Machine, DeploymentError> {
    environment
        .machines
        .iter()
        .find(|machine| machine.id.name() == name && machine.uses_ssh())
        .ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no declared server or direct SSH host with this name", environment.id) })
}
