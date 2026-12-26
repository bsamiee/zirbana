use core::{fmt, future::pending};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{Capacity, Machine, Reach};
use zirbana::reference::{Address, Id, Kind, Origin, ProcessReference, Segment};
use zirbana::{names::Name, project::Document};
use zirbana_docker::{Docker, Label, Project};
use zirbana_postgres::installation::POOLER;
use zirbana_provisioning::execution::{ChangeError, Execution, Fault, Outputs};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::record::{Record, Request};

use crate::DeploymentError;
use crate::accounts::compute::provider;
use crate::application::task::{self, Attempt, TaskRun};
use crate::apply::{completed, execute};
use crate::changes::{self, acquisition_action, change, object_input, object_outputs};
use crate::host::{Host, Run};
use crate::ingress::{Publication, publications};
use crate::ownership::{WorkloadLabel, labelled, unit_name};
use crate::release::Running;
use crate::state::{Claim, DeploymentIdentity, Snapshot, claimed};
use crate::storage::refused;
use crate::suppliers::{Identities, Suppliers};
use crate::{machines::connections::Connections, machines::servers, operator::Operator};

// --- [VALUES] --------------------------------------------------------------------------

const ADOPTION: &str = "adoption";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Adoption {
    pub environment: Name,
    pub machine: Id<{ Kind::Machine }>,
    pub ssh_host_key: String,
    pub allocation: Option<String>,
    pub changed: bool,
}

impl fmt::Display for Adoption {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let action = if self.changed { "Adopted" } else { "Confirmed" };
        write!(out, "{action} {} in {}", self.machine, self.environment)?;
        self.allocation.iter().try_for_each(|id| write!(out, " ({id})"))?;
        writeln!(out)
    }
}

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
        match object {
            Some(object) => writeln!(out, "Request {request} of {address} made {object}")?,
            None => writeln!(out, "Request {request} of {address} made nothing, so it can be sent again")?,
        }
        pending.iter().try_for_each(|reason| writeln!(out, "{address} pending ({reason})"))
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct RepairReport {
    pub environment: Name,
    pub machine: Option<Name>,
    pub pending: Option<DeploymentIdentity>,
    pub unrecorded: BTreeSet<Name>,
    pub resources: BTreeMap<Address, Result<(), String>>,
}

impl RepairReport {
    #[must_use]
    pub fn is_partial(&self) -> bool { self.machine.is_none() && self.pending.is_some() || self.resources.values().any(Result::is_err) }
}

impl fmt::Display for RepairReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Recovery of {}", self.environment)?;
        self.pending.iter().try_for_each(|identity| writeln!(out, "Release {} is pending. Run `apply` to finish it", identity.revision))?;
        self.unrecorded.iter().try_for_each(|machine| writeln!(out, "{machine} has no recorded identity"))?;
        self.resources.iter().try_for_each(|(address, result)| match result {
            Ok(()) => writeln!(out, "{address} settled"),
            Err(reason) => writeln!(out, "{address} pending ({reason})"),
        })
    }
}

struct Engine {
    docker: Docker,
    interrupted: BTreeMap<String, Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REPAIR]

