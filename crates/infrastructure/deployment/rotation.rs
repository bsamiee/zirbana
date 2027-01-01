use core::borrow::Borrow;
use core::fmt;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, RecordedName};
use zirbana_accounts::http;
use zirbana_certificates::acme::{Account, AccountKey};
use zirbana_provisioning::graph::{Action, Interruption};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Open, Record, Request, State};
use zirbana_ssh::SshError;

use self::services::RotatingServer;
use crate::errors::failure::report;
use crate::errors::refused;
use crate::host::{boxed, each};
use crate::machines::aliases::Aliases;
use crate::network::certificates::account_address;
use crate::operator::{Claimed, Operator};
use crate::plan::Proposal;
use crate::services::credentials::Change;
use crate::state::availability::Availability;
use crate::state::logins::{Direction, Phase};
use crate::state::record::Instance;
use crate::state::work::rotation::{Keys, PhaseProgress, ReplacedCredentials, Rotation};
use crate::state::work::servers::RestoredServer;
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Receipt, Secrets, Work};
use crate::state::{Claim, Snapshot, environment_address, environment_scope};
use crate::{Classified, DeploymentError};

// --- [MODULES] -------------------------------------------------------------------------

mod consumers;
mod meshes;
mod services;
mod ssh;

// --- [TYPES] ---------------------------------------------------------------------------

struct Selection<'run> {
    operator: &'run Operator<'run>,
    state: &'run Snapshot,
    requested: &'run BTreeSet<Address>,
    silent: BTreeMap<Id<{ Kind::Machine }>, String> = BTreeMap::new(),
}

impl Selection<'_> {
    fn includes(&self, address: &Address) -> bool { self.requested.is_empty() || self.requested.iter().any(|wanted| wanted.contains(address)) }
    fn exemption(&self, machine: &Id<{ Kind::Machine }>) -> Option<String> { exemption(self.state, machine).or_else(|| self.silent.get(machine).cloned()) }

    async fn account_key(&self) -> Result<(Option<AccountKey>, Option<(Address, String)>), DeploymentError> {
        let address = account_address();
        let Some((_, credentials)) = self.state.authority_account().filter(|_| self.includes(&address)) else { return Ok((None, None)) };
        if self.state.open(&address).is_some() {
            return Ok((None, Some((address, "its last change is not finished, which the next `apply` does".to_owned()))));
        }
        Ok(match Account::open(http::client()?, credentials).await {
            Ok(_) => (Some(AccountKey::generate()?), None),
            Err(error) => (None, Some((address, format!("its certificate authority does not answer: {}", Report::new(error))))),
        })
    }
}

#[derive(Debug, Default)]
pub struct Requested {
    pub course: Course,
    pub id: Option<Uuid>,
    pub interrupt: bool,
}

#[report(Clone, PartialEq, Eq)]
#[schemars(rename = "RotationCourse")]
pub enum Course {
    Renew(BTreeSet<Address>),
    Withdraw,
}

impl Default for Course {
    fn default() -> Self { Self::Renew(BTreeSet::new()) }
}

#[report(Clone)]
#[serde(deny_unknown_fields)]
pub struct Rotated {
    pub environment: Name,
    pub id: Uuid,
    pub phase: Phase,
    pub addresses: BTreeSet<Address>,
    pub programs: BTreeSet<Address>,
    pub consumers: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    pub unrenewed: Vec<String>,
    pub unsupported: BTreeMap<Address, String>,
}

impl Rotated {
    pub(crate) fn recorded(state: &Snapshot, environment: &Name) -> Option<Self> {
        let OpenRotation { id, work: Rotation { programs, .. }, progress, .. } = OpenRotation::recorded(state)?;
        let PhaseProgress { phase, addresses, unsupported, consumers, unrenewed, .. } = progress;
        Some(Self { environment: environment.clone(), id, phase, addresses, programs, consumers, unrenewed, unsupported })
    }

    pub fn failures(&self) -> impl Iterator<Item = DeploymentError> {
        self.unsupported.iter().filter(|_| self.phase.direction() == Direction::Forward).map(|(address, reason)| refused(address, reason.as_str()))
    }
}

