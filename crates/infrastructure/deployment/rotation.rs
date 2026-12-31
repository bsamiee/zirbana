use core::borrow::Borrow;
use core::fmt;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, RecordedName, Segment};
use zirbana_provisioning::graph::{Action, waiting};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Open, Record, Request, State};
use zirbana_rollouts::copies::Versions;
use zirbana_ssh::SshError;

use self::services::RotatingServer;
use crate::DeploymentError;
use crate::continuity::recovery::hosted::unfinished;
use crate::errors::refused;
use crate::host::{boxed, each};
use crate::machines::aliases::Aliases;
use crate::network::certificates::account_address;
use crate::operator::{Claimed, Operator};
use crate::plan::{Extent, Proposal, Review};
use crate::releases::rollouts::OpenRollout;
use crate::services::credentials::Change;
use crate::state::availability::Availability;
use crate::state::logins::{Direction, Phase};
use crate::state::record::Instance;
use crate::state::work::rotation::{Keys, PhaseProgress, ReplacedCredentials, Rotation};
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Receipt, Secrets, Work};
use crate::state::{Claim, Snapshot, environment_address, environment_scope};

// --- [MODULES] -------------------------------------------------------------------------

mod authority;
mod consumers;
mod meshes;
mod plan;
mod services;
mod ssh;

// --- [TYPES] ---------------------------------------------------------------------------

struct Selection<'run> {
    operator: &'run Operator<'run>,
    state: &'run Snapshot,
    requested: &'run BTreeSet<Address>,
    silent: BTreeSet<Id<{ Kind::Machine }>> = BTreeSet::new(),
}

impl Selection<'_> {
    fn includes(&self, address: &Address) -> bool { self.requested.is_empty() || self.requested.iter().any(|wanted| wanted.contains(address)) }

    fn exemption(&self, machine: &Id<{ Kind::Machine }>) -> Option<String> { exemption(self.state, machine).or_else(|| self.silent.contains(machine).then(|| keeps("silent"))) }
}

#[derive(Debug, Default)]
pub struct Requested {
    pub course: Course,
    pub id: Option<Uuid>,
    pub interrupt: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "RotationCourse")]
pub enum Course {
    Renew(BTreeSet<Address>),
    Withdraw,
}