pub async fn repair(run: &Run, document: &Document, host: &Host, environment: &Name, selected: Option<&Name>) -> Result<RepairReport, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let targets = match selected {
        Some(name) if named.retire_machines.iter().any(|retired| retired.machine.name() == name) => Vec::new(),
        Some(name) => vec![declared_machine(named, name)?],
        None => named.machines.iter().filter(|machine| machine.reach() != Reach::Priced).collect(),
    };
    let operator = Operator::connecting(run, document, Some(named), host);
    let (state, unrecorded, observed) = run
        .bounded(async || {
            let (state, connections) = (operator.state().await?, operator.connections(named));
            let is_recorded = |machine: &&Machine| state.hosts.contains_key(machine.id.name()) || state.record(&(&machine.id).into()).is_some_and(|record| record.standing.is_some());
            let (recorded, unrecorded): (Vec<_>, Vec<_>) = targets.into_iter().partition(is_recorded);
            let observing = stream::iter(recorded).map(async |machine| (&machine.id, observe(&connections, machine, &operator.project, &state).await));
            let observed = observing.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await;
            Ok::<_, DeploymentError>((state, unrecorded, observed))
        })
        .await?;
    let runtime = |machine: &Id<{ Kind::Machine }>| changes::machine_address(machine.name(), Some(Segment::Runtime));
    let (engines, unreached): (BTreeMap<_, _>, BTreeMap<_, _>) = observed.into_iter().partition_map(|(machine, found)| match found {
        Ok(engine) => Either::Left((machine.clone(), engine)),
        Err(failure) => Either::Right((runtime(machine), Err(failure))),
    });
    let requests = unfinished(&state, named, selected)?;
    let touched = requests.iter().map(claimed).chain(engines.values().flat_map(|engine| engine.interrupted.values().cloned())).collect::<BTreeSet<_>>();
    let settling = (!touched.is_empty()).then(async || {
        let scope = zirbana_state::Scope::write(&touched).reading([crate::state::environment(), Segment::Backup.into()]);
        operator.claimed(run, scope, format!("state repair {environment}"), async |claim| settle(run, &operator, named, claim, &requests, &engines).await).await
    });
    let settled = OptionFuture::from(settling).await.transpose()?.unwrap_or_default();
    let idle = engines.iter().filter(|(_, engine)| engine.interrupted.is_empty()).map(|(machine, _)| (runtime(machine), Ok(())));
    Ok(RepairReport {
        environment: environment.clone(),
        machine: selected.cloned(),
        pending: state.pending().cloned(),
        unrecorded: unrecorded.into_iter().map(|machine| machine.id.name().clone()).collect(),
        resources: settled.into_iter().chain(unreached).chain(idle).map(|(address, result)| (address, result.map_err(reason))).collect(),
    })
}

async fn observe(connections: &Connections<'_>, machine: &Machine, project: &Project, state: &Snapshot) -> Result<Engine, DeploymentError> {
    let access = Box::pin(servers::observe(connections, machine, state)).await?;
    let docker = Docker::connect(zirbana_docker::Host::from(&access.connected(machine.id.name())?))?;
    let units = docker.replacements(project).await?;
    let listed = OptionFuture::from((!units.is_empty()).then(|| docker.project_containers(project))).await.transpose()?.unwrap_or_default();
    let owners = listed.iter().filter_map(|held| holder(state, project, &machine.id, held.labels.as_ref())).collect::<BTreeMap<_, _>>();
    let unknown = changes::machine_address(machine.id.name(), Some(Segment::Runtime));
    let interrupted = units.into_iter().map(|unit| {
        let owner = owners.get(&unit).unwrap_or(&unknown).clone();
        (unit, owner)
    });
    Ok(Engine { docker, interrupted: interrupted.collect() })
}

fn holder(state: &Snapshot, project: &Project, machine: &Id<{ Kind::Machine }>, labels: Option<&HashMap<String, String>>) -> Option<(String, Address)> {
    let name = labelled(labels, Label::Name)?;
    match (labelled(labels, WorkloadLabel::Application), name.parse::<Id<{ Kind::Container }>>()) {
        (Some(process), _) => Some((name.to_owned(), Address::from(&ProcessReference::from_hostname(process).ok()?.app))),
        (None, Ok(slot)) => {
            let runs = |instance: &&Name| [None, Some(POOLER)].into_iter().any(|part| unit_name(instance, part).is_ok_and(|unit| unit == *slot.name()));
            let instance = state.services.instances.keys().find(runs);
            Some((project.container_name(slot.name()), instance.map_or_else(|| Address::from(&slot), |instance| state.services.address(instance))))
        }
        (None, Err(_)) => Some((name.to_owned(), changes::machine_address(machine.name(), Some(Segment::Ingress)))),
    }
}