impl fmt::Display for Rotated {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Rotation {} of {} {}", self.id, self.environment, self.phase.summary())?;
        self.addresses.iter().try_for_each(|address| writeln!(out, "  {address}"))?;
        let mut former = self.consumers.iter().flat_map(|(object, consumers)| consumers.iter().map(move |consumer| (object, consumer)));
        former.try_for_each(|(object, consumer)| writeln!(out, "  `{consumer}` uses the former login of {object} until its next release, which its controller or its next `apply` starts"))?;
        self.unrenewed.iter().try_for_each(|reason| writeln!(out, "  A login of another backend is not renewed yet, which the next `apply` does: {reason}"))?;
        self.unsupported.iter().try_for_each(|(address, reason)| writeln!(out, "  {address} could not rotate because {reason}"))
    }
}

#[report(Clone)]
pub struct Plan {
    pub environment: Name,
    pub id: Option<Uuid>,
    pub phase: Phase,
    pub addresses: BTreeSet<Address>,
    pub programs: BTreeMap<Address, Interruption> = BTreeMap::new(),
    pub machines: BTreeSet<Address> = BTreeSet::new(),
    pub pending: BTreeSet<PendingWork> = BTreeSet::new(),
    pub unsupported: BTreeMap<Address, String>,
    pub retained: BTreeSet<Address>,
    pub refusals: BTreeMap<Address, String> = BTreeMap::new(),
}

impl Plan {
    async fn new(operator: &Operator<'_>, recorded: &Snapshot, rotation: &OpenRotation, interrupt: bool) -> Result<Self, DeploymentError> {
        let (OpenRotation { id, work, progress, recorded_phase, .. }, named) = (rotation, operator.environment);
        let mut state = recorded.clone();
        rotation.clone().place(&mut state);
        let administered = state.rotating_servers().filter(|server| server.renews_administrator() && server.instance.member_logins.is_some());
        let plan = Self {
            environment: operator.name().clone(),
            id: recorded_phase.map(|_| *id),
            phase: progress.phase,
            addresses: progress.addresses.clone(),
            unsupported: Selection { operator, state: &state, requested: &work.requested, .. }.supplied().chain(progress.unsupported.clone()).collect(),
            retained: administered.map(|server| server.address()).collect(),
            ..
        };
        match progress.phase {
            Phase::Retiring | Phase::Complete | Phase::Withdrawing | Phase::Withdrawn => Ok(plan),
            Phase::Issuing | Phase::Moving | Phase::Returning => {
                let mut expected = state.clone();
                let issuing = expected.services.instances.values_mut().filter(|_| progress.phase == Phase::Issuing);
                issuing.flat_map(Instance::rotating_mut).for_each(|login| login.generation = Some(*id));
                let releasing = rotation.release(operator, &expected, async |proposal: Proposal<'_>| proposal.plan.resolved());
                let released = Box::pin(releasing).await?;
                let programs = released.iter().flat_map(consumers::programs).map(|(address, interruption)| (address.clone(), interruption)).collect::<BTreeMap<_, _>>();
                let is_apart = |work: &PendingWork| !matches!(work, PendingWork::Copies(process) if programs.contains_key(&Address::from(process)));
                let pending = rotation.pending(operator, &expected).await?.into_iter().filter(is_apart).collect();
                let may_stop = |address: &Address| interrupt || progress.interrupted.contains(address);
                Ok(Self {
                    programs,
                    machines: rotation.supervised(operator, &state).map(Address::from).collect(),
                    pending,
                    refusals: released.iter().flat_map(|report| consumers::refusals(report, named, may_stop)).chain(rotation.rolling(&state)).collect(),
                    ..plan
                })
            }
        }
    }

    pub fn failures(&self) -> impl Iterator<Item = DeploymentError> { self.refusals.iter().map(|(address, reason)| refused(address, reason.as_str())) }

    fn interrupted(&self) -> impl Iterator<Item = Address> { self.programs.iter().filter(|(_, interruption)| **interruption == Interruption::Service).map(|(address, _)| address.clone()) }
}

impl fmt::Display for Plan {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.id {
            None => writeln!(out, "Rotation of {}", self.environment),
            Some(id) => writeln!(out, "Rotation {id} of {} {}", self.environment, self.phase.summary()),
        }?;
        let change = |address: &Address| match (StepKind::of(address), self.phase.direction()) {
            (Some(StepKind::Membership(..)), Direction::Forward) => "gets a new key, and its connections stay",
            (Some(StepKind::Account), Direction::Forward) => "gets a new key at its certificate authority",
            (Some(StepKind::Membership(..) | StepKind::Account), Direction::Back) => "keeps its former key",
            (_, Direction::Forward) => "gets a new login",
            (_, Direction::Back) => "keeps its former login",
        };
        self.addresses.iter().try_for_each(|address| writeln!(out, "  {address} {}", change(address)))?;
        self.programs.iter().try_for_each(|(address, interruption)| match interruption {
            Interruption::Service => writeln!(out, "  {address} stops, then starts with that login"),
            Interruption::None | Interruption::Queries | Interruption::Connections | Interruption::Unknown => writeln!(out, "  {address} is replaced and gets that login"),
        })?;
        self.machines.iter().try_for_each(|address| writeln!(out, "  {address} restarts its relay and monitor with that login"))?;
        self.pending.iter().try_for_each(|work| writeln!(out, "  {work}, and no login ends before that"))?;
        self.retained.iter().try_for_each(|address| writeln!(out, "  {address} keeps the logins of its standbys and routers, which do not rotate yet"))?;
        self.unsupported.iter().try_for_each(|(address, reason)| writeln!(out, "  {address} cannot rotate because {reason}"))
    }
}

