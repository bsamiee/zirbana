use core::fmt;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Segment};
use zirbana_provisioning::graph::{Action, waiting};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_rollouts::copies::Versions;
use zirbana_ssh::SshError;

use crate::DeploymentError;
use crate::continuity::recovery::hosted::unfinished;
use crate::definition::target::Apps;
use crate::errors::refused;
use crate::host::{boxed, each};
use crate::machines::aliases::Aliases;
use crate::network::certificates::account_address;
use crate::operator::{Claimed, Operator};
use crate::plan::{Extent, Proposal, Purpose, Review};
use crate::releases::rollouts::OpenRollout;
use crate::services::credentials::Change;
use crate::state::record::Instance;
use crate::state::work::rotation::{Direction, Keys, Phase, PhaseProgress, ReplacedCredentials, Rotation, Service};
use crate::state::work::workloads::Generation;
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
    pub addresses: BTreeSet<Address>,
    pub id: Option<Uuid>,
    pub interrupt: bool,
    pub withdraw: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rotated {
    pub environment: Name,
    pub id: Uuid,
    pub phase: Phase,
    pub addresses: BTreeSet<Address>,
    pub apps: Apps,
    pub workloads: BTreeSet<Address>,
    pub consumers: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    pub unrenewed: Vec<String>,
    pub unsupported: BTreeMap<Address, String>,
}

impl Rotated {
    pub(crate) fn recorded(state: &Snapshot, environment: &Name) -> Option<Self> {
        let OpenRotation { id, work: Rotation { apps, workloads, .. }, progress, .. } = OpenRotation::recorded(state)?;
        let PhaseProgress { phase, addresses, unsupported, consumers, unrenewed, .. } = progress;
        Some(Self { environment: environment.clone(), id, phase, addresses, apps, workloads, consumers, unrenewed, unsupported })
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
}

impl OpenRotation {
    const ABSENT: DeploymentError = DeploymentError::Unresolved("the rotation is absent from the deployment record");

    // --- [RECORDS]

    fn of(request: &Request<Infrastructure>) -> Option<Self> {
        let credentials = request.secrets_of::<Rotation>().cloned().unwrap_or_default();
        Some(Self { id: request.id, work: request.work_of::<Rotation>()?.clone(), progress: request.receipt_of::<Rotation>()?.clone(), credentials })
    }

    fn recorded(state: &Snapshot) -> Option<Self> { state.record(&environment_address()).and_then(Record::last).and_then(Self::of) }

    fn place(self, record: &mut Record<Infrastructure>) {
        let is_open = self.progress.phase.is_open();
        let begun = || Request { id: self.id, at: Timestamp::now(), action: Action::Run, work: Work::Rotation(self.work.clone()), basis: record.basis(), .. };
        let request = record.open().cloned().unwrap_or_else(begun);
        record.latest = Some(Request { receipt: Some(Receipt::Rotation(self.progress)), secrets: is_open.then_some(Secrets::Rotation(self.credentials)), ..request });
        if !is_open {
            record.complete(Outputs::default());
        }
    }

    fn settled(&self, state: &Snapshot) -> Snapshot {
        let (mut state, address) = (state.clone(), environment_address());
        let mut record = state.record(&address).cloned().unwrap_or_default();
        self.clone().place(&mut record);
        state.settle(&address, record);
        state
    }

    async fn save(self, claim: &Claim) -> Result<(), DeploymentError> { Ok(claim.record(&environment_address(), |record| self.place(record)).await?) }

    async fn revise(claim: &Claim, revision: impl FnOnce(&mut Self)) -> Result<Self, DeploymentError> {
        let address = environment_address();
        let revised = claim.record(&address, |record| {
            let mut rotation = record.open().and_then(Self::of)?;
            revision(&mut rotation);
            rotation.clone().place(record);
            Some(rotation)
        });
        revised.await?.ok_or(Self::ABSENT)
    }

    // --- [SELECTION]