fn unfinished(state: &Snapshot, named: &Environment, selected: Option<&Name>) -> Result<BTreeSet<Address>, DeploymentError> {
    let recorded = state.declared.as_deref().unwrap_or(named);
    let published = selected.map(|_| publications(state)).transpose()?.unwrap_or_default();
    let located = |address: &Address| {
        let asset = recorded.assets().find(|asset| asset.address().contains(address))?;
        asset.machine().or_else(|| recorded.assets().find(|source| Some(source.address()) == asset.dependency())?.machine())
    };
    let is_on = |name: &Name, address: &Address, record: &Record<Address>| match address.segments() {
        [Segment::Machine(machine), ..] => machine == name,
        [Segment::App(_), Segment::Release] | [Segment::Container(_), Segment::Ingress] => {
            let owner = address.parent();
            let serves = |(held, publication): &(Address, Publication)| Some(held) == owner.as_ref() && (publication.gateway.name() == name || publication.backends.contains_key(name));
            published.iter().any(serves) || record.live().filter_map(|request| Running::read(request).ok()?).any(|running| running.on(name).next().is_some())
        }
        [Segment::App(_), Segment::Process(_)] => TaskRun::latest(record).and_then(|run| run.machine).is_some_and(|machine| machine.name() == name),
        [Segment::Route(_)] | [Segment::Zone(_), Segment::Tunnel] => published.is_empty() || published.iter().any(|(_, publication)| publication.gateway.name() == name),
        [.., Segment::Backup] => address.parent().is_some_and(|owner| state.services.home(&owner).is_some_and(|(instance, _)| state.home(instance) == Some(name))),
        _ => located(address).is_some_and(|machine| machine.name() == name),
    };
    let open = state.records.iter().filter(|(address, record)| record.open().is_some() && selected.is_none_or(|name| is_on(name, address, record)));
    Ok(open.map(|(address, _)| address.clone()).collect())
}

fn supplied(address: &Address, record: &Record<Address>) -> Result<(), DeploymentError> {
    match address.segments() {
        [Segment::Backup, Segment::Machine(machine)] => Err(refused(address, format!("has unfinished archive reservations. Repeat `apply` with `--recover-machine {machine}`"))),
        [Segment::Backup, Segment::Snapshot(_), ..] => Err(refused(address, "has an unfinished restore. Repeat its backup restore command or apply its saved plan")),
        [Segment::App(_), Segment::Release] => {
            let read = |request: Option<&Request<Address>>| Ok::<_, DeploymentError>(request.map(Running::read).transpose()?.flatten().unwrap_or_default());
            let [standing, open] = [record.standing.as_ref(), record.open()].try_map(read)?;
            let started = open.containers.values().filter(|id| standing.containers.values().all(|held| held != *id)).count();
            let switched = open.routes.filter(|routes| standing.routes.as_ref() != Some(routes));
            let routes = switched.map_or_else(|| "unchanged".to_owned(), |routes| format!("sent to {}", routes.gateway));
            let between = format!("is between two releases (new containers: {started}, routes: {routes})");
            Err(refused(address, format!("{between}. Run `apply` to finish it, or to replace it with the definition as it is now")))
        }
        [Segment::Container(_), Segment::Ingress] => Err(refused(address, "has routes that nothing confirmed. Run `apply` to finish them")),
        _ => Ok(()),
    }
}