#[derive(Debug, Clone)]
struct OpenRotation {
    id: Uuid,
    work: Rotation,
    progress: PhaseProgress,
    credentials: ReplacedCredentials,
    recorded_phase: Option<Phase> = None,
    renewed: BTreeMap<RecordedName, Instance> = BTreeMap::new(),
}

impl OpenRotation {
    fn absent() -> DeploymentError { DeploymentError::unresolved("the rotation is absent from the deployment record") }

    // --- [RECORDS]

    fn of(request: &Request<Infrastructure>) -> Option<Self> {
        let (credentials, progress) = (request.secrets_of::<Rotation>().cloned().unwrap_or_default(), request.receipt_of::<Rotation>()?);
        Some(Self { id: request.id, work: request.work_of::<Rotation>()?.clone(), progress: progress.clone(), credentials, recorded_phase: Some(progress.phase), .. })
    }

    fn recorded(state: &Snapshot) -> Option<Self> { state.record(&environment_address()).and_then(Record::last).and_then(Self::of) }

    fn place(self, state: &mut Snapshot) {
        let Self { id, work, progress, credentials, renewed, .. } = self;
        let (address, is_open) = (environment_address(), progress.phase.is_open());
        let mut record = state.records.remove(&address).unwrap_or_default();
        let (basis, open) = (record.basis(), record.latest.take_if(|request| request.is_open()));
        let request = open.unwrap_or_else(|| Request { id, at: Timestamp::now(), action: Action::Run, work: Work::Rotation(work), basis, .. });
        state.services.instances.extend(renewed);
        state.replace_credentials(&credentials, progress.phase);
        let open = Open { secrets: Some(Secrets::Rotation(credentials)), .. };
        record.latest = Some(Request { receipt: Some(Receipt::Rotation(progress)), state: State::Open(open), ..request });
        if !is_open {
            record.complete(Outputs::default());
        }
        state.settle(&address, record);
    }

    async fn revise(claim: &Claim, revision: impl FnOnce(&mut Snapshot, &mut Self)) -> Result<Self, DeploymentError> {
        let revising = claim.try_update(|state| {
            let mut rotation = state.open(&environment_address()).and_then(Self::of).ok_or_else(Self::absent)?;
            revision(state, &mut rotation);
            rotation.clone().place(state);
            Ok(rotation)
        });
        revising.await
    }

    // --- [SELECTION]