    async fn open(operator: &Operator<'_>, state: &Snapshot, Requested { addresses, id, withdraw, .. }: &Requested) -> Result<Self, DeploymentError> {
        let (environment, recorded) = (operator.name(), Self::recorded(state));
        let refused = |reason: String| DeploymentError::Destination { name: environment.to_string(), reason };
        let rotation = match id {
            Some(id) => Some(recorded.filter(|recorded| recorded.id == *id).ok_or_else(|| refused(format!("holds no rotation {id}")))?),
            None => recorded.filter(|recorded| recorded.progress.phase.is_open()),
        };
        match rotation {
            None if *withdraw => Err(refused("holds no open rotation to withdraw".to_owned())),
            None => Self::begin(operator, state, addresses).await,
            Some(open) if !addresses.is_empty() && *addresses != open.work.requested =>
                Err(refused(format!("rotation {} of other addresses is open. Repeat `rotate {environment}` without addresses to continue it", open.id))),
            Some(open) if *withdraw => {
                let id = open.id;
                open.withdrawn(state).ok_or_else(|| refused(format!("rotation {id} has started to end the former logins. Finish it with `rotate {environment} --apply`")))
            }
            Some(open) => Ok(open),
        }
    }

    fn withdrawn(self, state: &Snapshot) -> Option<Self> {
        let (phase, moved) = match self.progress.phase {
            Phase::Issuing => (Phase::Withdrawing, self.credentials.services.iter().flat_map(|service| service.hosts(state)).cloned().collect()),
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
        let refused = |reason: &str| DeploymentError::Destination { name: operator.name().to_string(), reason: reason.to_owned() };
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
        let (services, apps, workloads, unmanaged) = selection.services().await?;
        let work = Rotation { requested: selection.requested.clone(), apps, workloads, lent };
        let credentials = ReplacedCredentials { services, machines, meshes, account_key };
        let (addresses, unsupported) = (affected(&credentials, &work), chain!(foreign, unconnected, unanswered, unreached, unmanaged).collect::<BTreeMap<_, _>>());
        let missing = work.requested.iter().filter(|requested| {
            let is_server = matches!(requested.segments(), [Segment::Instance(_)]) && credentials.services.iter().any(|service| requested.contains(&service.address));
            let is_app = matches!(requested.segments(), [Segment::App(app)] if work.apps.contains(app));
            !is_server && !is_app && addresses.iter().chain(unsupported.keys()).all(|address| !requested.contains(address))
        });
        permit(missing.map(|address| (address.clone(), "matches no resource with recorded credentials")))?;
        let phase = if addresses.is_empty() { Phase::Complete } else { Phase::Issuing };
        Ok(Self { id: Uuid::new_v4(), work, progress: PhaseProgress { phase, addresses, unsupported, .. }, credentials })
    }

    // --- [PROGRESS]

    async fn advance(claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        let claim = claimed.claim;
        loop {
            let state = claim.current().await?;
            let rotation = Self::recorded(&state).ok_or(Self::ABSENT)?;
            let phase = rotation.progress.phase;
            tracing::info!(environment = %claimed.name(), id = %rotation.id, %phase, "credential rotation");
            match phase {
                Phase::Issuing => {
                    let rotation = Self::revise(claim, |rotation| rotation.leave_out(&state)).await?;
                    boxed(|| rotation.issue(claimed)).await?;
                }
                Phase::Moving | Phase::Returning => {
                    boxed(|| rotation.issue(claimed)).await?;
                    boxed(|| rotation.move_programs(claimed)).await?;
                    boxed(|| rotation.move_consumers(claimed)).await?;
                    if !rotation.pending(claimed, &*claim.current().await?).await?.is_empty() {
                        return Ok(());
                    }
                }
                Phase::Retiring => {
                    let rotation = Self::revise(claim, |rotation| rotation.forget_gone(claimed, &state)).await?;
                    let keyed = boxed(|| authority::change_key(claimed, rotation.credentials.account_key.as_ref())).await;
                    boxed(|| rotation.issue(claimed)).await?;
                    let current = claimed.state();
                    let (objects, unreached) = lent(&current, |object| rotation.work.lent.contains(object), |machine| exemption(&current, machine));
                    let (consumers, failures) = boxed(|| claimed.renew_logins(&objects, rotation.id)).await?;
                    let renewing = Self::revise(claim, |rotation| {
                        rotation.progress.consumers = consumers;
                        rotation.progress.unrenewed = failures.iter().map(|failure| Report::new(failure).to_string()).collect();
                        rotation.progress.unsupported.extend(unreached);
                    });
                    renewing.await?;
                    boxed(|| rotation.move_consumers(claimed)).await?;
                    let rotation = rotation.keep_shared(claimed).await?;
                    boxed(|| rotation.change(claimed, Change::End(Direction::Forward))).await?;
                    boxed(|| meshes::change_keys(claimed, &rotation.credentials.meshes)).await?;
                    keyed?;
                }
                Phase::Withdrawing => {
                    let rotation = Self::revise(claim, |rotation| rotation.forget_gone(claimed, &state)).await?;
                    boxed(|| rotation.move_consumers(claimed)).await?;
                    boxed(|| rotation.change(claimed, Change::End(Direction::Back))).await?;
                }
                Phase::Complete | Phase::Withdrawn => return Ok(()),
            }
            let current = claim.state();
            let entered = Self::revise(claim, |rotation| rotation.enter(phase.next(), &current)).await?;
            let delays = entered.progress.awaited.iter().filter_map(|machine| Some((Address::from(machine), current.out_of_service(machine.name())?)));
            let consequence = "so the credentials that end with this rotation still work there. Everywhere else they have ended. Repeat the rotation once the machine is in service";
            permit(delays.map(|(machine, condition)| (machine, format!("is {condition}, {consequence}"))))?;
        }
    }

    fn leave_out(&mut self, state: &Snapshot) {
        let ReplacedCredentials { services, machines, .. } = &mut self.credentials;
        let exempted = services.extract_if(.., |service| service.writer(state).is_some_and(|machine| state.out_of_service(machine.name()).is_some()));
        let exempted = exempted.filter_map(|service| exemption(state, service.writer(state)?).map(|reason| (service.address, reason))).collect::<Vec<_>>();
        let replaced = machines.extract_if(.., |machine, keys| state.out_of_service(machine.name()).is_some() || !keys.are_of(state.hosts.get(machine)));
        let replaced = replaced.map(|(machine, _)| (Address::from(&machine), exemption(state, &machine).unwrap_or_else(|| "it was replaced and has a key of its own".to_owned())));
        self.progress.unsupported.extend(replaced.chain(exempted));
        self.progress.addresses = affected(&self.credentials, &self.work);
    }

    fn forget_gone(&mut self, operator: &Operator<'_>, state: &Snapshot) {
        let is_there = |machine: &Id<{ Kind::Machine }>| operator.find(machine).is_some() && (state.out_of_service(machine.name()).is_some() || state.hosts.contains_key(machine));
        self.credentials.services.retain(|service| state.services.instances.contains_key(&service.instance) && service.writer(state).is_none_or(is_there));
        self.credentials.machines.retain(|machine, keys| is_there(machine) && keys.are_of(state.hosts.get(machine)));
    }

    fn enter(&mut self, next: Phase, state: &Snapshot) {
        let Self { progress, credentials: ReplacedCredentials { services, machines, meshes, account_key }, .. } = self;
        if !next.is_open() {
            meshes.clear();
            *account_key = None;
            let keeps_data = |service: &Service| state.services.instances.get(&service.instance).is_some_and(Instance::keeps_data);
            services.retain(|service| service.writer(state).is_some_and(|machine| state.out_of_service(machine.name()).is_some()) && keeps_data(service));
            machines.retain(|machine, keys| state.out_of_service(machine.name()).is_some() && keys.are_of(state.hosts.get(machine)));
            progress.awaited = services.iter().filter_map(|service| service.writer(state)).chain(machines.keys()).cloned().collect();
        }
        progress.phase = if progress.awaited.is_empty() { next } else { progress.phase };
    }

    // --- [CREDENTIALS]

    fn keys(&self, state: &Snapshot) -> BTreeMap<&Id<{ Kind::Machine }>, &Keys> {
        self.credentials.machines.iter().filter(|(machine, keys)| state.out_of_service(machine.name()).is_none() && keys.are_of(state.hosts.get(*machine))).collect()
    }

    async fn issue(&self, claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        let state = claimed.state();
        self.change(claimed, Change::Issue).await?;
        Self::revise(claimed.claim, |rotation| rotation.credentials.services.iter_mut().for_each(|service| service.issued_at(&state))).await.map(drop)
    }

    async fn change(&self, claimed: &Claimed<'_>, change: Change) -> Result<(), DeploymentError> {
        let (state, phase) = (claimed.state(), self.progress.phase);
        let is_whole = change != Change::Issue || phase == Phase::Issuing;
        let keys = if is_whole { self.keys(&state) } else { BTreeMap::new() };
        let services = self.credentials.services.iter().filter(|service| is_whole || service.has_moved(&state)).map(|service| (service.writer(&state), service));
        let services = services.filter(|(on, _)| on.is_none_or(|machine| state.out_of_service(machine.name()).is_none())).into_group_map();
        let places = keys.keys().map(|machine| Some(*machine)).chain(services.keys().copied()).collect::<BTreeSet<_>>();
        let changing = each(places, claimed.run.parallel, async |on| {
            if let Some((machine, keys)) = on.and_then(|machine| keys.get_key_value(machine)) {
                claimed.run.bounded(async || keys.change(claimed, &state, claimed.require(*machine)?, change).await).await?;
            }
            for service in services.get(&on).into_iter().flatten() {
                service.change(claimed, on, change, phase, self.id).await?;
            }
            Ok::<_, DeploymentError>(())
        });
        DeploymentError::all(changing.await.into_iter().filter_map(Result::err))
    }

    async fn keep_shared(&self, claimed: &Claimed<'_>) -> Result<Self, DeploymentError> {
        let state = claimed.state();
        let ending = self.keys(&state);
        let reading = ending.first_key_value().map(|_| claimed.run.bounded(async || Aliases::read(claimed, &state).await));
        let aliases = OptionFuture::from(reading).await.transpose()?;
        let shared = aliases.iter().flat_map(|aliases| ending.iter().filter_map(move |(machine, keys)| Some(((*machine).clone(), aliases.sharing(machine.name(), Some(&keys.successor.user))?))));
        let shared = shared.collect::<BTreeMap<_, _>>();
        let revising = Self::revise(claimed.claim, |rotation| {
            rotation.credentials.machines.retain(|machine, _| !shared.contains_key(machine));
            rotation.progress.unsupported.extend(shared.iter().map(|(machine, reason)| (Address::from(machine), format!("the former key remains authorized because {reason}"))));
        });
        revising.await
    }

    fn retained(&self, state: &Snapshot) -> BTreeSet<Address> {
        let administered = self.credentials.services.iter().filter(|service| service.administrator.is_some()).filter_map(|service| state.services.instances.get_key_value(&service.instance));
        let replicated = administered.filter(|(_, held)| held.credentials.replication.is_some() || held.credentials.router.is_some());
        replicated.map(|(name, held)| held.address(name)).collect()
    }

    // --- [PROGRAMS]

    fn is_former(&self, credentials: &BTreeSet<Generation>, state: &Snapshot) -> bool {
        let services = &self.credentials.services;
        let is_replaced = |login: &&Generation| services.iter().any(|service| service.instance == login.instance && service.clients.iter().any(|client| client.role == login.role));
        credentials.iter().filter(is_replaced).any(|login| *login != state.generation(&login.instance, login.role.clone()))
    }

    fn rolling(&self, state: &Snapshot) -> impl Iterator<Item = (Address, String)> {
        rolling(state, |app| {
            let (_, Versions { candidate, stable }) = state.versions(app);
            self.work.apps.contains(app) && candidate.map(|version| version.contents.identity) != stable.map(|version| version.contents.identity)
        })
    }

    async fn release<T>(
        &self,
        operator: &Operator<'_>,
        state: &Snapshot,
        expected: Option<&Snapshot>,
        work: impl AsyncFnOnce(Proposal<'_>) -> Result<T, DeploymentError>,
    ) -> Result<Option<T>, DeploymentError> {
        let roots = self.work.apps.iter().map(Address::from).chain(self.work.workloads.iter().cloned()).collect::<BTreeSet<_>>();
        if roots.is_empty() {
            return Ok(None);
        }
        let intended = operator.restored(state)?;
        let review = Review { extent: Extent::Workloads(&roots), purpose: Purpose::Rotate(expected), .. };
        work(operator.plan(&intended, review).await?).await.map(Some)
    }

    async fn move_programs(&self, claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        let state = claimed.state();
        let releases = self.work.apps.iter().map(|app| Address::from(app).child(Segment::Release));
        let programs = releases.chain(self.work.workloads.iter().cloned()).collect::<Vec<_>>();
        let outstanding = |state: &Snapshot| {
            let outstanding = programs.iter().filter_map(|address| match state.work(address) {
                None => Some((address.clone(), "its credential change has no recorded release")),
                Some(work) if self.is_former(work.requirements().credentials, state) => Some((address.clone(), "its recorded workload still needs the replacement credential")),
                Some(_) => None,
            });
            permit(outstanding)
        };
        if state.releases.pending().is_none() && outstanding(&state).is_ok() {
            return Ok(());
        }
        permit(self.rolling(&state))?;
        let releasing = self.release(claimed, &state, None, async |proposal: Proposal<'_>| {
            permit(plan::refusals(&proposal.plan, claimed.environment, |address| self.progress.interrupted.contains(address)))?;
            proposal.apply_claimed(claimed).await
        });
        let Some(applied) = Box::pin(releasing).await? else { return Ok(()) };
        let withheld = applied.outcome.withheld().map(|(address, needs)| refused(address, waiting(needs).to_string())).collect::<Vec<_>>();
        DeploymentError::all(applied.outcome.into_errors().chain(withheld))?;
        outstanding(&claimed.state())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn permit(refusals: impl IntoIterator<Item = (Address, impl Into<String>)>) -> Result<(), DeploymentError> {
    DeploymentError::all(refusals.into_iter().map(|(address, reason)| refused(&address, reason)))
}

fn keeps(condition: impl fmt::Display) -> String { format!("its machine is {condition}, so it keeps its former credentials. Rotate it again once that machine is in service") }

fn is_silent(error: &DeploymentError) -> bool { error.find::<SshError>().is_some_and(SshError::is_retryable) }

fn exemption(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Option<String> { state.out_of_service(machine.name()).map(keeps) }

fn lent(state: &Snapshot, includes: impl Fn(&Address) -> bool, exemption: impl Fn(&Id<{ Kind::Machine }>) -> Option<String>) -> (BTreeSet<Address>, BTreeMap<Address, String>) {
    let issued = state.grants.iter().filter(|(_, grant)| grant.leases().any(|(.., lease)| !lease.logins.is_empty()));
    let served = issued.filter_map(|(object, _)| Some((object, state.services.home(object)?.0)));
    served.filter(|(object, instance)| includes(object) || includes(&state.services.address(instance))).partition_map(|(object, instance)| {
        let machine = state.writer(instance).ok().and_then(|server| server.machine);
        match machine.and_then(&exemption) {
            Some(reason) => Either::Right((object.clone(), reason)),
            None => Either::Left(object.clone()),
        }
    })
}

fn rolling(state: &Snapshot, concerns: impl Fn(&Id<{ Kind::App }>) -> bool) -> impl Iterator<Item = (Address, String)> {
    let advice = "Let it complete, pass its step with `release continue`, or take it back with `release abort`, and rotate again";
    let concerned = state.rollouts().filter(move |(app, ..)| concerns(app));
    concerned.map(move |(app, request, stage)| (Address::from(&app), format!("still changes its version, and new logins would send it back: {}. {advice}", OpenRollout::new(request, stage))))
}

fn affected(ReplacedCredentials { services, machines, meshes, account_key }: &ReplacedCredentials, work: &Rotation) -> BTreeSet<Address> {
    let members = meshes.iter().flat_map(|(mesh, members)| members.keys().map(|machine| meshes::membership(machine.name(), *mesh)));
    let owners = services.iter().flat_map(Service::owners).chain(&work.lent).cloned();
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
    let phase = |rotation: &OpenRotation| (rotation.id, rotation.progress.phase);
    let is_recorded = OpenRotation::recorded(&state).as_ref().map(phase) == Some(phase(&rotation));
    if !is_recorded || requested.interrupt && rotation.progress.phase.is_open() {
        let plan = boxed(|| Plan::new(claimed, &state, &rotation, requested.interrupt)).await?;
        DeploymentError::all(plan.failures())?;
        rotation.progress.interrupted.extend(plan.interrupted());
        rotation.save(claimed.claim).await?;
    }
    let advanced = boxed(|| OpenRotation::advance(claimed)).await;
    Ok((Rotated::recorded(&claimed.state(), claimed.name()).ok_or(OpenRotation::ABSENT)?, advanced))
}

impl Operator<'_> {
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
