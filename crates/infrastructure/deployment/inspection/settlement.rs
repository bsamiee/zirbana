use core::fmt;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;

use futures::future::join_all;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_accounts::{Lookup, Refusal};
use zirbana_docker::{Docker, Label, Project};
use zirbana_provisioning::errors::{ChangeError, Fault, Pending, StepError};
use zirbana_provisioning::execution::{Execution, Step, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph, waiting};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Outcome, Record, Request, Waiting};
use zirbana_state::Scope;

use crate::DeploymentError;
use crate::application::runtime::Attempts;
use crate::application::task;
use crate::changes::execution::Executor;
use crate::changes::{change, machine_address};
use crate::continuity::{self, replacement};
use crate::definition::target;
use crate::errors::refused;
use crate::host::ownership::{Component, labelled};
use crate::host::{Host, Run};
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::network::ingress::dns;
use crate::operator::Operator;
use crate::releases::machines::replacements;
use crate::releases::steps::Steps;
use crate::state::release::Contents;
use crate::state::work::lifecycle::ChangeStage;
use crate::state::work::routes::Publication;
use crate::state::work::servers::ReplacementStage;
use crate::state::work::workloads::{Attempt, Process, TaskRun};
use crate::state::work::{Infrastructure, Resource, Staged, Work};
use crate::state::{Claim, Snapshot, claimed, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "RequestSettlement")]
pub enum Settlement {
    #[display("settled{}", object.as_ref().map_or_default(|object| format!(" with {object}")))]
    Settled { object: Option<String> },
    #[display("closed ({reason}){}", left.as_ref().map_or_default(|left| format!(". It left {left}, which `destroy` lists")))]
    Closed { reason: String, left: Option<String> },
    #[display("waiting since {since} ({reason})")]
    Waiting {
        #[schemars(with = "String")]
        since: Timestamp,
        reason: String,
    },
    #[display("open ({reason})")]
    Open { reason: String },
}

impl Settlement {
    pub(super) fn of(record: Option<&Record<Infrastructure>>, id: Uuid, failure: Option<&DeploymentError>) -> Self {
        let request = record.and_then(|record| record.requests().find(|request| request.id == id));
        let is_told = |waiting: &&Waiting| matches!(failure.and_then(|failure| failure.pending()), Some(Pending::Awaiting(told)) if *told == waiting.reason);
        match (request, failure) {
            (Some(Request { outcome: Some(Outcome { result: Ok(outputs), .. }), .. }), _) => Self::Settled { object: outputs.values.object().map(|object| object.identity.id.clone()) },
            (Some(rejected @ Request { outcome: Some(Outcome { result: Err(reason), .. }), .. }), _) =>
                Self::Closed { reason: reason.clone(), left: rejected.object().map(|object| object.identity.id.clone()) },
            (Some(Request { waiting, .. }), Some(_)) if let Some(Waiting { since, reason, .. }) = waiting.as_ref().filter(is_told) => Self::Waiting { since: *since, reason: reason.clone() },
            (Some(_), None) => Self::Closed { reason: "nothing of it is under way any more, and the next `apply` goes on with it".to_owned(), left: None },
            (None, None) => Self::Settled { object: None },
            (_, Some(failure)) => Self::unanswered(failure),
        }
    }

    pub(super) fn unanswered(failure: &DeploymentError) -> Self {
        let next = if failure.is_unfinished() { ". Run the command that ordered it again to continue" } else { "" };
        Self::Open { reason: format!("{}{next}", Report::new(failure)) }
    }

    #[must_use]
    pub const fn is_open(&self) -> bool { matches!(self, Self::Waiting { .. } | Self::Open { .. }) }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Decision {
    pub environment: Name,
    pub address: Address,
    pub request: Uuid,
    pub settlement: Settlement,
    pub risk: Option<String>,
}

impl fmt::Display for Decision {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { address, request, settlement, risk, .. } = self;
        writeln!(out, "Request {request} of {address} is {settlement}")?;
        risk.iter().try_for_each(|risk| writeln!(out, "{risk}"))
    }
}

pub(super) struct Engine {
    docker: Docker,
    pub(super) interrupted: BTreeMap<String, Address>,
}

