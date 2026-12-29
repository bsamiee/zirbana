use core::fmt;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;

use itertools::{Either, Itertools};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::Refusal;
use zirbana_docker::{Docker, Label, Project};
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::execution::Execution;
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::Scope;

use crate::DeploymentError;
use crate::accounts::AccountError;
use crate::accounts::suppliers::Suppliers;
use crate::application::task::{self, Attempt, TaskRun};
use crate::changes::execution::Executor;
use crate::changes::{change, machine_address};
use crate::continuity::replacement;
use crate::definition::target;
use crate::errors::refused;
use crate::host::ownership::{Component, labelled};
use crate::host::{Host, Run};
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::network::ingress::{Publication, publications};
use crate::operator::Operator;
use crate::state::release::Running;
use crate::state::{Claim, Snapshot, claimed, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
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
        match (pending, object) {
            (Some(reason), _) => writeln!(out, "{address} pending ({reason})"),
            (None, Some(object)) => writeln!(out, "Request {request} of {address} is closed with {object}"),
            (None, None) => writeln!(out, "Request {request} of {address} is closed"),
        }
    }
}

pub(super) struct Engine {
    docker: Docker,
    pub(super) interrupted: BTreeMap<String, Address>,
}

impl Engine {
    pub(super) async fn observe(connections: &Connections<'_>, machine: &Machine, project: &Project, state: &Snapshot) -> Result<Self, DeploymentError> {
        let access = Box::pin(servers::observe(connections, machine, state)).await?;
        let docker = Docker::connect(zirbana_docker::Host::from(&access.connected(machine.id.name())?))?;
        let replacements = docker.replacements(project).await?;
        let containers = if replacements.is_empty() { Vec::new() } else { docker.project_containers(project).await? };
        let owners = containers.iter().filter_map(|container| owner(state, &machine.id, container.labels.as_ref())).collect::<BTreeMap<_, _>>();
        let unknown = machine_address(machine.id.name(), Some(Segment::Runtime));
        let interrupted = replacements.into_iter().map(|name| {
            let owner = owners.get(&name).unwrap_or(&unknown).clone();
            (name, owner)
        });
        Ok(Self { docker, interrupted: interrupted.collect() })
    }

    async fn recover(&self, operator: &Operator<'_>, state: &Snapshot, docker: &Docker, runtime: &Address) -> Result<(), DeploymentError> {
        let waiting = replacement::waiting(operator, state)?;
        let blocked = self.interrupted.values().filter(|owner| waiting.contains(*owner) || !waiting.is_empty() && *owner == runtime);
        DeploymentError::all(blocked.map(|owner| refused(owner, "finish restoring its data before resuming an interrupted replacement")))?;
        Ok(docker.recover_replacements(&operator.project, |name| self.interrupted.contains_key(name)).await?)
    }
}

#[derive(Clone, Copy)]
enum Recipient {
    Supplier,
    Zone,
    Archive,
    Task,
}

impl Recipient {
    fn of(address: &Address, record: &Record<Address>) -> Result<Self, DeploymentError> {
        match address.segments() {
            [Segment::Backup, Segment::Machine(machine)] => Err(refused(address, format!("has unfinished archive reservations. Repeat `apply` with `--recover-machine {machine}`"))),
            [Segment::Backup, Segment::Snapshot(_), ..] => Err(refused(address, "has an unfinished restore. Repeat its backup restore command or apply its saved plan")),
            [Segment::App(_), Segment::Release] => Err(between_releases(address, record)?),
            [Segment::Container(_), Segment::Ingress] => Err(refused(address, "has routes that nothing confirmed. Run `apply` to finish them")),
            [Segment::App(_), Segment::Process(_)] => Ok(Self::Task),
            [Segment::Route(_)] => Ok(Self::Zone),
            [owner @ .., Segment::Backup] if !matches!(owner, [Segment::Instance(_)]) => Ok(Self::Archive),
            _ => Ok(Self::Supplier),
        }
    }

    fn shows_nothing(self, open: &Request<Address>, failure: &DeploymentError) -> bool {
        let is_missing = |leaf: &DeploymentError| match leaf {
            DeploymentError::Change(ChangeError { fault, .. }) => matches!(fault, Fault::Unresolved(_) | Fault::Unfinished(Pending::Unobserved)),
            DeploymentError::Account(AccountError::Provider(error)) => matches!(error.refusal(), Some(Refusal::Absent | Refusal::Replaced | Refusal::Foreign)),
            _ => false,
        };
        match self {
            Self::Supplier => failure.leaves(None).all(|(_, leaf)| is_missing(leaf)),
            Self::Task => matches!(failure, DeploymentError::Resource { .. }) || matches!(Attempt::read(open), Ok(Some(Attempt::Started(TaskRun { exit: Some(_), .. })))),
            Self::Archive => true,
            Self::Zone => false,
        }
    }

