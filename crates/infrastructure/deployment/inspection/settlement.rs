use core::fmt;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_docker::{Label, ProjectClient};
use zirbana_provisioning::errors::{ChangeError, Fault, StepError};
use zirbana_provisioning::execution::{Execution, Finding, Step, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph, waiting};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request, State, Waiting};
use zirbana_state::Scope;

use crate::application::{Attempts, task};
use crate::changes::execution::Executor;
use crate::errors::refused;
use crate::host::each;
use crate::host::ownership::{Component, labelled};
use crate::operator::{Claimed, Operator};
use crate::state::release::Contents;
use crate::state::work::lifecycle::MachineStage;
use crate::state::work::routes::Publication;
use crate::state::work::servers::ReplacementStage;
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::{Attempt, TaskRun};
use crate::state::work::{Infrastructure, Receipt, Work};
use crate::state::{DeploymentIdentity, Snapshot, claimed, environment_address};
use crate::suppliers::Suppliers;
use crate::{Cause, DeploymentError, FailureClass, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "RequestSettlement")]
pub enum Settlement {
    #[display("settled{}", object.as_ref().map_or_default(|object| format!(" with {object}")))]
    Settled { object: Option<String> },
    #[display("closed ({reason}){}{}", left.as_ref().map_or_default(|left| format!(". It left {left}, which `destroy` lists")), risk.as_ref().map_or_default(|risk| format!(". {risk}")))]
    Closed { reason: String, left: Option<String>, risk: Option<String> },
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
    fn of(request: Option<&Request<Infrastructure>>, failure: Option<&DeploymentError>) -> Self {
        let rejection = failure.and_then(|failure| if let Fault::Rejected { waiting, .. } = &failure.find::<ChangeError<Address>>()?.fault { Some(waiting.as_ref()) } else { None });
        match (request, failure) {
            (Some(Request { state: State::Completed { outputs, .. }, .. }), _) => Self::Settled { object: outputs.values.object().map(|object| object.identity.id.clone()) },
            (Some(request), _) if request.rejection().is_some() || rejection.is_some() || failure.is_none() => {
                let unpaid = |Waiting { reason, .. }: &Waiting| {
                    let next = "A payment can settle hours later and bring a server that is billed and that no record names. Look at the account again before `apply` orders another";
                    format!("Its supplier had not finished it: {reason}. {next}")
                };
                let (reason, left) = match request.rejection() {
                    Some(reason) => (reason.to_owned(), request.object().map(|object| object.identity.id.clone())),
                    None => ("nothing of it is under way any more, and the next `apply` goes on with it".to_owned(), None),
                };
                Self::Closed { reason, left, risk: rejection.flatten().map(unpaid) }
            }
            (Some(open), Some(failure))
                if failure.awaited().is_some()
                    && let Some(Waiting { since, reason, .. }) = open.waiting() =>
                Self::Waiting { since, reason },
            (_, Some(failure)) => {
                let next = if failure.is_unfinished() { ". Run the command that ordered it again to continue" } else { "" };
                Self::Open { reason: format!("{failure}{next}") }
            }
            (_, None) => Self::Settled { object: None },
        }
    }

    pub const fn is_open(&self) -> bool { matches!(self, Self::Waiting { .. } | Self::Open { .. }) }
}

// --- [REPORTS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requests {
    All,
    Machine(Id<{ Kind::Machine }>),
    One { request: Uuid, decision: Decision },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Decision {
    Id(String),
    Absent,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Recovery {
    pub environment: Name,
    pub machine: Option<Name> = None,
    pub pending: Option<DeploymentIdentity> = None,
    pub unrecorded: BTreeSet<Name> = BTreeSet::new(),
    pub resources: BTreeMap<Address, Settlement>,
}

impl Recovery {
    pub(crate) fn into_failures(self) -> Option<DeploymentError> { self.is_partial().then_some(DeploymentError::unresolved("state recovery operations")) }

    pub fn is_partial(&self) -> bool { self.machine.is_none() && self.pending.is_some() || self.resources.values().any(Settlement::is_open) }
}

impl fmt::Display for Recovery {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Recovery of {}", self.environment)?;
        self.pending.iter().try_for_each(|release| {
            let command = release.restores.map_or("apply", |_| "rollback");
            writeln!(out, "Release {} is pending. Run `{command}` to finish it", release.revision)
        })?;
        self.unrecorded.iter().try_for_each(|machine| writeln!(out, "{machine} has no recorded identity"))?;
        self.resources.iter().try_for_each(|(address, settlement)| writeln!(out, "{address} is {settlement}"))
    }
}

