use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{StreamExt, stream};
use serde::Serialize;
use serde_json::Value;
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
use zirbana_provisioning::execution::{ChangeError, Execution, Outputs, Run as Execute};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::record::{Record, Request};

use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::application::task::Attempt;
use crate::apply::{is_unfinished, reported};
use crate::host::{Host, Run, released};
use crate::machines::connections::{Connections, enrolled};
use crate::machines::servers;
use crate::network::Topology;
use crate::operator::Operator;
use crate::release::Running;
use crate::state::{Claim, DeploymentIdentity, Snapshot, claimed, is_released};
use crate::storage::refused;
use crate::suppliers::{Suppliers, change};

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

impl fmt::Display for Adoption {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let action = if self.changed { "Adopted" } else { "Confirmed" };
        write!(out, "{action} {} in {}", self.machine, self.environment)?;
        self.allocation.iter().try_for_each(|id| write!(out, " ({id})"))?;
        writeln!(out)
    }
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
    pub unrecorded: BTreeSet<Name>,
    pub resources: BTreeMap<Address, Result<(), String>>,
}

impl RepairReport {
    #[must_use]
    pub fn partial(&self) -> bool { self.machine.is_none() && self.pending.is_some() || self.resources.values().any(Result::is_err) }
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

enum Engine {
    Unrecorded,
    Stopped,
    Running { docker: Docker, units: BTreeSet<String> },
}

#[derive(Default)]
struct Interrupted {
    requests: BTreeSet<Address>,
    engines: BTreeMap<Id<{ Kind::Machine }>, Docker>,
    units: BTreeMap<Address, BTreeSet<String>>,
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
    let (state, reached) = run
        .bounded(async || {
            let (state, connections) = (operator.state().await?, operator.connections(named));
            let reached = stream::iter(targets).map(async |machine| (&machine.id, reached(&connections, machine, &operator.project, &state).await)).buffer_unordered(run.parallel.get());
            let reached = reached.collect::<BTreeMap<_, _>>().await;
            Ok::<_, DeploymentError>((state, reached))
        })
        .await?;
    let requests = state.records.iter().filter(|(address, record)| record.open().is_some() && selected.is_none_or(|name| concerns(&state, named, address, record, name)));
    let mut interrupted = Interrupted { requests: requests.map(|(address, _)| address.clone()).collect(), ..Interrupted::default() };
    let (mut unrecorded, mut touched, mut resources) = (BTreeSet::new(), interrupted.requests.iter().map(claimed).collect::<BTreeSet<_>>(), BTreeMap::new());
    for (machine, found) in reached {
        let runtime = Address::from(machine).child(Segment::Runtime);
        match DeploymentError::contained(found)? {
            Ok(Engine::Running { docker, units }) => {
                touched.extend(units.iter().flat_map(|unit| holders(&state, &operator.project, machine, unit)));
                interrupted.engines.insert(machine.clone(), docker);
                interrupted.units.insert(runtime, units);
            }
            Ok(Engine::Stopped) => drop(resources.insert(runtime, Ok(()))),
            Ok(Engine::Unrecorded) => drop(unrecorded.insert(machine.name().clone())),
            Err(error) => drop(resources.insert(runtime, Err(Report::new(error).to_string()))),
        }
    }
    let claim = operator.claim(run, zirbana_state::Scope::write(touched).reading([crate::state::environment()]), format_args!("state repair {environment}")).await?;
    let settled = settle(run, &operator, named, &claim, &interrupted).await;
    let pending = claim.state().pending().cloned();
    resources.extend(released(claim, settled).await?);
    Ok(RepairReport { environment: environment.clone(), machine: selected.cloned(), pending, unrecorded, resources })
}

async fn reached(connections: &Connections<'_>, machine: &Machine, project: &Project, state: &Snapshot) -> Result<Engine, DeploymentError> {
    if !state.hosts.contains_key(machine.id.name()) && state.held(&(&machine.id).into())?.is_none() {
        return Ok(Engine::Unrecorded);
    }
    let observed = Box::pin(servers::observe(connections, machine, state)).await?;
    let is_stopped = observed.instance.as_ref().is_some_and(|instance| instance.observed.power == PowerState::Stopped);
    let connection = match observed.connection {
        Ok(Some(connection)) => connection,
        _ if is_stopped => return Ok(Engine::Stopped),
        Ok(None) => return Err(servers::unsupported(machine, "awaiting native allocation evidence")),
        Err(error) => return Err(error),
    };
    let docker = Docker::connect(zirbana_docker::Host::from(&connection))?;
    let units = docker.replacements(project).await?;
    Ok(Engine::Running { docker, units })
}

fn concerns(state: &Snapshot, named: &Environment, address: &Address, record: &Record<Address>, name: &Name) -> bool {
    let recorded = state.declared.as_deref().unwrap_or(named);
    let is_used = || recorded.assets().any(|asset| asset.address().contains(address) && [asset.machine(), asset.attachment()].into_iter().flatten().any(|machine| machine.name() == name));
    let runs = |request: &Request<Address>| Running::read(request).ok().flatten().is_some_and(|running| running.on(name).next().is_some());
    match address.segments() {
        [Segment::Machine(machine), ..] => machine == name,
        [Segment::App(_), Segment::Release] => record.standing.iter().chain(record.open()).any(runs),
        [Segment::App(_) | Segment::Container(_), ..] => Attempt::latest(record).and_then(|attempt| attempt.machine).is_some_and(|machine| machine.name() == name),
        _ => is_used(),
    }
}

fn holders(state: &Snapshot, project: &Project, machine: &Id<{ Kind::Machine }>, unit: &str) -> Vec<Address> {
    let name = |text: &str| Name::try_new(text).ok();
    let held = unit.strip_prefix(&project.container_name("")).unwrap_or(unit);
    let known = match held.split('.').collect::<Vec<_>>().as_slice() {
        ["app", app, ..] => name(app).map(|app| Segment::App(app).into()),
        [held] => {
            let instance =
                [Some(*held), held.strip_suffix(POOLER).and_then(|held| held.strip_suffix('-'))].into_iter().flatten().filter_map(name).find(|held| state.services.instances.contains_key(held));
            instance.map(|instance| claimed(&state.services.address(&instance))).or_else(|| name(held).map(|held| Segment::Container(held).into()))
        }
        _ => None,
    };
    vec![known.unwrap_or_else(|| Address::from(machine).child(Segment::Ingress))]
}

async fn settle(run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim, interrupted: &Interrupted) -> Result<BTreeMap<Address, Result<(), String>>, DeploymentError> {
    let (state, Interrupted { requests, engines, units }) = (claim.state(), interrupted);
    let recorded = state.declared.as_deref().unwrap_or(named);
    let open = requests.iter().filter_map(|address| Some((address, state.record(address)?.open()?))).collect::<BTreeMap<_, _>>();
    let resumed =
        open.iter().filter(|(address, _)| !is_released(address)).map(|(address, request)| Change { within: None, after: units.keys().cloned().collect(), ..request.resumed((*address).clone()) });
    let recovered = units.keys().map(|runtime| Change { recorded: false, basis: None, ..change(&state, runtime.clone(), Action::Run, Value::Null) });
    let graph = Graph::new(resumed.chain(recovered), []).map_err(|invalid| DeploymentError::Reported(invalid.to_string()))?;
    let suppliers = Suppliers {
        topology: Topology { backend: &operator.document.backend, environment: recorded, accounts: &operator.accounts },
        connections: &operator.connections(recorded),
        project: &operator.project,
        ingress: recorded.ingress.as_ref(),
        claim,
        dockers: engines,
    };
    let stop = CancellationToken::new();
    let settling = Execute { limit: run.parallel, stop: stop.clone(), records: claim.into(), events: Some(&|address, event| reported(address, &event)), settles: true, .. };
    let mut applying = Box::pin(graph.execute(&settling, async |step, _| match (units.get(&step.change.address), step.change.address.segments()) {
        (Some(units), [Segment::Machine(name), ..]) => {
            let docker = engines.iter().find(|(machine, _)| machine.name() == name).map(|(_, docker)| docker).ok_or_else(|| refused(&step.change.address, "was not reached"))?;
            docker.recover_replacements(&operator.project, |unit| units.contains(unit)).await?;
            Ok(Outputs::default())
        }
        _ => Box::pin(suppliers.perform(step, None)).await,
    }));
    let Execution { completed, mut failed, .. } = tokio::select! {
        settled = &mut applying => settled,
        _ = run.interrupted() => {
            stop.cancel();
            applying.await
        }
    };
    for address in open.iter().filter(|(address, request)| request.action == Action::Remove && completed.contains_key(**address)).map(|(address, _)| *address) {
        suppliers.forget(address).await?;
    }
    let mut outcome = |address: &Address| match failed.remove(address) {
        None if completed.contains_key(address) => Ok(()),
        None if is_released(address) => Err("its containers and routes are between two releases. Run `apply` to continue it".to_owned()),
        None => Err("the request is recorded and was never sent. Resume the deployment to submit it".to_owned()),
        Some(failure) if is_unfinished(&failure) => {
            let request = open.get(address).map_or_default(|request| request.id.to_string());
            Err(format!("its supplier shows no finished result for request {request}. Run `apply` to continue it"))
        }
        Some(failure) => Err(Report::new(failure).to_string()),
    };
    Ok(units.keys().chain(open.keys().copied()).map(|address| (address.clone(), outcome(address))).collect())
}

// --- [DECISION]

pub async fn decide(run: &Run, document: &Document, host: &Host, environment: &Name, request: Uuid, object: Option<&str>) -> Result<Decision, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Repair).await?;
    let state = run.bounded(async || operator.state().await).await?;
    let open = state.records.iter().find(|(_, record)| record.open().is_some_and(|open| open.id == request)).map(|(address, _)| address.clone());
    let address = open.ok_or_else(|| DeploymentError::Unsupported { target: environment.clone(), reason: format!("no open request has the ID {request}. `state inspect` lists them") })?;
    (!is_released(&address)).ok_or_else(|| refused(&address, "is between two releases. Run `apply` to continue it"))?;
    let scope = zirbana_state::Scope::write([claimed(&address)]).reading([crate::state::environment()]);
    let claim = operator.claim(run, scope, format_args!("state settle {environment} {request}")).await?;
    let settled = async {
        let decided = claim.record(&address, |record| record.decide(request, object)).await?;
        decided.map_err(|fault| ChangeError { address: address.clone(), request: Some(request), fault })?;
        settle(run, &operator, named, &claim, &Interrupted { requests: BTreeSet::from([address.clone()]), ..Interrupted::default() }).await
    };
    let settled = settled.await;
    let pending = released(claim, settled).await?.into_values().find_map(Result::err);
    Ok(Decision { environment: environment.clone(), address, request, object: object.map(str::to_owned), pending })
}