    async fn give_up(self, claim: &Claim, address: &Address, open: &Request<Address>, apps: &[App]) -> Result<(), DeploymentError> {
        match self {
            Self::Supplier => {
                let abandoned = claim.record(address, |stored| stored.abandon(open.id, "an operator found that it made nothing".to_owned())).await?;
                abandoned.map_err(|fault| ChangeError { address: address.clone(), request: Some(open.id), fault }.into())
            }
            Self::Task => task::run_again(claim, address, open, Attempt::read(open)?.as_ref(), Some(apps)).await,
            Self::Archive => Ok(claim.record(address, |stored| stored.reject("an operator found that no store holds its archive".to_owned())).await?),
            Self::Zone => Ok(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn owner(state: &Snapshot, machine: &Id<{ Kind::Machine }>, labels: Option<&HashMap<String, String>>) -> Option<(String, Address)> {
    let owner = match Component::read(labels)? {
        Component::Process { process, .. } => Address::from(&process.app),
        Component::Container(id) => Address::from(&id),
        Component::Service { instance, .. } => state.services.address(&instance),
        Component::Ingress | Component::Tunnel(_) => machine_address(machine.name(), Some(Segment::Ingress)),
    };
    Some((labelled(labels, Label::Name)?.to_owned(), owner))
}

fn between_releases(address: &Address, record: &Record<Address>) -> Result<DeploymentError, DeploymentError> {
    let running = |request: Option<&Request<Address>>| Ok::<_, DeploymentError>(request.map(Running::read).transpose()?.flatten().unwrap_or_default());
    let [current, next] = [record.current.as_ref(), record.open()].try_map(running)?;
    let started = next.containers.values().filter(|id| current.containers.values().all(|former| former != *id)).count();
    let routes = match next.routes {
        Some(routes) if current.routes.as_ref() != Some(&routes) => format!("sent to {}", routes.gateway),
        Some(_) | None => "unchanged".to_owned(),
    };
    let progress = format!("is between two releases (new containers: {started}, routes: {routes})");
    Ok(refused(address, format!("{progress}. Run `apply` to finish it, or to replace it with the definition as it is now")))
}

pub(super) fn open(state: &Snapshot, environment: &Environment, machine: Option<&Name>) -> Result<BTreeSet<Address>, DeploymentError> {
    let requests = state.records.iter().filter(|(_, record)| record.open().is_some());
    let Some(machine) = machine else { return Ok(requests.map(|(address, _)| address.clone()).collect()) };
    let (declared, published) = (state.declared.as_deref().unwrap_or(environment), publications(state)?);
    let holds = |address: &Address| {
        let asset = declared.assets().find(|asset| asset.address().contains(address))?;
        asset.machine().or_else(|| declared.assets().find(|source| Some(source.address()) == asset.dependency())?.machine())
    };
    let is_on = |address: &Address, record: &Record<Address>| match address.segments() {
        [Segment::Machine(name), ..] => name == machine,
        [Segment::App(_), Segment::Release] | [Segment::Container(_), Segment::Ingress] => {
            let workload = address.parent();
            let serves = |(owner, publication): &(Address, Publication)| Some(owner) == workload.as_ref() && (publication.gateway.name() == machine || publication.backends.contains_key(machine));
            published.iter().any(serves) || record.live().filter_map(|request| Running::read(request).ok()?).any(|running| running.on(machine).next().is_some())
        }
        [Segment::App(_), Segment::Process(_)] => TaskRun::latest(record).and_then(|run| run.machine).is_some_and(|id| id.name() == machine),
        [Segment::Route(_)] | [Segment::Zone(_), Segment::Tunnel] => published.is_empty() || published.iter().any(|(_, publication)| publication.gateway.name() == machine),
        [.., Segment::Backup] => address.parent().is_some_and(|owner| state.services.home(&owner).is_some_and(|(instance, _)| state.home(instance) == Some(machine))),
        _ => holds(address).is_some_and(|id| id.name() == machine),
    };
    Ok(requests.filter(|(address, record)| is_on(address, record)).map(|(address, _)| address.clone()).collect())
}

pub(super) async fn settle(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    claim: &Claim,
    requests: &BTreeMap<Address, Option<&str>>,
    engines: &BTreeMap<Id<{ Kind::Machine }>, Engine>,
) -> Result<BTreeMap<Address, Result<(), DeploymentError>>, DeploymentError> {
    let state = claim.state();
    let interrupted = engines.iter().filter(|(_, engine)| !engine.interrupted.is_empty()).map(|(machine, _)| machine_address(machine.name(), Some(Segment::Runtime))).collect::<BTreeSet<_>>();
    let recovering = interrupted.iter().map(|runtime| Change { recorded: false, basis: None, ..change(&state, runtime.clone(), Action::Run, Value::Null) });
    let unfinished = requests.keys().filter_map(|address| {
        let record = state.record(address)?;
        Some((address, record, record.open()?))
    });
    let (resumed, undecided): (Vec<_>, BTreeMap<_, _>) = unfinished.partition_map(|(address, record, request)| match Recipient::of(address, record) {
        Ok(_) => Either::Left(Change { after: interrupted.clone(), ..request.resumed(address.clone()) }),
        Err(refusal) => Either::Right((address.clone(), Err(refusal))),
    });
    let graph = Graph::new(resumed.into_iter().chain(recovering), [])?;
    let recorded = state.declared.as_deref().unwrap_or(named);
    let added = named.machines.iter().filter(|machine| recorded.machines.iter().all(|known| known.id != machine.id));
    let environment = Environment { machines: recorded.machines.iter().chain(added).cloned().collect(), ..recorded.clone() };
    let connections = operator.connections(&environment);
    let dockers = engines.iter().map(|(machine, engine)| (machine.clone(), claim.fenced(engine.docker.clone()))).collect::<BTreeMap<_, _>>();
    let ingress = named.public_ingress(named.addressed_routes(&operator.document.apps).0.iter().map(|(_, route)| route));
    let suppliers = Suppliers { connections: &connections, claim, state: &state, ingress, dockers: &dockers };
    let settling = Executor { run, claim, settles: true, .. }.execute(graph, async |step| match step.change.address.segments() {
        [Segment::Machine(name), Segment::Runtime] if let Some((engine, docker)) = engines.get(name).zip(dockers.get(name)) =>
            engine.recover(operator, &state, docker, &step.change.address).await.map(|()| Outputs::default()),
        _ => {
            requests.get(&step.change.address).copied().flatten().into_iter().for_each(|object| step.identify(object));
            Box::pin(suppliers.perform(step, None)).await
        }
    });
    let Execution { completed, failed, .. } = settling.await.uninterrupted()?;
    claim.require_current().await?;
    let settled = completed.into_keys().map(|address| (address, Ok(())));
    Ok(undecided.into_iter().chain(settled).chain(failed.into_iter().map(|(address, failure)| (address, Err(failure)))).collect())
}

pub(super) fn reason(failure: DeploymentError) -> String {
    let next = if failure.is_unfinished() { ". Run the command that ordered it again to continue" } else { "" };
    format!("{}{next}", Report::new(failure))
}

pub async fn decide(run: &Run, document: &Document, host: &Host, environment: &Name, request: Uuid, object: Option<&str>) -> Result<Decision, DeploymentError> {
    let named = target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let state = run.bounded(async || operator.state().await).await?;
    let open = state.records.iter().find(|(_, record)| record.open().is_some_and(|open| open.id == request));
    let (address, record) = open.ok_or_else(|| DeploymentError::Unsupported { target: environment.clone(), reason: format!("no open request has the ID {request}. `state inspect` lists them") })?;
    let recipient = Recipient::of(address, record)?;
    let refusal = match (recipient, object) {
        (Recipient::Task, Some(_)) => Some("is a task, which makes no object. Settle it as absent to run it again"),
        (Recipient::Archive, Some(_)) => Some("is an archive, which its store finds by this request. Run `state repair` to ask that store, or settle it as absent"),
        (Recipient::Zone, _) => Some("has DNS records that nothing confirmed. Run `apply` to finish them"),
        (Recipient::Supplier, _) | (Recipient::Task | Recipient::Archive, None) => None,
    };
    refusal.map_or(Ok(()), |reason| Err(refused(address, reason)))?;
    let machine = TaskRun::latest(record).and_then(|run| run.machine).filter(|machine| named.machines.iter().any(|declared| declared.id == *machine));
    let engines = match machine {
        Some(machine) => {
            let connected = run.bounded(async || operator.docker(Some(machine.name()), &state).await).await;
            let docker = connected.map_err(|error| error.during(format!("ask {machine} whether {address} still runs")))?;
            BTreeMap::from([(machine, Engine { docker, interrupted: BTreeMap::new() })])
        }
        None => BTreeMap::new(),
    };
    let scope = Scope::write([claimed(address)]).reading([environment_address()]);
    let deciding = operator.claimed(run, scope, format!("state settle {environment} {request}"), async |claim| {
        let sent = |state: &Snapshot| state.record(address).and_then(Record::open).filter(|sent| sent.id == request).cloned();
        sent(&claim.state()).ok_or_else(|| ChangeError { address: address.clone(), request: Some(request), fault: Fault::Stale })?;
        let settled = settle(run, &operator, named, claim, &BTreeMap::from([(address.clone(), object)]), &engines).await?.remove(address);
        match (settled.and_then(Result::err), sent(&claim.state())) {
            (None, _) => Ok((claim.state().held(address)?.map(|held| held.identity.id), None)),
            (Some(_), None) if object.is_none() => Ok((None, None)),
            (Some(failure), Some(open)) if object.is_none() && recipient.shows_nothing(&open, &failure) => recipient.give_up(claim, address, &open, &document.apps).await.map(|()| (None, None)),
            (Some(failure), _) => Ok((None, Some(reason(failure)))),
        }
    });
    let (object, pending) = deciding.await?;
    Ok(Decision { environment: environment.clone(), address: address.clone(), request, object, pending })
}