// --- [ENGINES]

struct Engine {
    docker: ProjectClient,
    interrupted: BTreeMap<String, Address>,
}

impl Engine {
    async fn observe(operator: &Operator<'_>, machine: &Machine, state: &Snapshot) -> Result<Self, DeploymentError> {
        let access = Box::pin(operator.access(machine, state)).await?;
        let docker = operator.engine(&access.connected(machine.id.name())?)?;
        let replacements = docker.replacements().await?;
        let containers = if replacements.is_empty() { Vec::new() } else { docker.summaries().await? };
        let owners = containers.iter().filter_map(|container| owner(state, &machine.id, container.labels.as_ref())).collect::<BTreeMap<_, _>>();
        let unknown = Address::from(StepKind::Runtime(machine.id.name()));
        let interrupted = replacements.into_iter().map(|name| {
            let owner = owners.get(&name).unwrap_or(&unknown).clone();
            (name, owner)
        });
        Ok(Self { docker, interrupted: interrupted.collect() })
    }

    async fn recover(&self, claimed: &Claimed<'_>, state: &Snapshot, runtime: &Address) -> Result<(), DeploymentError> {
        let waiting = claimed.waiting_writers(state)?;
        let blocked = self.interrupted.values().filter(|owner| waiting.contains(*owner) || !waiting.is_empty() && *owner == runtime);
        DeploymentError::all(blocked.map(|owner| refused(owner, "finish restoring its data before resuming an interrupted replacement")))?;
        Ok(claimed.claim.fenced(self.docker.clone()).recover(|name| self.interrupted.contains_key(name)).await?)
    }
}

// --- [RECIPIENTS]