async fn settle(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    claim: &Claim,
    requests: &BTreeSet<Address>,
    engines: &BTreeMap<Id<{ Kind::Machine }>, Engine>,
) -> Result<BTreeMap<Address, Result<(), DeploymentError>>, DeploymentError> {
    let state = claim.state();
    let waiting = engines.values().any(|engine| !engine.interrupted.is_empty()).then(|| crate::continuity::replacement::waiting(operator, &state)).transpose()?.unwrap_or_default();
    let dockers = engines.iter().map(|(machine, engine)| (machine.clone(), claim.fenced(engine.docker.clone()))).collect::<BTreeMap<_, _>>();
    let declared = state.declared.as_deref().unwrap_or(named);
    let adopting = named.machines.iter().filter(|machine| declared.machines.iter().all(|held| held.id != machine.id));
    let recorded = Environment { machines: declared.machines.iter().chain(adopting).cloned().collect(), ..declared.clone() };
    let open = requests.iter().filter_map(|address| Some((address, state.record(address)?))).filter_map(|(address, record)| Some((address, record, record.open()?)));
    let (left, resumed): (BTreeMap<_, _>, Vec<_>) = open.partition_map(|(address, record, request)| match supplied(address, record) {
        Ok(()) => Either::Right(request.resumed(address.clone())),
        Err(refusal) => Either::Left((address.clone(), Err(refusal))),
    });
    let interrupted = engines.iter().filter(|(_, engine)| !engine.interrupted.is_empty()).map(|(machine, _)| changes::machine_address(machine.name(), Some(Segment::Runtime))).collect::<BTreeSet<_>>();
    let recovering = interrupted.iter().map(|runtime| Change { recorded: false, basis: None, ..change(&state, runtime.clone(), Action::Run, Value::Null) });
    let graph = Graph::new(resumed.into_iter().map(|order| Change { after: interrupted.clone(), ..order }).chain(recovering), [])?;
    let connections = operator.connections(&recorded);
    let suppliers = Suppliers {
        ingress: named.public_ingress(named.addressed_routes(&operator.document.apps).0.iter().map(|(_, route)| route)),
        dockers: &dockers,
        ..operator.suppliers(&connections, claim, &state)
    };
    let settling = execute(run, graph, BTreeMap::new(), claim, true, pending(), async |step| match step.change.address.segments() {
        [Segment::Machine(name), Segment::Runtime] if let Some((engine, docker)) = engines.get(name).zip(dockers.get(name)) => {
            let held = engine.interrupted.values().filter(|owner| waiting.contains(*owner) || !waiting.is_empty() && **owner == step.change.address);
            DeploymentError::all(held.map(|owner| refused(owner, "finish restoring its data before resuming an interrupted replacement")))?;
            docker.recover_replacements(&operator.project, |unit| engine.interrupted.contains_key(unit)).await?;
            Ok(Outputs::default())
        }
        _ => Box::pin(suppliers.perform(step, None)).await,
    });
    let (Execution { completed, failed, withheld }, ended) = settling.await;
    ended.map_or(Ok(()), Err)?;
    claim.require_current().await?;
    let unsent = withheld.into_keys().map(|address| {
        let refusal = refused(&address, "was recorded and never sent. Run `apply` to order it");
        (address, Err(refusal))
    });
    let failures = failed.into_iter().map(|(address, failure)| (address, Err(failure)));
    Ok(left.into_iter().chain(completed.into_keys().map(|address| (address, Ok(())))).chain(failures).chain(unsent).collect())
}

fn reason(failure: DeploymentError) -> String {
    let next = if failure.is_unfinished() { ". Run the command that ordered it again to continue" } else { "" };
    format!("{}{next}", Report::new(failure))
}

// --- [DECISION]

pub async fn decide(run: &Run, document: &Document, host: &Host, environment: &Name, request: Uuid, object: Option<&str>) -> Result<Decision, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let state = run.bounded(async || operator.state().await).await?;
    let open = state.records.iter().find(|(_, record)| record.open().is_some_and(|open| open.id == request));
    let (address, record) = open.ok_or_else(|| DeploymentError::Unsupported { target: environment.clone(), reason: format!("no open request has the ID {request}. `state inspect` lists them") })?;
    supplied(address, record)?;
    let scope = zirbana_state::Scope::write([claimed(address)]).reading([crate::state::environment()]);
    let settling = operator.claimed(run, scope, format!("state settle {environment} {request}"), async |claim| {
        let faulty = |fault| ChangeError { address: address.clone(), request: Some(request), fault };
        if let [Segment::App(_), Segment::Process(_)] = address.segments() {
            object.is_none().ok_or_else(|| refused(address, "is a task, which makes no object. Settle it as absent to run it again"))?;
            let current = claim.state();
            let sent = current.record(address).and_then(Record::open).filter(|held| held.id == request).ok_or_else(|| faulty(Fault::Stale))?;
            return task::run_again(claim, address, sent, Attempt::read(sent)?.as_ref(), Some(&document.apps)).await.map(|()| BTreeMap::new());
        }
        claim.record(address, |held| held.decide(request, object)).await?.map_err(faulty)?;
        settle(run, &operator, named, claim, &BTreeSet::from([address.clone()]), &BTreeMap::new()).await
    });
    let pending = settling.await?.into_values().find_map(Result::err).map(reason);
    Ok(Decision { environment: environment.clone(), address: address.clone(), request, object: object.map(str::to_owned), pending })
}

