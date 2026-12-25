use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use serde::Serialize;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_compute::machines::PowerState;
use zirbana_docker::{Docker, Project};
use zirbana_placement::postgres::POOLER;
use zirbana_provisioning::execution::{ChangeError, Execution, Failure, Fault};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::record::Request;

use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::application::task::Attempt;
use crate::changes::change;
use crate::host::{Host, Run};
use crate::machines::connections::{Connections, enrolled};
use crate::machines::servers;
use crate::network::Topology;
use crate::operator::Operator;
use crate::release::Running;
use crate::state::{Claim, DeploymentIdentity, Snapshot, claimed};
use crate::storage::refused;
use crate::suppliers::Suppliers;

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
pub struct Decision {
    pub environment: Name,
    pub address: Address,
    pub request: Uuid,
    pub object: Option<String>,
    pub pending: Option<String>,
}

impl fmt::Display for Decision {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { address, request, object, pending, .. } = self;
        match object {
            Some(object) => writeln!(out, "Request {request} of {address} made {object}")?,
            None => writeln!(out, "Request {request} of {address} made nothing. The next `apply` orders again")?,
        }
        pending.iter().try_for_each(|reason| writeln!(out, "{address} pending ({reason})"))
    }
}

#[derive(Debug, Serialize)]
pub struct RepairReport {
    pub environment: Name,
    pub machine: Option<Name>,
    pub pending: Option<DeploymentIdentity>,
    pub machines: BTreeMap<Name, Result<bool, String>>,
    pub resources: BTreeMap<Address, Result<(), String>>,
}

impl RepairReport {
    #[must_use]
    pub fn partial(&self) -> bool { (self.machine.is_none() && self.pending.is_some()) || self.machines.values().any(Result::is_err) || self.resources.values().any(Result::is_err) }
}

impl fmt::Display for RepairReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Recovery of {}", self.environment)?;
        self.pending.iter().try_for_each(|identity| writeln!(out, "Release {} is pending. Run `apply` to finish it", identity.revision))?;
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
    let claiming = match selected {
        Some(name) => touched(&run.bounded(async || operator.state().await).await?, named, name),
        None => zirbana_state::Scope::everything(),
    };
    operator
        .claimed(run, (claiming, format_args!("state repair {environment}")), async |claim| {
            let (project, connections) = (&operator.project, &operator.connections(named));
            let unfinished = |workloads| concerning(&claim.state(), named, selected, workloads).into_iter().filter(|address| claim.writes(address)).collect::<BTreeSet<_>>();
            let mut resources = settle(run, &operator, named, claim, &unfinished(false), None).await?;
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
                    let recovered = docker.recover_replacements(project, |unit| owns(claim, project, unit)).await;
                    engines.insert(target.id.clone(), docker);
                    recovered.map(|()| true).map_err(DeploymentError::from)
                }
                .await;
                machines.insert(name.clone(), isolated(connected)?);
            }
            resources.extend(settle(run, &operator, named, claim, &unfinished(true), Some(&engines)).await?);
            Ok(RepairReport { environment: environment.clone(), machine: selected.cloned(), pending: claim.state().pending().cloned(), machines, resources })
        })
        .await
}

fn is_workload(address: &Address) -> bool { matches!(address.segments(), [Segment::App(_) | Segment::Container(_), ..]) }

fn concerns(state: &Snapshot, named: &Environment, address: &Address, name: &Name) -> bool {
    let recorded = state.contents.declared.as_deref().unwrap_or(named);
    let is_machine = address.segments().first() == Some(&Segment::Machine(name.clone()));
    let is_used = recorded.assets().any(|asset| asset.address().contains(address) && [asset.machine(), asset.attachment()].into_iter().flatten().any(|machine| machine.name() == name));
    let ran_on = || state.record(address).and_then(Attempt::latest).and_then(|attempt| attempt.machine).is_some_and(|machine| machine.name() == name);
    let is_there = |request: &Request<Address>| Running::read(request).ok().flatten().is_some_and(|running| running.containers.values().any(|replica| replica.machine == *name));
    let runs = || state.record(address).is_some_and(|record| record.standing.iter().chain(record.open()).any(is_there));
    is_machine || is_used || is_workload(address) && (ran_on() || address.kind() == Kind::Release && runs())
}

fn concerning(state: &Snapshot, named: &Environment, selected: Option<&Name>, workloads: bool) -> BTreeSet<Address> {
    let open = state.records.iter().filter(|(address, record)| record.open().is_some() && is_workload(address) == workloads).map(|(address, _)| address);
    open.filter(|address| selected.is_none_or(|name| concerns(state, named, address, name))).cloned().collect()
}

fn touched(state: &Snapshot, named: &Environment, name: &Name) -> zirbana_state::Scope {
    let recorded = state.records.keys().filter(|address| matches!(address.segments(), [Segment::Container(_), ..]) || concerns(state, named, address, name)).map(claimed);
    let instances = state.contents.record.instances.keys().filter(|instance| state.contents.volumes.get(*instance).is_none_or(|on| on == name));
    let instances = instances.map(|instance| Address::from(Segment::Instance(instance.clone())));
    zirbana_state::Scope::write(recorded.chain(instances).chain([Segment::Machine(name.clone()).into()])).reading([crate::state::environment()])
}