#[derive(Clone, Copy)]
enum Recipient {
    Supplier,
    Successor,
    Zone,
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
            Work::Route(_) => return Ok(Self::Zone),
            Work::Process(_) => return Ok(Self::Task),
            Work::Release(_) => {
                let stage = open.receipt.as_ref().map_or("planned", Receipt::stage);
                let next = "Repeat the `apply` or `rollback` that began it to finish it, or replace it with the definition as it is now by `apply`";
                return Err(refused(address, format!("is between two releases, at the stage `{stage}`. {next}")));
            }
            Work::Ingress(_) | Work::Routes(_) => "has routes that nothing confirmed. Run `apply` to finish them",
            Work::MachineOperation(_) if record.stage() == Some(MachineStage::Ordering) => return Ok(Self::Successor),
            Work::MachineOperation(_) => "is a change of the whole machine. `zirbana machine status` says what it waits for",
            Work::Takeover(_) => "is a failover on its way. `zirbana database status` says what it waits for",
            Work::Restoration(_) => "has an unfinished restore. Repeat its `backup restore`, apply its saved plan, or give it up with `--withdraw`",
            Work::Rotation(_) => "is an unfinished rotation. `rotate` shows what is left, and finishes it with `--apply`",
            Work::ZoneMove(_) => "moves to another provider. Each `apply` and the controller go on with it",
            Work::ArchiveServer(_) => "is a server for copies that a sanitized backup left unfinished. The next `backup create --sanitized` or `backup prune --apply` settles it",
            Work::ServerCopy(_) => "is a copy of a database server that a sanitized backup left. The next `backup create --sanitized`, `backup prune --apply` or `destroy` removes it",
            Work::Load(_) => "is an interrupted copy. The next `apply` empties what it had begun to write",
            work if work.is_supplied() || matches!(work, Work::Retirement(_) | Work::Attachment(_) | Work::Detachment(_)) => return Ok(Self::Supplier),
            _ if open.action == Action::Remove => "is an unfinished removal. Repeat the `destroy` or `apply` that began it",
            _ => "is unfinished. Run `apply` to finish it",
        };
        Err(refused(address, next))
    }

    fn finding(self, decision: Decision) -> Result<Finding, &'static str> {
        match (self, decision) {
            (Self::Task, Decision::Id(_)) => Err("is a task, which makes no object. Settle it as absent to run it again"),
            (Self::Zone, _) => Err("has DNS records that nothing confirmed. Run `apply` to finish them"),
            (Self::Supplier | Self::Successor, Decision::Id(object)) => Ok(Finding::Object(object)),
            (Self::Supplier | Self::Successor | Self::Task, Decision::Absent) => Ok(Finding::Nothing("an operator found that it made nothing".to_owned())),
        }
    }

    async fn settle(self, suppliers: &Suppliers<'_>, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let Suppliers { claimed, state, .. } = suppliers;
        let address = &step.change.address;
        match self {
            Self::Supplier => Box::pin(suppliers.perform(step, None)).await,
            Self::Successor => Box::pin(claimed.settle_successor(state, step)).await,
            Self::Zone => Box::pin(claimed.confirm_records(step)).await,
            Self::Task => match (Box::pin(follow(suppliers, step)).await, step.finding()) {
                (Err(failure), Some(Finding::Nothing(reason))) if is_over(&failure, address, &step.request) => {
                    claimed.claim.run_again(address, &step.request, Some(&claimed.document.apps)).await?;
                    Err(step.refused(Fault::Rejected { reason: reason.clone(), waiting: None }).into())
                }
                (followed, _) => followed,
            },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

fn owner(state: &Snapshot, machine: &Id<{ Kind::Machine }>, labels: Option<&HashMap<String, String>>) -> Option<(String, Address)> {
    let owner = match Component::read(labels)? {
        Component::Process { process, .. } => Address::from(&process.app),
        Component::Container(id) => Address::from(&id),
        Component::Service { instance, .. } => state.services.address(&instance),
        Component::Ingress | Component::Tunnel(_) => StepKind::Proxy(machine.name()).into(),
    };
    Some((labelled(labels, Label::Name)?.to_owned(), owner))
}

fn requests_on<'state>(state: &'state Snapshot, environment: &Environment, machine: Option<&Name>) -> Vec<(Address, &'state Request<Infrastructure>)> {
    let requests = state.all_records().filter_map(|(address, record)| Some((address, record, record.last().filter(|last| last.outputs().is_none())?)));
    let Some(machine) = machine else { return requests.map(|(address, _, request)| (address, request)).collect() };
    let declared = state.declared.as_deref().unwrap_or(environment);
    let is_here = |place: &ComputeTarget| place.try_as_machine_ref().is_some_and(|id| id.name() == machine);
    let serves = |publication: &Publication| publication.backends().any(|(_, place)| is_here(place)) || publication.routes.serving.keys().any(|carrier| is_here(&carrier.place()));
    let starts = |record: &Record<Infrastructure>| {
        let stage = record.open().and_then(|open| open.receipt_of::<Contents>());
        stage.is_some_and(|stage| stage.running.images.keys().any(is_here))
    };
    let holds = |address: &Address| {
        let asset = declared.asset(&address.owner())?;
        asset.machine().or_else(|| declared.asset(&asset.dependency()?)?.machine())
    };
    let works_there = |record: &Record<Infrastructure>| record.requests().any(|request| request.work.machines().any(|on| on.name() == machine));
    let is_on = |address: &Address, record: &Record<Infrastructure>| match address.segments() {
        [Segment::Machine(name), ..] | [Segment::Operation, Segment::Machine(name), ..] => name == machine,
        [Segment::App(_), Segment::Release] | [Segment::Container(_), Segment::Ingress] => {
            let runs = |workload: &Address| state.copies().any(|(owner, _, member)| workload.contains(owner) && is_here(&member.on));
            starts(record) || address.parent().is_some_and(|workload| state.publication(&workload).is_some_and(serves) || runs(&workload))
        }
        [Segment::App(_), Segment::Process(_)] => TaskRun::latest(record).is_some_and(|run| run.machine().is_some_and(|id| id.name() == machine)),
        [Segment::Operation, Segment::Route(_)] | [Segment::Zone(_), Segment::Tunnel] => state.entrances.is_empty() || state.entered().any(|(on, _)| on.name() == machine),
        _ => holds(address).is_some_and(|id| id.name() == machine),
    };
    requests.filter(|(address, record, _)| works_there(record) || is_on(address, record)).map(|(address, _, request)| (address, request)).collect()
}

// --- [TASKS]

async fn follow(Suppliers { claimed, dockers, .. }: &Suppliers<'_>, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let address = &step.change.address;
    let Some(Attempt::Started(run)) = Attempt::of(&step.request).cloned() else { return Err(refused(address, "has not started. Run `apply` to continue it")) };
    let cluster = run.target.as_ref().and_then(ComputeTarget::try_as_cluster_ref);
    let namespace = OptionFuture::from(cluster.map(|cluster| claimed.namespace(cluster))).await.transpose()?;
    let attempts: &dyn Attempts = match (&namespace, run.machine().and_then(|machine| dockers.get(machine.name()))) {
        (Some(namespace), _) => namespace,
        (None, Some(docker)) => &docker.docker,
        (None, None) => return Err(refused(address, "ran on a machine that is unavailable")),
    };
    task::resume(attempts, run, step).await
}

fn is_over(failure: &DeploymentError, task: &Address, request: &Request<Infrastructure>) -> bool {
    let is_refused = |cause: &Cause| cause.class() == FailureClass::Refused && cause.part().as_ref() == Some(task) && cause.exact::<ChangeError<Address>>().is_none();
    failure.causes().all(is_refused) || matches!(Attempt::of(request), Some(Attempt::Started(TaskRun { exit: Some(_), .. })))
}

// --- [SETTLEMENT]

impl Claimed<'_> {
    async fn settle_requests(&self, open: &BTreeMap<Address, Uuid>, finding: Finding, engines: &BTreeMap<Id<{ Kind::Machine }>, Engine>) -> Result<BTreeMap<Address, Settlement>, DeploymentError> {
        let state = self.state();
        let interrupted = engines.iter().filter(|(_, engine)| !engine.interrupted.is_empty()).map(|(machine, engine)| (Address::from(StepKind::Runtime(machine.name())), engine));
        let interrupted = interrupted.collect::<BTreeMap<_, _>>();
        let recovering = interrupted.keys().map(|runtime| Change { recorded: false, basis: None, ..state.change(runtime.clone(), Action::Run, Work::None) });
        let resumed = open.iter().filter(|(address, _)| !interrupted.contains_key(*address)).filter_map(|(address, id)| {
            let request = state.open(address).filter(|request| request.id == *id)?;
            Some(Change { after: interrupted.keys().cloned().collect(), ..request.resumed(address.clone()) })
        });
        let graph = Graph::new(resumed.chain(recovering), [])?;
        let recorded = state.declared.as_deref().unwrap_or(self.environment);
        let machines = recorded.machines.iter().chain(&self.environment.machines).unique_by(|machine| &machine.id).cloned().collect();
        let environment = Environment { machines, ..recorded.clone() };
        let operator = self.with_environment(&environment);
        let dockers = engines.iter().map(|(machine, engine)| (machine.name().clone(), self.claim.fenced(engine.docker.clone()))).collect::<BTreeMap<_, _>>();
        let suppliers = Suppliers { claimed: Claimed::new(&operator, self.claim), state: &state, dockers: &dockers, .. };
        let settling = Executor { claimed: self.context(), settles: Some(finding), .. }.execute(graph, async |step| {
            let address = &step.change.address;
            match interrupted.get(address) {
                Some(engine) => engine.recover(self, &state, address).await.map(|()| Outputs::default()),
                None => {
                    let record = state.record(address).ok_or_else(|| refused(address, "has no open request"))?;
                    Box::pin(Recipient::of(address, record, &step.request)?.settle(&suppliers, step)).await
                }
            }
        });
        let Execution { completed, unfinished } = settling.await.uninterrupted()?;
        self.claim.require_current().await?;
        let state = self.state();
        let judged = |address: Address, failure: Option<&DeploymentError>| {
            let request = open.get(&address).and_then(|id| state.record(&address)?.requests().find(|request| request.id == *id));
            let settlement = Settlement::of(request, failure);
            (address, settlement)
        };
        let left = unfinished.into_iter().map(|(address, unfinished)| match unfinished {
            Unfinished::Failed(failure) => judged(address, Some(&failure)),
            Unfinished::Withheld(needs) => {
                let failure = refused(&address, waiting(&needs));
                judged(address, Some(&failure))
            }
        });
        Ok(completed.into_keys().map(|address| judged(address, None)).chain(left).collect())
    }
}