// --- [ADOPTION]

pub async fn adopt(run: &Run, document: &Document, host: &Host, environment: &Name, machine: &Name) -> Result<Adoption, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let machine = declared_machine(named, machine)?;
    let (name, address) = (machine.id.name(), Address::from(&machine.id));
    let is_direct = matches!(machine.capacity, Capacity::Ssh(_));
    (is_direct || machine.origin != Origin::Create).ok_or_else(|| servers::unsupported(machine, "adoption requires a machine declared with `adopt` or `existing`"))?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let scope = zirbana_state::Scope::write([&address]).reading([crate::state::environment()]);
    let adopting = operator.claimed(run, scope, format!("state adopt {environment} {name}"), async |claim| {
        let (connections, state) = (&operator.connections(named), &*claim.state());
        let supplier = provider(&machine.capacity);
        let (runtime, is_held) = (changes::machine_address(name, Some(Segment::Runtime)), is_direct || state.acquired(&address, &machine.origin, supplier)?.is_some());
        let order = Change {
            protected: changes::protected(document, Some(named)).contains(&address),
            outputs: object_outputs(),
            ..change(state, address.clone(), acquisition_action(&machine.origin), servers::work(machine)?)
        };
        let login = Change { recorded: false, basis: None, ..change(state, runtime.clone(), Action::Run, Value::Null) };
        let changes = if is_held { vec![login] } else { vec![order, Change { dependencies: [address.clone()].into(), inputs: [object_input(&address)].into(), ..login }] };
        let suppliers = operator.suppliers(connections, claim, state);
        let adopted = execute(run, Graph::new(changes, [])?, BTreeMap::new(), claim, false, pending(), async |step| match step.change.address.segments() {
            [Segment::Machine(_)] => Box::pin(suppliers.perform(step, None)).await,
            _ => {
                let identities = Identities::of(state, step);
                let opening = async { if is_direct { connections.open(machine, identities).await } else { servers::first_login(connections, machine, identities).await } };
                let ssh_host_key = connections.enrolled(machine, state, &step.bounded(Box::pin(opening)).await??).await?;
                let is_known = state.hosts.get(name) == Some(&ssh_host_key);
                if !is_known {
                    servers::record_host(claim, name, ssh_host_key.clone()).await?;
                }
                let allocation = identities.acquired(&address, &machine.origin, supplier)?.map(|held| held.identity.id);
                let adoption = Adoption { environment: environment.clone(), machine: machine.id.clone(), ssh_host_key, allocation, changed: !(is_held && is_known) };
                Ok(Outputs::default().with(ADOPTION, &adoption)?)
            }
        });
        let adoption = completed(adopted.await)?.remove(&runtime).and_then(|mut outputs| outputs.values.remove(ADOPTION));
        Ok(serde_path_to_error::deserialize(adoption.ok_or_else(|| refused(&runtime, "was not reached"))?)?)
    });
    adopting.await
}

fn declared_machine<'definition>(environment: &'definition Environment, name: &Name) -> Result<&'definition Machine, DeploymentError> {
    let declared = environment.machines.iter().find(|machine| machine.id.name() == name && machine.reach() != Reach::Priced);
    declared.ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no declared server or direct SSH host with this name", environment.id) })
}