// --- [ADOPTION]

pub async fn adopt(run: &Run, document: &Document, host: &Host, environment: &Name, machine: &Name) -> Result<Adoption, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let machine = declared_machine(named, machine)?;
    let (name, address) = (machine.id.name(), Address::from(&machine.id));
    let is_direct = matches!(machine.capacity, Capacity::Ssh(_));
    (is_direct || machine.origin != Origin::Create).ok_or_else(|| servers::unsupported(machine, "adoption requires a machine declared with `adopt`"))?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Access).await?;
    let scope = zirbana_state::Scope::write([&address]).reading([crate::state::environment()]);
    let claim = operator.claim(run, scope, format_args!("state adopt {environment} {name}")).await?;
    let adopted = async {
        let (connections, state) = (&operator.connections(named), claim.state());
        let is_held = is_direct || state.held(&address)?.is_some();
        if !is_direct {
            let suppliers = Suppliers {
                topology: Topology { backend: &document.backend, environment: named, accounts: &operator.accounts },
                connections,
                project: &operator.project,
                ingress: None,
                claim: &claim,
                dockers: &BTreeMap::new(),
            };
            suppliers.settle(change(&state, address.clone(), if is_held { Action::Update } else { Action::Adopt }, servers::work(machine)?)).await?;
        }
        let current = claim.state();
        let connection = run.bounded(async || if is_direct { connections.client(machine, &current).await } else { servers::first_login(connections, machine, &current).await }).await?;
        let ssh_host_key = enrolled(machine, &current, &connection)?;
        if state.hosts.get(name) != Some(&ssh_host_key) {
            servers::record_host(&claim, name, ssh_host_key.clone()).await?;
        }
        let allocation = claim.state().held(&address)?.map(|held| held.identity.id);
        Ok(Adoption { environment: environment.clone(), machine: machine.id.clone(), ssh_host_key, allocation, changed: !(is_held && state.hosts.contains_key(name)) })
    };
    let adopted = Box::pin(adopted).await;
    released(claim, adopted).await
}

fn declared_machine<'definition>(environment: &'definition Environment, name: &Name) -> Result<&'definition Machine, DeploymentError> {
    let declared = environment.machines.iter().find(|machine| machine.id.name() == name && machine.uses_ssh());
    declared.ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no declared server or direct SSH host with this name", environment.id) })
}