    async fn open(operator: &Operator<'_>, state: &Snapshot, Requested { course, id, .. }: &Requested) -> Result<Self, DeploymentError> {
        let (environment, recorded) = (operator.name(), Self::recorded(state));
        let refused = |reason: String| DeploymentError::refused(environment, reason);
        let rotation = match id {
            Some(id) => Some(recorded.filter(|recorded| recorded.id == *id).ok_or_else(|| refused(format!("holds no rotation {id}")))?),
            None => recorded.filter(|recorded| recorded.progress.phase.is_open()),
        };
        match (rotation, course) {
            (None, Course::Withdraw) => Err(refused("holds no open rotation to withdraw".to_owned())),
            (None, Course::Renew(addresses)) => Self::begin(operator, state, addresses).await,
            (Some(open), Course::Renew(addresses)) if !addresses.is_empty() && *addresses != open.work.requested =>
                Err(refused(format!("rotation {} of other addresses is open. Repeat `rotate {environment}` without addresses to continue it", open.id))),
            (Some(open), Course::Renew(_)) => Ok(open),
            (Some(open), Course::Withdraw) => {
                let (phase, moved) = match open.progress.phase {
                    Phase::Issuing => (Phase::Withdrawing, state.rotating_servers().flat_map(|server| server.hosts(operator.environment)).cloned().collect()),
                    Phase::Moving => (Phase::Returning, BTreeSet::new()),
                    Phase::Returning | Phase::Withdrawing | Phase::Withdrawn => return Ok(open),
                    Phase::Retiring | Phase::Complete => return Err(refused(format!("rotation {} has started to end the former logins. Finish it with `rotate {environment} --apply`", open.id))),
                };
                Ok(Self { progress: PhaseProgress { phase, interrupted: BTreeSet::new(), moved, ..open.progress }, ..open })
            }
        }
    }

    async fn begin(operator: &Operator<'_>, state: &Snapshot, requested: &BTreeSet<Address>) -> Result<Self, DeploymentError> {
        permit(consumers::rolling(state, |_| true))?;
        let selection = Selection { operator, state, requested, .. };
        let replaced = state.replaced().filter(|machine| selection.includes(machine));
        permit(replaced.map(|machine| (machine, "gets a new server, which knows its present login. Rotate that once the replacement has ended")))?;
        state.releases.pending().is_none().ok_or_else(|| DeploymentError::refused(operator.name(), "finish the pending release before starting a credential rotation"))?;
        state.require_idle(operator.name(), None)?;
        let restoring = state.open_works::<RestoredServer>();
        permit(restoring.map(|(server, ..)| (server, "has an open restore. Finish it with `apply`, or give it up with `backup restore --withdraw`, before starting a credential rotation")))?;
        operator.run.bounded(async || Self::prepare(selection).await).await
    }

    async fn prepare(selection: Selection<'_>) -> Result<Self, DeploymentError> {
        let (machines, foreign, silent) = selection.keys().await?;
        let selection = Selection { silent, ..selection };
        let (meshes, unconnected) = selection.memberships().await;
        let (account_key, unanswered) = selection.account_key().await?;
        let (lent, unreached) = lent(selection.state, |address| selection.includes(address), |_, machine| selection.exemption(machine));
        let id = Uuid::new_v4();
        let (renewed, programs, unmanaged) = selection.services(id).await?;
        let work = Rotation { requested: selection.requested.clone(), programs, lent };
        let credentials = ReplacedCredentials { machines, meshes, account_key };
        let (addresses, unsupported) = (affected(renewed.values(), &credentials, &work), chain!(foreign, unconnected, unanswered, unreached, unmanaged).collect::<BTreeMap<_, _>>());
        let servers = renewed.iter().map(|(name, held)| held.address(name)).collect::<Vec<_>>();
        let is_known = |requested: &&Address| chain!(&addresses, unsupported.keys(), &work.programs, &servers).any(|address| requested.contains(address));
        permit(work.requested.iter().filter(|requested| !is_known(requested)).map(|address| (address, "matches no resource with recorded credentials")))?;
        let phase = if addresses.is_empty() { Phase::Complete } else { Phase::Issuing };
        Ok(Self { id, work, progress: PhaseProgress { phase, addresses, unsupported, .. }, credentials, renewed, .. })
    }

    // --- [PROGRESS]