fn owns(claim: &Claim, project: &Project, unit: &str) -> bool {
    let Some(name) = unit.strip_prefix(&project.container_name("")) else { return false };
    let is_claimed = |kind: Kind, held: &str| claim.writes(&format_args!("{kind}:{held}"));
    match name.split('.').collect::<Vec<_>>().as_slice() {
        ["app", app, ..] => is_claimed(Kind::App, app),
        [held] =>
            is_claimed(Kind::Container, held) || [Some(*held), held.strip_suffix(POOLER).and_then(|held| held.strip_suffix('-'))].into_iter().flatten().any(|held| is_claimed(Kind::Instance, held)),
        _ => true,
    }
}

async fn settle(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    claim: &Claim,
    chosen: &BTreeSet<Address>,
    engines: Option<&BTreeMap<Id<{ Kind::Machine }>, Docker>>,
) -> Result<BTreeMap<Address, Result<(), String>>, DeploymentError> {
    let state = claim.state();
    let recorded = state.contents.declared.as_deref().unwrap_or(named);
    let open = chosen.iter().filter_map(|address| Some((address, state.record(address)?.open()?))).collect::<Vec<_>>();
    let is_supplied = |address: &Address| !matches!(address.segments(), [Segment::App(_), Segment::Release] | [Segment::Container(_), Segment::Ingress]);
    let changes = open.iter().filter(|(address, _)| is_supplied(address)).map(|(address, request)| Change { within: None, ..request.resumed((*address).clone()) });
    let graph = Graph::new(changes, []).map_err(|invalid| DeploymentError::Reported(invalid.to_string()))?;
    let none = BTreeMap::new();
    let suppliers = Suppliers {
        topology: Topology { backend: &operator.document.backend, environment: recorded, accounts: &operator.accounts },
        connections: &operator.connections(recorded),
        project: &operator.project,
        ingress: recorded.ingress.as_ref(),
        claim,
        dockers: engines.unwrap_or(&none),
    };
    let stop = CancellationToken::new();
    stop.cancel();
    let Execution { completed, mut failed, .. } = suppliers.execute(graph, stop, run.parallel).await;
    for address in open.iter().filter(|(address, request)| request.action == Action::Remove && completed.contains_key(*address)).map(|(address, _)| *address) {
        suppliers.forget(address).await?;
    }
    let settled = |(address, _): &(&Address, &Request<Address>)| {
        let result = match failed.remove(*address) {
            None if !is_supplied(address) => Err("its containers and routes are between two releases. Run `apply` to continue it".to_owned()),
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

fn isolated<T>(result: Result<T, DeploymentError>) -> Result<Result<T, String>, DeploymentError> { Ok(DeploymentError::contained(result)?.map_err(|error| Report::new(error).to_string())) }

// --- [DECISION]

pub async fn decide(run: &Run, document: &Document, host: &Host, environment: &Name, request: Uuid, object: Option<&str>) -> Result<Decision, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Repair).await?;
    let state = run.bounded(async || operator.state().await).await?;
    let open = state.records.iter().find(|(_, record)| record.open().is_some_and(|open| open.id == request)).map(|(address, _)| address.clone());
    let address = open.ok_or_else(|| DeploymentError::Unsupported { target: environment.clone(), reason: format!("no open request has the ID {request}. `state inspect` lists them") })?;
    let scope = zirbana_state::Scope::write([claimed(&address)]).reading([crate::state::environment()]);
    operator
        .claimed(run, (scope, format_args!("state settle {environment} {request}")), async |claim| {
            let is_release = matches!(address.segments(), [Segment::App(_), Segment::Release] | [Segment::Container(_), Segment::Ingress]);
            (!is_release).ok_or_else(|| refused(&address, "is between two releases. Run `apply` to continue it"))?;
            let deciding = claim.record(&address, |record| record.decide(request, object)).await?;
            deciding.map_err(|fault| ChangeError { address: address.clone(), request: Some(request), fault })?;
            let settled = settle(run, &operator, named, claim, &BTreeSet::from([address.clone()]), None).await?;
            Ok(Decision { environment: environment.clone(), address, request, object: object.map(str::to_owned), pending: settled.into_values().find_map(Result::err) })
        })
        .await
}

// --- [ADOPTION]

pub async fn adopt(run: &Run, document: &Document, host: &Host, environment: &Name, machine: &Name) -> Result<Adoption, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let machine = declared_machine(named, machine)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Access).await?;
    let scope = zirbana_state::Scope::write([Address::from(&machine.id)]).reading([crate::state::environment()]);
    operator
        .claimed(run, (scope, format_args!("state adopt {environment} {}", machine.id.name())), async |claim| {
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