impl Operator<'_> {
    pub async fn settle(&self, requests: Requests) -> Result<Recovery, DeploymentError> {
        let state = &self.state().await?;
        let selected = match &requests {
            Requests::All => None,
            Requests::Machine(machine) => Some(machine),
            Requests::One { request, decision } => return self.settle_one(state, *request, decision.clone()).await,
        };
        let machines = match selected {
            Some(id) if self.environment.retire_machines.iter().any(|retired| retired.machine == *id) => Vec::new(),
            Some(id) => vec![self.require(id)?],
            None => self.environment.hosts().collect(),
        };
        let is_recorded = |machine: &&Machine| state.hosts.contains_key(&machine.id) || state.record(&(&machine.id).into()).is_some_and(|record| record.current.is_some());
        let (recorded, unrecorded): (Vec<_>, Vec<_>) = machines.into_iter().partition(is_recorded);
        let observing = self.run.bounded(async || Ok::<_, DeploymentError>(each(recorded, self.run.parallel, async |machine| (&machine.id, Engine::observe(self, machine, state).await)).await));
        let runtime = |machine: &Id<{ Kind::Machine }>| Address::from(StepKind::Runtime(machine.name()));
        let (engines, unreached): (BTreeMap<_, _>, Vec<_>) = observing.await?.into_iter().partition_map(|(machine, engine)| match engine {
            Ok(engine) => Either::Left((machine.clone(), engine)),
            Err(failure) => Either::Right((runtime(machine), Settlement::of(None, Some(&failure)))),
        });
        let (open, rejected): (BTreeMap<_, _>, Vec<_>) = requests_on(state, self.environment, selected.map(Id::name))
            .into_iter()
            .partition_map(|(address, request)| if request.is_open() { Either::Left((address, request.id)) } else { Either::Right((address, Settlement::of(Some(request), None))) });
        let settled = self.settle_with(&open, Finding::Unknown, &engines, format!("state repair {}", self.name())).await?;
        let idle = engines.iter().filter(|(_, engine)| engine.interrupted.is_empty()).map(|(machine, _)| (runtime(machine), Settlement::of(None, None)));
        Ok(Recovery {
            environment: self.name().clone(),
            machine: selected.map(|id| id.name().clone()),
            pending: state.releases.pending().cloned(),
            unrecorded: unrecorded.into_iter().map(|machine| machine.id.name().clone()).collect(),
            resources: chain!(idle, rejected, settled, unreached).collect(),
        })
    }

    async fn settle_one(&self, state: &Snapshot, request: Uuid, decision: Decision) -> Result<Recovery, DeploymentError> {
        let sent = state.all_records().find_map(|(address, record)| Some((address, record, record.open().filter(|open| open.id == request)?)));
        let unknown = || DeploymentError::refused(self.name(), format!("no open request has the ID {request}. `state inspect` lists them"));
        let (address, record, open) = sent.ok_or_else(unknown)?;
        let finding = Recipient::of(&address, record, open)?.finding(decision).map_err(|reason| refused(&address, reason))?;
        let machine = TaskRun::latest(record).and_then(|run| self.find::<Machine>(run.machine()?));
        let connecting = machine.map(async |machine| {
            let connected = self.run.bounded(async || self.docker(machine, state).await).await;
            let docker = connected.map_err(during(format_args!("ask {} whether {address} still runs", machine.id)))?;
            Ok::<_, DeploymentError>((machine.id.clone(), Engine { docker, interrupted: BTreeMap::new() }))
        });
        let engines = OptionFuture::from(connecting).await.transpose()?.into_iter().collect();
        let resources = self.settle_with(&BTreeMap::from([(address.clone(), request)]), finding, &engines, format!("state settle {} {request}", self.name())).await?;
        (!resources.is_empty()).ok_or_else(|| ChangeError { address, request: Some(request), fault: Fault::Stale })?;
        Ok(Recovery { environment: self.name().clone(), resources, .. })
    }

    async fn settle_with(
        &self,
        open: &BTreeMap<Address, Uuid>,
        finding: Finding,
        engines: &BTreeMap<Id<{ Kind::Machine }>, Engine>,
        command: String,
    ) -> Result<BTreeMap<Address, Settlement>, DeploymentError> {
        let interrupted = engines.values().flat_map(|engine| engine.interrupted.values().cloned());
        let touched = open.keys().map(claimed).chain(interrupted).collect::<BTreeSet<_>>();
        if touched.is_empty() {
            return Ok(BTreeMap::new());
        }
        let scope = Scope::write(&touched).reading([environment_address(), Segment::Backup.into()]);
        self.claimed(scope, command, async |claimed| claimed.settle_requests(open, finding, engines).await).await
    }
}