    async fn advance(claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        let claim = claimed.claim;
        loop {
            let state = claim.current().await?;
            let rotation = Self::recorded(&state).ok_or_else(Self::absent)?;
            let phase = rotation.progress.phase;
            tracing::info!(environment = %claimed.name(), id = %rotation.id, %phase, "credential rotation");
            match phase {
                Phase::Issuing => {
                    let rotation = Self::revise(claim, |state, rotation| rotation.leave_out(claimed, state)).await?;
                    boxed(|| rotation.change(claimed, Change::Issue)).await?;
                }
                Phase::Moving | Phase::Returning => {
                    boxed(|| rotation.change(claimed, Change::Issue)).await?;
                    boxed(|| rotation.move_consumers(claimed)).await?;
                    if !rotation.pending(claimed, &*claim.current().await?).await?.is_empty() {
                        return Ok(());
                    }
                }
                Phase::Retiring => {
                    let keyed = boxed(|| rotation.change_account_key(claimed)).await;
                    boxed(|| rotation.change(claimed, Change::Issue)).await?;
                    let (objects, unreached) = lent(&claimed.state(), |object| rotation.work.lent.contains(object), exemption);
                    let (consumers, failures) = boxed(|| claimed.renew_logins(&objects, rotation.id)).await?;
                    let renewing = Self::revise(claim, |_, rotation| {
                        rotation.progress.consumers = consumers;
                        rotation.progress.unrenewed = failures.iter().map(ToString::to_string).collect();
                        rotation.progress.unsupported.extend(unreached);
                    });
                    renewing.await?;
                    boxed(|| rotation.move_consumers(claimed)).await?;
                    let rotation = rotation.keep_shared(claimed).await?;
                    boxed(|| rotation.change(claimed, Change::End)).await?;
                    boxed(|| rotation.change_mesh_keys(claimed)).await?;
                    keyed?;
                }
                Phase::Withdrawing => {
                    boxed(|| rotation.move_consumers(claimed)).await?;
                    boxed(|| rotation.change(claimed, Change::End)).await?;
                }
                Phase::Complete | Phase::Withdrawn => return Ok(()),
            }
            let entered = Self::revise(claim, |state, rotation| rotation.enter(phase.next(), claimed, state)).await?;
            let current = claim.state();
            let consequence = "so the credentials that end with this rotation still work there. Everywhere else they have ended. Repeat the rotation once the machine is in service";
            permit(entered.progress.awaited.iter().map(|machine| (Address::from(machine), format!("is {}, {consequence}", current.target(machine.name()).availability))))?;
        }
    }

    fn leave_out(&mut self, operator: &Operator<'_>, state: &mut Snapshot) {
        let reason = |machine: &Id<{ Kind::Machine }>| exemption(state, machine).unwrap_or_else(|| "its machine was replaced or has left the environment".to_owned());
        let left = state.rotating_servers().filter_map(|server| Some((server, server.writer().filter(|machine| !operator.serves(machine, state))?)));
        let (servers, exempted): (Vec<_>, Vec<_>) = left.map(|(server, machine)| (server.name.clone(), (server.runtime(), reason(machine)))).unzip();
        let replaced = self.credentials.machines.extract_if(.., |machine, keys| !operator.serves(machine, state) || !keys.are_of(state.hosts.get(machine)));
        self.progress.unsupported.extend(replaced.map(|(machine, _)| (Address::from(&machine), reason(&machine))).chain(exempted));
        servers.iter().for_each(|server| state.settle_rotation(server));
        self.progress.addresses = affected(state.services.instances.values(), &self.credentials, &self.work);
    }

    fn enter(&mut self, next: Phase, operator: &Operator<'_>, state: &mut Snapshot) {
        let Self { progress, credentials, .. } = self;
        if !next.is_open() {
            let is_awaited = |server: &RotatingServer<'_>| server.instance.keeps_data() && server.writer().is_some_and(|machine| operator.awaits(machine, state));
            let ended = state.rotating_servers().filter(|server| !is_awaited(server)).map(|server| server.name.clone()).collect::<Vec<_>>();
            ended.iter().for_each(|server| state.settle_rotation(server));
            let machines = credentials.machines.extract_if(.., |machine, keys| operator.awaits(machine, state) && keys.are_of(state.hosts.get(machine))).collect();
            *credentials = ReplacedCredentials { machines, .. };
            progress.awaited = state.rotating_servers().filter_map(RotatingServer::writer).chain(credentials.machines.keys()).cloned().collect();
        }
        progress.phase = if progress.awaited.is_empty() { next } else { progress.phase };
    }

    // --- [CREDENTIALS]

    fn keys(&self, operator: &Operator<'_>, state: &Snapshot) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Keys)> {
        self.credentials.machines.iter().filter(move |(machine, keys)| operator.serves(machine, state) && keys.are_of(state.hosts.get(*machine)))
    }