impl Default for Course {
    fn default() -> Self { Self::Renew(BTreeSet::new()) }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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
        for (name, Instance { administrator, logins, .. }) in renewed {
            if let Some(held) = state.services.instances.get_mut(&name) {
                (held.administrator, held.logins) = (administrator, logins);
            }
        }
        state.replace_credentials(&credentials, progress.phase);
        let open = Open { secrets: Some(Secrets::Rotation(credentials)), .. };
        record.latest = Some(Request { receipt: Some(Receipt::Rotation(progress)), state: State::Open(open), ..request });
        if !is_open {
            record.complete(Outputs::default());
        }
        state.settle(&address, record);
    }

    fn settled(&self, state: &Snapshot) -> Snapshot {
        let mut state = state.clone();
        self.clone().place(&mut state);
        state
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
                let id = open.id;
                open.withdrawn(operator, state).ok_or_else(|| refused(format!("rotation {id} has started to end the former logins. Finish it with `rotate {environment} --apply`")))
            }
        }
    }

    fn withdrawn(self, operator: &Operator<'_>, state: &Snapshot) -> Option<Self> {
        let (phase, moved) = match self.progress.phase {
            Phase::Issuing => (Phase::Withdrawing, state.rotating_servers().flat_map(|server| server.hosts(operator.environment)).cloned().collect()),
            Phase::Moving => (Phase::Returning, BTreeSet::new()),
            Phase::Returning | Phase::Withdrawing | Phase::Withdrawn => return Some(self),
            Phase::Retiring | Phase::Complete => return None,
        };
        Some(Self { progress: PhaseProgress { phase, interrupted: BTreeSet::new(), moved, ..self.progress }, ..self })
    }

    async fn begin(operator: &Operator<'_>, state: &Snapshot, requested: &BTreeSet<Address>) -> Result<Self, DeploymentError> {
        permit(rolling(state, |_| true))?;
        let selection = Selection { operator, state, requested, .. };
        let replaced = state.replaced().filter(|machine| selection.includes(machine));
        permit(replaced.map(|machine| (machine, "gets a new server, which knows its present login. Rotate that once the replacement has ended")))?;
        let refused = |reason: &str| DeploymentError::refused(operator.name(), reason.to_owned());
        state.releases.pending().is_none().ok_or_else(|| refused("finish the pending release before starting a credential rotation"))?;
        state.require_idle(operator.name(), None)?;
        unfinished(state)
            .is_none()
            .ok_or_else(|| refused("finish the open restore of a hosted database server with `apply`, or give it up with `backup restore --withdraw`, before starting a credential rotation"))?;
        operator.run.bounded(async || Self::prepare(selection).await).await
    }

    async fn prepare(selection: Selection<'_>) -> Result<Self, DeploymentError> {
        let (machines, foreign, silent) = selection.keys().await?;
        let selection = Selection { silent, ..selection };
        let (meshes, unconnected) = selection.memberships().await;
        let (account_key, unanswered) = selection.account_key().await?;
        let (lent, unreached) = lent(selection.state, |address| selection.includes(address), |machine| selection.exemption(machine));
        let id = Uuid::new_v4();
        let (renewed, programs, unmanaged) = selection.services(id).await?;
        let work = Rotation { requested: selection.requested.clone(), programs, lent };
        let credentials = ReplacedCredentials { machines, meshes, account_key };
        let (addresses, unsupported) = (affected(renewed.values(), &credentials, &work), chain!(foreign, unconnected, unanswered, unreached, unmanaged).collect::<BTreeMap<_, _>>());
        let missing = work.requested.iter().filter(|requested| {
            let is_server = matches!(requested.segments(), [Segment::Instance(_)]) && renewed.iter().any(|(name, held)| **requested == held.address(name));
            !is_server && !work.programs.contains(*requested) && addresses.iter().chain(unsupported.keys()).all(|address| !requested.contains(address))
        });
        permit(missing.map(|address| (address, "matches no resource with recorded credentials")))?;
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
                    let keyed = boxed(|| authority::change_key(claimed, rotation.credentials.account_key.as_ref())).await;
                    boxed(|| rotation.change(claimed, Change::Issue)).await?;
                    let current = claimed.state();
                    let (objects, unreached) = lent(&current, |object| rotation.work.lent.contains(object), |machine| exemption(&current, machine));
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
                    boxed(|| meshes::change_keys(claimed, &rotation.credentials.meshes)).await?;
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
        let Self { progress, credentials: ReplacedCredentials { machines, meshes, account_key }, .. } = self;
        if !next.is_open() {
            meshes.clear();
            *account_key = None;
            let is_awaited = |server: &RotatingServer<'_>| server.instance.keeps_data() && server.writer().is_some_and(|machine| operator.awaits(machine, state));
            let ended = state.rotating_servers().filter(|server| !is_awaited(server)).map(|server| server.name.clone()).collect::<Vec<_>>();
            ended.iter().for_each(|server| state.settle_rotation(server));
            machines.retain(|machine, keys| operator.awaits(machine, state) && keys.are_of(state.hosts.get(machine)));
            progress.awaited = state.rotating_servers().filter_map(RotatingServer::writer).chain(machines.keys()).cloned().collect();
        }
        progress.phase = if progress.awaited.is_empty() { next } else { progress.phase };
    }

    // --- [CREDENTIALS]

    fn keys(&self, operator: &Operator<'_>, state: &Snapshot) -> BTreeMap<&Id<{ Kind::Machine }>, &Keys> {
        self.credentials.machines.iter().filter(|(machine, keys)| operator.serves(machine, state) && keys.are_of(state.hosts.get(*machine))).collect()
    }

    async fn change(&self, claimed: &Claimed<'_>, change: Change) -> Result<(), DeploymentError> {
        let (state, phase) = (claimed.state(), self.progress.phase);
        let is_whole = change != Change::Issue || phase == Phase::Issuing;
        let keys = if is_whole { self.keys(claimed, &state) } else { BTreeMap::new() };
        let servers = state.rotating_servers().filter(|server| is_whole || state.replication(server.name).is_some()).map(|server| (server.writer(), server));
        let servers = servers.filter(|(on, _)| on.is_none_or(|machine| claimed.serves(machine, &state))).into_group_map();
        let places = keys.keys().map(|machine| Some(*machine)).chain(servers.keys().copied()).collect::<BTreeSet<_>>();
        let changing = each(places, claimed.run.parallel, async |on| {
            if let Some((machine, keys)) = on.and_then(|machine| keys.get_key_value(machine)) {
                claimed.run.bounded(async || keys.change(claimed, &state, claimed.require(*machine)?, (change, phase.direction())).await).await?;
            }
            for server in servers.get(&on).into_iter().flatten() {
                server.change(claimed, on, change, phase.direction()).await?;
            }
            Ok::<_, DeploymentError>(())
        });
        DeploymentError::collected(changing.await)
    }

    async fn keep_shared(&self, claimed: &Claimed<'_>) -> Result<Self, DeploymentError> {
        let state = claimed.state();
        let ending = self.keys(claimed, &state);
        let reading = ending.first_key_value().map(|_| claimed.run.bounded(async || Aliases::read(claimed, &state).await));
        let aliases = OptionFuture::from(reading).await.transpose()?;
        let shared = aliases.iter().flat_map(|aliases| ending.iter().filter_map(move |(machine, keys)| Some(((*machine).clone(), aliases.sharing(machine.name(), Some(&keys.successor.user))?))));
        let shared = shared.collect::<BTreeMap<_, _>>();
        let revising = Self::revise(claimed.claim, |_, rotation| {
            rotation.credentials.machines.retain(|machine, _| !shared.contains_key(machine));
            rotation.progress.unsupported.extend(shared.iter().map(|(machine, reason)| (Address::from(machine), format!("the former key remains authorized because {reason}"))));
        });
        revising.await
    }

    // --- [PROGRAMS]

    fn rolling(&self, state: &Snapshot) -> impl Iterator<Item = (Address, String)> {
        rolling(state, |app| {
            let (_, Versions { candidate, stable }) = state.versions(app);
            self.work.programs.contains(&Address::from(app)) && candidate.map(|version| version.contents.identity) != stable.map(|version| version.contents.identity)
        })
    }

    async fn release<T>(
        &self,
        operator: &Operator<'_>,
        state: &Snapshot,
        expected: Option<&Snapshot>,
        work: impl AsyncFnOnce(Proposal<'_>) -> Result<T, DeploymentError>,
    ) -> Result<Option<T>, DeploymentError> {
        let hosts = self.supervised(operator, state).map(|host| Address::from(StepKind::Daemons(host.name())));
        let roots = hosts.chain(self.work.programs.iter().cloned()).collect::<BTreeSet<_>>();
        if roots.is_empty() {
            return Ok(None);
        }
        let intended = operator.restored(state)?;
        work(operator.plan(&intended, Review { extent: Extent::Rotation(&roots, expected), .. }).await?).await.map(Some)
    }

    async fn move_programs(&self, claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        let state = claimed.state();
        let released = |program: &Address| if program.kind() == Kind::App { program.child(Segment::Release) } else { program.clone() };
        let programs = self.work.programs.iter().map(released).collect::<Vec<_>>();
        let outstanding = |state: &Snapshot| {
            let outstanding = programs.iter().filter_map(|address| match state.work(address) {
                None => Some((address, "its credential change has no recorded release")),
                Some(work) if state.rotates_from(work.requirements().credentials) => Some((address, "its recorded workload still needs the replacement credential")),
                Some(_) => None,
            });
            permit(outstanding)
        };
        if state.releases.pending().is_none() && self.supervised(claimed, &state).next().is_none() && outstanding(&state).is_ok() {
            return Ok(());
        }
        permit(self.rolling(&state))?;
        let releasing = self.release(claimed, &state, None, async |proposal: Proposal<'_>| {
            permit(plan::refusals(&proposal.plan, claimed.environment, |address| self.progress.interrupted.contains(address)))?;
            proposal.apply_claimed(claimed).await
        });
        let Some(applied) = Box::pin(releasing).await? else { return Ok(()) };
        let withheld = applied.outcome.withheld().map(|(address, needs)| refused(address, waiting(needs))).collect::<Vec<_>>();
        DeploymentError::all(applied.outcome.into_errors().chain(withheld))?;
        outstanding(&claimed.state())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn permit(refusals: impl IntoIterator<Item = (impl Borrow<Address>, impl fmt::Display)>) -> Result<(), DeploymentError> {
    DeploymentError::all(refusals.into_iter().map(|(address, reason)| refused(address.borrow(), reason)))
}

fn keeps(condition: impl fmt::Display) -> String { format!("its machine is {condition}, so it keeps its former credentials. Rotate it again once that machine is in service") }

fn is_silent(error: &DeploymentError) -> bool { error.find::<SshError>().is_some_and(SshError::is_retryable) }

fn exemption(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Option<String> { Some(state.target(machine.name()).availability).filter(Availability::is_out_of_service).map(keeps) }

fn lent(state: &Snapshot, includes: impl Fn(&Address) -> bool, exemption: impl Fn(&Id<{ Kind::Machine }>) -> Option<String>) -> (BTreeSet<Address>, BTreeMap<Address, String>) {
    let issued = state.grants.iter().filter(|(_, grant)| grant.leases().any(|(.., lease)| !lease.logins.is_empty()));
    let served = issued.filter_map(|(object, _)| Some((object, state.services.home(object)?.0)));
    served.filter(|(object, instance)| includes(object) || includes(&state.services.address(instance))).partition_map(|(object, instance)| match state.writing_machine(instance).and_then(&exemption) {
        Some(reason) => Either::Right((object.clone(), reason)),
        None => Either::Left(object.clone()),
    })
}

fn rolling(state: &Snapshot, concerns: impl Fn(&Id<{ Kind::App }>) -> bool) -> impl Iterator<Item = (Address, String)> {
    let advice = "Let it complete, pass its step with `release continue`, or take it back with `release abort`, and rotate again";
    let concerned = state.rollouts().filter(move |(app, ..)| concerns(app));
    concerned.map(move |(app, request, stage)| (Address::from(&app), format!("still changes its version, and new logins would send it back: {}. {advice}", OpenRollout::new(request, stage))))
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

impl Operator<'_> {
    fn serves(&self, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> bool {
        self.find(machine).is_some() && state.hosts.contains_key(machine) && !state.target(machine.name()).is_out_of_service()
    }

    fn awaits(&self, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> bool { self.find(machine).is_some() && state.target(machine.name()).is_out_of_service() }

    pub async fn rotation(&self, requested: Requested) -> Result<Plan, DeploymentError> {
        let state = self.state().await?;
        let deployed = deployed(self, &state);
        let operator = self.with_document(&deployed)?;
        let rotation = OpenRotation::open(&operator, &state, &requested).await?;
        boxed(|| Plan::new(&operator, &state, &rotation, requested.interrupt)).await
    }

    pub async fn rotate(&self, mut requested: Requested) -> Result<(Rotated, Option<DeploymentError>), DeploymentError> {
        let (rotated, failure) = loop {
            let command = format!("rotate {}", self.name());
            let (rotated, advanced) = self.claimed(environment_scope(), command, async |claimed| boxed(|| attempt(claimed, &requested)).await).await?;
            let waited = match advanced {
                Ok(()) if rotated.phase.is_open() => boxed(|| self.await_pending()).await,
                ended => break (rotated, ended.err()),
            };
            match waited {
                Ok(()) => requested = Requested { id: Some(rotated.id), ..Requested::default() },
                Err(error) => break (rotated, Some(error)),
            }
        };
        rotated.unsupported.iter().for_each(|(address, reason)| tracing::warn!(%address, %reason, "credential rotation requires its supplier"));
        Ok((rotated, failure))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use consumers::PendingWork;
pub use plan::Plan;