impl Engine {
    pub(super) async fn observe(connections: &Connections<'_>, machine: &Machine, project: &Project, state: &Snapshot) -> Result<Self, DeploymentError> {
        let access = Box::pin(servers::observe(connections, machine, state)).await?;
        let docker = connections.operator.engine(&access.connected(machine.id.name())?)?;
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
    Successor,
    Zone,
    Archive,
    Task,
}

impl Recipient {
    fn of(address: &Address, record: &Record<Infrastructure>, open: &Request<Infrastructure>) -> Result<Self, DeploymentError> {
        let work = match &open.work {
            Work::None => record.current.as_ref().map_or(&Work::None, |current| &current.work),
            work => work,
        };
        let next = match work {
            Work::RestoredServer(_) if let Some(ReplacementStage::Moving(_)) = record.stage() => "has a restored server, to which apps still move. Run `apply` to finish it",
            Work::Machine(_)
            | Work::Retirement(_)
            | Work::HostedServer(_)
            | Work::RestoredServer(_)
            | Work::Disk(_)
            | Work::Attachment(_)
            | Work::Detachment(_)
            | Work::Snapshot(_)
            | Work::Image(_)
            | Work::Address(_)
            | Work::HostedFilesystem(_)
            | Work::MountTarget(_)
            | Work::Network(_)
            | Work::Zone(_)
            | Work::Tunnel(_) => return Ok(Self::Supplier),
            Work::Route(_) => return Ok(Self::Zone),
            Work::Archive(_) => return Ok(Self::Archive),
            Work::Process(_) => return Ok(Self::Task),
            Work::Release(_) => return Err(between_releases(address, open)),
            Work::Ingress(_) | Work::Routes(_) => "has routes that nothing confirmed. Run `apply` to finish them",
            Work::MachineChange(_) if let Some(ChangeStage::Ordering { .. }) = record.stage() => return Ok(Self::Successor),
            Work::MachineAddition(_) | Work::MachineLoss(_) | Work::MachineChange(_) => "is a change of the whole machine. `zirbana machine status` says what it waits for",
            Work::Takeover(_) => "is a failover on its way. `zirbana database status` says what it waits for",
            Work::Restoration(_) | Work::ServerRecovery(_) => "has an unfinished restore. Repeat its `backup restore`, apply its saved plan, or give it up with `--withdraw`",
            Work::Rotation(_) => "is an unfinished rotation. `rotate` shows what is left, and finishes it with `--apply`",
            Work::ZoneMove(_) => "moves to another provider. Each `apply` and the controller go on with it",
            Work::ArchiveServer(_) => "is a server for copies that a sanitized backup left unfinished. The next `backup create --sanitized` or `backup prune --apply` settles it",
            Work::CopiedServer(_) => "is a copy of a database server that a sanitized backup left. The next `backup create --sanitized`, `backup prune --apply` or `destroy` removes it",
            Work::Load(_) => "is an interrupted copy. The next `apply` empties what it had begun to write",
            _ if open.action == Action::Remove => "is an unfinished removal. Repeat the `destroy` or `apply` that began it",
            Work::None
            | Work::Artifacts(_)
            | Work::Container(_)
            | Work::Server(_)
            | Work::Disposal(_)
            | Work::Database(_)
            | Work::Share(_)
            | Work::Message(_)
            | Work::Endpoint(_)
            | Work::Login(_)
            | Work::Runtime(_)
            | Work::Daemon(_)
            | Work::Duty(_)
            | Work::Cluster(_)
            | Work::Filesystem(_)
            | Work::Volume(_)
            | Work::Export(_)
            | Work::Unexport(_)
            | Work::Mount(_)
            | Work::Unmount(_)
            | Work::Membership(_)
            | Work::Mesh(_)
            | Work::Account(_)
            | Work::Certificate(_)
            | Work::Copying(_)
            | Work::Parts(_)
            | Work::Effects(_) => "is unfinished. Run `apply` to finish it",
        };
        Err(refused(address, next))
    }