    async fn change(&self, claimed: &Claimed<'_>, change: Change) -> Result<(), DeploymentError> {
        let (state, phase) = (claimed.state(), self.progress.phase);
        let is_whole = change == Change::End || phase == Phase::Issuing;
        let servers = state.rotating_servers().filter(|server| is_whole || state.replication(server.name).is_some());
        let servers = servers.filter(|server| server.writer().is_none_or(|machine| claimed.serves(machine, &state)));
        let subjects = self.keys(claimed, &state).filter(|_| is_whole).map(Either::Left).chain(servers.map(Either::Right));
        let changing = each(subjects, claimed.run.parallel, async |subject| match subject {
            Either::Left((machine, keys)) => claimed.run.bounded(async || keys.change(claimed, &state, claimed.require(machine)?, (change, phase.direction())).await).await,
            Either::Right(server) => server.change(claimed, change, phase.direction()).await,
        });
        DeploymentError::collected(changing.await)
    }

    async fn change_account_key(&self, claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        let (Some(next), address) = (&self.credentials.account_key, account_address()) else { return Ok(()) };
        let former = claimed.state().authority_account().map(|(_, credentials)| credentials).filter(|credentials| credentials.key != *next);
        let replacing = async || {
            let Some(former) = former else { return Ok(None) };
            claimed.claim.admit().await?;
            let client = http::client()?;
            Ok::<_, DeploymentError>(async { Account::open(client, former).await?.replace_key(next).await }.await.err())
        };
        let kept = match claimed.run.bounded(replacing).await? {
            Some(error) if error.class().is_transient() => return Err(DeploymentError::from(error).during("give the account at the certificate authority its next key").at(address)),
            refusal => refusal.map(|error| format!("its certificate authority refuses the new key, and the former one stays: {}", Report::new(error))),
        };
        let revising = Self::revise(claimed.claim, |state, rotation| {
            rotation.credentials.account_key = None;
            match kept {
                Some(reason) => {
                    rotation.progress.addresses.remove(&address);
                    rotation.progress.unsupported.insert(address, reason);
                }
                None => state.records.get_mut(&address).and_then(Record::outputs_mut).into_iter().for_each(|outputs| outputs.secrets = Secrets::Account(next.clone())),
            }
        });
        revising.await.map(drop)
    }