    async fn settle(self, steps: &Steps<'_>, step: &mut Step<'_, Infrastructure, DeploymentError>, object: Option<&str>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let Steps { connections: Connections { environment, operator, .. }, claim, dockers, .. } = steps;
        let address = &step.change.address;
        match self {
            Self::Supplier => {
                object.into_iter().for_each(|object| step.identify(object));
                Box::pin(steps.perform(step, None, object)).await?.ok_or_else(|| refused(address, "names nothing a supplier holds"))
            }
            Self::Successor => {
                object.into_iter().for_each(|object| step.identify(object));
                Box::pin(replacements::settle(steps.connections, steps.state, step, object)).await
            }
            Self::Zone => Box::pin(dns::confirm(operator.supplier_accounts().await?, step)).await,
            Self::Archive => {
                let archived = (&operator.document.backend, environment.id.name());
                let settled = Box::pin(continuity::settle(archived, operator.supplier_accounts().await?, claim, address, &step.request)).await?;
                settled.ok_or_else(|| refused(address, "stored no archive, so its request is closed. Run `backup create` to capture the database again"))
            }
            Self::Task => {
                let Some(Attempt::Started(run)) = step.receipt().and_then(Process::receipt).cloned() else { return Err(refused(address, "has not started. Run `apply` to continue it")) };
                match run.target.as_ref().and_then(ComputeTarget::try_as_cluster_ref).cloned() {
                    Some(cluster) => {
                        let namespace = steps.connections.namespace_on(&cluster, &claim.state(), Some(claim)).await?;
                        Box::pin(task::resume(Attempts::Cluster(&namespace), run, step)).await
                    }
                    None => {
                        let docker = run.machine().and_then(|machine| dockers.get(machine)).ok_or_else(|| refused(address, "ran on a machine that is unavailable"))?;
                        Box::pin(task::resume(Attempts::Machine(docker), run, step)).await
                    }
                }
            }
        }
    }

    async fn shows_nothing(self, operator: &Operator<'_>, (address, open): (&Address, &Request<Infrastructure>), failure: &DeploymentError) -> Result<bool, DeploymentError> {
        let is_missing = |leaf: &DeploymentError| match leaf {
            DeploymentError::Change(ChangeError { fault, .. }) => matches!(fault, Fault::Unresolved(_) | Fault::Unfinished(Pending::Unobserved)),
            DeploymentError::Provider(error) => matches!(error.refusal(), Some(Refusal::Absent | Refusal::Replaced | Refusal::Foreign)),
            _ => false,
        };
        Ok(match self {
            Self::Supplier | Self::Successor => failure.leaves(None).all(|(_, leaf)| is_missing(leaf)) || awaits_payment(operator, (address, open), failure).await?,
            Self::Task => matches!(failure, DeploymentError::Resource { .. }) || matches!(open.receipt.as_ref().and_then(Process::receipt), Some(Attempt::Started(TaskRun { exit: Some(_), .. }))),
            Self::Archive => true,
            Self::Zone => false,
        })
    }

    fn risk(self, failure: &DeploymentError) -> Option<String> {
        let (Self::Supplier | Self::Successor, Some(Pending::Awaiting(reason))) = (self, failure.pending()) else { return None };
        let warning = "A payment can settle hours later and bring a server that is billed and that no record names. Look at the account again before `apply` orders another";
        Some(format!("Its supplier had not finished it: {reason}. {warning}"))
    }