    async fn keep_shared(&self, claimed: &Claimed<'_>) -> Result<Self, DeploymentError> {
        let state = claimed.state();
        let ending = self.keys(claimed, &state).collect::<Vec<_>>();
        let reading = ending.first().map(|_| claimed.run.bounded(async || Aliases::read(claimed, &state).await));
        let aliases = OptionFuture::from(reading).await.transpose()?;
        let shared = aliases.iter().flat_map(|aliases| ending.iter().filter_map(move |(machine, keys)| Some(((*machine).clone(), aliases.sharing(machine.name(), Some(&keys.successor.user))?))));
        let shared = shared.collect::<BTreeMap<_, _>>();
        let revising = Self::revise(claimed.claim, |_, rotation| {
            rotation.credentials.machines.retain(|machine, _| !shared.contains_key(machine));
            rotation.progress.unsupported.extend(shared.iter().map(|(machine, reason)| (Address::from(machine), format!("the former key remains authorized because {reason}"))));
        });
        revising.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn rotation(&self, requested: Requested) -> Result<Plan, DeploymentError> {
        let state = self.state().await?;
        let deployed = deployed(self, &state);
        let operator = self.with_document(&deployed)?;
        let rotation = OpenRotation::open(&operator, &state, &requested).await?;
        boxed(|| Plan::new(&operator, &state, &rotation, requested.interrupt)).await
    }

    pub async fn rotate(&self, mut requested: Requested) -> Result<(Rotated, Option<DeploymentError>), DeploymentError> {
        let command = format!("rotate {}", self.name());
        loop {
            let (rotated, advanced) = self.claimed(environment_scope(), &command, async |claimed| boxed(|| attempt(claimed, &requested)).await).await?;
            let is_waiting = advanced.is_ok() && rotated.phase.is_open();
            let waited = if is_waiting { boxed(|| self.await_pending()).await } else { advanced };
            if !is_waiting || waited.is_err() {
                return Ok((rotated, waited.err()));
            }
            requested = Requested { id: Some(rotated.id), ..Requested::default() };
        }
    }

    fn serves(&self, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> bool {
        self.find(machine).is_some() && state.hosts.contains_key(machine) && !state.target(machine.name()).is_out_of_service()
    }

    fn awaits(&self, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> bool { self.find(machine).is_some() && state.target(machine.name()).is_out_of_service() }
}

fn permit(refusals: impl IntoIterator<Item = (impl Borrow<Address>, impl fmt::Display)>) -> Result<(), DeploymentError> {
    DeploymentError::all(refusals.into_iter().map(|(address, reason)| refused(address.borrow(), reason)))
}

fn keeps(condition: impl fmt::Display) -> String { format!("its machine is {condition}, so it keeps its former credentials. Rotate it again once that machine is in service") }
fn silence(error: &DeploymentError) -> Option<String> { error.find::<SshError>().filter(|error| error.is_retryable()).map(|error| keeps(format_args!("silent ({})", Report::new(error)))) }
fn exemption(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Option<String> { Some(state.target(machine.name()).availability).filter(Availability::is_out_of_service).map(keeps) }

fn lent(state: &Snapshot, includes: impl Fn(&Address) -> bool, exemption: impl Fn(&Snapshot, &Id<{ Kind::Machine }>) -> Option<String>) -> (BTreeSet<Address>, BTreeMap<Address, String>) {
    let issued = state.grants.leases().filter(|(.., lease)| !lease.logins.is_empty());
    let served = issued.filter_map(|(object, ..)| Some((object, state.services.home(object)?.0)));
    let kept = |instance: &Name| exemption(state, state.writing_machine(instance)?);
    served.filter(|(object, instance)| includes(object) || includes(&state.services.address(instance))).partition_map(|(object, instance)| match kept(instance) {
        Some(reason) => Either::Right((object.clone(), reason)),
        None => Either::Left(object.clone()),
    })
}

fn affected<'held>(instances: impl IntoIterator<Item = &'held Instance>, ReplacedCredentials { machines, meshes, account_key }: &ReplacedCredentials, work: &Rotation) -> BTreeSet<Address> {
    let members = meshes.iter().flat_map(|(mesh, members)| members.keys().map(|machine| meshes::membership(machine.name(), *mesh)));
    let logins = instances.into_iter().flat_map(|held| held.logins.values().chain(&held.administrator));
    let owners = logins.filter_map(|login| login.next.as_ref()).flat_map(|next| &next.owners).chain(&work.lent).cloned();
    chain!(owners, machines.keys().map(Address::from), members, account_key.iter().map(|_| account_address())).collect()
}

fn deployed<'document>(operator: &Operator<'document>, state: &Snapshot) -> Cow<'document, Document> {
    let (named, mut deployed) = (operator.environment, Cow::Borrowed(operator.document));
    if let Some(held) = state.declared.as_deref()
        && let Some(recorded) = deployed.to_mut().environments.iter_mut().find(|candidate| candidate.id == named.id)
    {
        *recorded = Environment { secrets: named.secrets.clone(), preview: named.preview, preview_routes: named.preview_routes.clone(), ..held.clone() };
    }
    deployed
}

async fn attempt(claimed: &Claimed<'_>, requested: &Requested) -> Result<(Rotated, Result<(), DeploymentError>), DeploymentError> {
    let state = claimed.state();
    let deployed = deployed(claimed, &state);
    let operator = claimed.with_document(&deployed)?;
    let claimed = &Claimed::new(&operator, claimed.claim);
    let mut rotation = OpenRotation::open(claimed, &state, requested).await?;
    let phase = rotation.progress.phase;
    if rotation.recorded_phase != Some(phase) || requested.interrupt && phase.is_open() {
        let plan = boxed(|| Plan::new(claimed, &state, &rotation, requested.interrupt)).await?;
        DeploymentError::all(plan.failures())?;
        rotation.progress.interrupted.extend(plan.interrupted());
        claimed.claim.update(|state| rotation.place(state)).await?;
    }
    let advanced = boxed(|| OpenRotation::advance(claimed)).await;
    Ok((Rotated::recorded(&claimed.state(), claimed.name()).ok_or_else(OpenRotation::absent)?, advanced))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use consumers::PendingWork;