    async fn give_up(self, claim: &Claim, address: &Address, open: &Request<Infrastructure>, apps: &[App]) -> Result<(), DeploymentError> {
        match self {
            Self::Supplier | Self::Successor => {
                let abandoned = claim.record(address, |stored| stored.abandon(open.id, "an operator found that it made nothing".to_owned())).await?;
                abandoned.map_err(|fault| ChangeError { address: address.clone(), request: Some(open.id), fault }.into())
            }
            Self::Task => task::run_again(claim, address, open, open.receipt.as_ref().and_then(Process::receipt), Some(apps)).await,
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

async fn awaits_payment(operator: &Operator<'_>, (address, open): (&Address, &Request<Infrastructure>), failure: &DeploymentError) -> Result<bool, DeploymentError> {
    let is_told = matches!(failure.pending(), Some(Pending::Awaiting(reason)) if open.waiting.as_ref().is_some_and(|waiting| waiting.reason == *reason));
    let mut machines = operator.environment.into_iter().flat_map(|named| &named.machines);
    let capacity = match &open.work {
        Work::Machine(order) => Some(&order.capacity),
        Work::MachineChange(_) => machines.find(|machine| Address::from(&machine.id) == address.subject()).map(|machine| &machine.capacity),
        _ => None,
    };
    let (true, Some(capacity)) = (is_told, capacity) else { return Ok(false) };
    let account = operator.supplier_accounts().await?.compute(capacity, None).await?;
    let machines = account.machines();
    let marked = join_all(open.owners().map(|owner| machines.read(Lookup::Owner(owner)))).await;
    Ok(marked.into_iter().process_results(|mut marked| marked.all(|server| server.is_none()))?)
}

fn between_releases(address: &Address, open: &Request<Infrastructure>) -> DeploymentError {
    let stage = open.receipt.as_ref().map_or("planned", Staged::stage);
    refused(address, format!("is between two releases, at the stage `{stage}`. Repeat the `apply` or `rollback` that began it to finish it, or replace it with the definition as it is now by `apply`"))
}

pub(super) fn requests<'state>(state: &'state Snapshot, environment: &Environment, machine: Option<&Name>) -> Vec<(Address, &'state Record<Infrastructure>, &'state Request<Infrastructure>)> {
    let requests = state.all_records().filter_map(|(address, record)| Some((address, record, record.last().filter(|last| last.outputs().is_none())?)));
    let Some(machine) = machine else { return requests.collect() };
    let declared = state.declared.as_deref().unwrap_or(environment);
    let is_here = |place: &ComputeTarget| place.try_as_machine_ref().is_some_and(|id| id.name() == machine);
    let serves = |publication: &Publication| publication.backends().any(|(_, place)| is_here(place)) || publication.routes.served().any(|(carrier, _)| is_here(&carrier.place()));
    let starts = |record: &Record<Infrastructure>| {
        let stage = record.open().and_then(|open| Contents::receipt(open.receipt.as_ref()?));
        stage.is_some_and(|stage| stage.images.keys().any(is_here))
    };
    let holds = |address: &Address| {
        let asset = declared.assets().find(|asset| asset.address().contains(address))?;
        asset.machine().or_else(|| declared.assets().find(|source| Some(source.address()) == asset.dependency())?.machine())
    };
    let is_on = |address: &Address, record: &Record<Infrastructure>| match address.segments() {
        [Segment::Machine(name), ..] | [Segment::Operation, Segment::Machine(name), ..] => name == machine,
        [Segment::App(_), Segment::Release] | [Segment::Container(_), Segment::Ingress] => {
            let runs = |workload: &Address| state.copies().any(|(owner, on, _)| workload.contains(owner) && is_here(on));
            starts(record) || address.parent().is_some_and(|workload| state.publication(&workload).is_some_and(serves) || runs(&workload))
        }
        [Segment::App(_), Segment::Process(_)] => TaskRun::latest(record).is_some_and(|run| run.machine().is_some_and(|id| id.name() == machine)),
        [Segment::Operation, Segment::Route(_)] | [Segment::Zone(_), Segment::Tunnel] => state.entrances.is_empty() || state.entered().any(|(on, _)| on.name() == machine),
        [.., Segment::Backup] =>
            address.parent().is_some_and(|owner| state.services.home(&owner).is_some_and(|(instance, _)| state.writer(instance).is_ok_and(|server| server.machine.map(Id::name) == Some(machine)))),
        _ => holds(address).is_some_and(|id| id.name() == machine),
    };
    requests.filter(|(address, record, _)| is_on(address, record)).collect()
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
    let recovering = interrupted.iter().map(|runtime| Change { recorded: false, basis: None, ..change(&state, runtime.clone(), Action::Run, Work::None) });
    let unfinished = requests.keys().filter_map(|address| {
        let record = state.record(address)?;
        Some((address, record, record.open()?))
    });
    let (resumed, undecided): (Vec<_>, BTreeMap<_, _>) = unfinished.partition_map(|(address, record, request)| match Recipient::of(address, record, request) {
        Ok(recipient) => Either::Left(((address.clone(), recipient), Change { after: interrupted.clone(), ..request.resumed(address.clone()) })),
        Err(refusal) => Either::Right((address.clone(), Err(refusal))),
    });
    let (recipients, resumed): (BTreeMap<_, _>, Vec<_>) = resumed.into_iter().unzip();
    let graph = Graph::new(resumed.into_iter().chain(recovering), [])?;
    let recorded = state.declared.as_deref().unwrap_or(named);
    let added = named.machines.iter().filter(|machine| recorded.machines.iter().all(|known| known.id != machine.id));
    let environment = Environment { machines: recorded.machines.iter().chain(added).cloned().collect(), ..recorded.clone() };
    let connections = operator.connections(&environment);
    let dockers = engines.iter().map(|(machine, engine)| (machine.clone(), claim.fenced(engine.docker.clone()))).collect::<BTreeMap<_, _>>();
    let ingress = named.public_ingress(named.addressed_routes(&operator.document.apps).0.iter().map(|(_, route)| route));
    let steps = Steps { run, connections: &connections, claim, state: &state, ingress, dockers: &dockers, .. };
    let settling = Executor { run, claim, settles: true, .. }.execute(graph, async |step| {
        let address = &step.change.address;
        match (address.segments(), recipients.get(address)) {
            ([Segment::Machine(name), Segment::Runtime], _) if let Some((engine, docker)) = engines.get(name).zip(dockers.get(name)) =>
                engine.recover(operator, &state, docker, address).await.map(|()| Outputs::default()),
            (_, Some(recipient)) => Box::pin(recipient.settle(&steps, step, requests.get(address).copied().flatten())).await,
            (_, None) => Err(refused(address, "has no open request")),
        }
    });
    let Execution { completed, unfinished } = settling.await.uninterrupted()?;
    claim.require_current().await?;
    let settled = completed.into_keys().map(|address| (address, Ok(())));
    let open = unfinished.into_iter().map(|(address, unfinished)| match unfinished {
        Unfinished::Pending(failure) | Unfinished::Failed(failure) => (address, Err(failure)),
        Unfinished::Withheld(needs) => {
            let reason = refused(&address, waiting(&needs).to_string());
            (address, Err(reason))
        }
    });
    Ok(undecided.into_iter().chain(settled).chain(open).collect())
}

pub async fn decide(run: &Run, document: &Document, host: &Host, environment: &Name, request: Uuid, object: Option<&str>) -> Result<Decision, DeploymentError> {
    let named = target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let state = run.bounded(async || operator.state().await).await?;
    let open = state.all_records().find_map(|(address, record)| Some((address, record, record.open().filter(|open| open.id == request)?)));
    let open = open.ok_or_else(|| DeploymentError::Unsupported { target: environment.clone(), reason: format!("no open request has the ID {request}. `state inspect` lists them") })?;
    let (address, record, sent) = open;
    let (address, recipient) = (&address, Recipient::of(&address, record, sent)?);
    let refusal = match (recipient, object) {
        (Recipient::Task, Some(_)) => Some("is a task, which makes no object. Settle it as absent to run it again"),
        (Recipient::Archive, Some(_)) => Some("is an archive, which its store finds by this request. Run `state repair` to ask that store, or settle it as absent"),
        (Recipient::Zone, _) => Some("has DNS records that nothing confirmed. Run `apply` to finish them"),
        (Recipient::Supplier | Recipient::Successor, _) | (Recipient::Task | Recipient::Archive, None) => None,
    };
    refusal.map_or(Ok(()), |reason| Err(refused(address, reason)))?;
    let machine = TaskRun::latest(record).and_then(|run| run.machine().cloned()).filter(|machine| named.machines.iter().any(|declared| declared.id == *machine));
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
        let sent = || claim.state().record(address).and_then(Record::open).filter(|sent| sent.id == request).cloned();
        sent().ok_or_else(|| ChangeError { address: address.clone(), request: Some(request), fault: Fault::Stale })?;
        let settled = settle(run, &operator, named, claim, &BTreeMap::from([(address.clone(), object)]), &engines).await?.remove(address);
        let (failure, risk) = match (settled.and_then(Result::err), sent()) {
            (Some(failure), Some(open)) if object.is_none() && recipient.shows_nothing(&operator, (address, &open), &failure).await? => {
                recipient.give_up(claim, address, &open, &document.apps).await?;
                (None, recipient.risk(&failure))
            }
            (failure, _) => (failure, None),
        };
        Ok((Settlement::of(claim.state().record(address), request, failure.as_ref()), risk))
    });
    let (settlement, risk) = deciding.await?;
    Ok(Decision { environment: environment.clone(), address: address.clone(), request, settlement, risk })
}
