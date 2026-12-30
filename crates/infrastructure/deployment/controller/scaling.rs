use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use tokio::time::{Instant, timeout};
use zirbana::environment::Environment;
use zirbana::hosting::{Replicas, Workload};
use zirbana::machine::{Machine, MachinePool};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_compute::offers::Offering;
use zirbana_placement::PlacementConflict;
use zirbana_placement::scheduling::Unmet;
use zirbana_placement::services::reverse_proxy;
use zirbana_provisioning::record::Record;
use zirbana_rollouts::autoscaling::{Autoscaler, Desired, Policy, Target};
use zirbana_ssh::{Client, Pool};
use zirbana_state::{Scope, StateFailure};

use crate::DeploymentError;
use crate::application::copies::{self, Converged, Waiting};
use crate::continuity::replacement;
use crate::definition::target;
use crate::host::{Host, Run, Server};
use crate::observation::collection;
use crate::observation::load::{QueueHistory, Usage};
use crate::operator::Operator;
use crate::plan::inventory::each;
use crate::releases::machines::{self, Wanted};
use crate::releases::standing;
use crate::releases::standing::{Selection, Standing};
use crate::state::availability::{Availability, Cause, Vacancy};
use crate::state::controllers::UnmetDemand;
use crate::state::{Claim, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const COUNTED_JOBS: NonZero<u32> = NonZero::new(10_000).unwrap();
const OFFER_LIFETIME: Duration = Duration::from_mins(5);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TURNS]

struct Turn<'run> {
    run: &'run Run,
    operator: &'run Operator<'run>,
    named: &'run Environment,
    heartbeat: Duration,
    waiting: BTreeSet<Address>,
}

impl Turn<'_> {
    fn is_waiting(&self, process: &ProcessReference) -> bool { self.waiting.iter().any(|workload| workload.contains(&Address::from(process))) }
}

// --- [DEMAND]

struct Demand {
    desired: BTreeMap<ProcessReference, Desired>,
    counted: BTreeSet<Address>,
    is_short: bool,
}

#[derive(PartialEq, Eq)]
struct Question {
    copies: BTreeMap<ProcessReference, usize>,
    machines: BTreeSet<Id<{ Kind::Machine }>>,
}

// --- [MEMBERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Absent,
    Ordered,
    Serving,
    Retiring,
    Interrupted,
    Leaving,
}

impl Place {
    fn of(named: &Environment, state: &Snapshot, machine: &Machine) -> Self {
        match state.availability(machine) {
            _ if state.is_given_back(&machine.id) => Self::Leaving,
            Availability::Absent => Self::Absent,
            Availability::Ordered { .. } => Self::Ordered,
            Availability::Active => Self::Serving,
            Availability::Cordoned { cause: Cause::Retirement, .. } => Self::Retiring,
            Availability::Cordoned { .. } => Self::Interrupted,
            Availability::Lost { .. } if named.recovery.automatic().is_some() => Self::Interrupted,
            Availability::Lost { .. } | Availability::Off { .. } => Self::Leaving,
        }
    }

    const fn is_kept(self) -> bool { matches!(self, Self::Ordered | Self::Serving | Self::Interrupted) }
}

struct Member<'named> {
    machine: &'named Machine,
    place: Place,
    is_reserved: bool,
    is_placed: bool,
    is_needed: bool,
    idle_since: Option<Timestamp>,
}

impl<'named> Member<'named> {
    fn of(named: &'named Environment, state: &Snapshot, machine: &'named Machine) -> Self {
        Self {
            machine,
            place: Place::of(named, state, machine),
            is_reserved: named.builds.reserves(machine),
            is_placed: state.replicas.values().any(|replicas| replicas.places.contains_key(&machine.id.clone().into())),
            is_needed: is_needed(state, machine),
            idle_since: state.condition(machine.id.name()).and_then(|condition| condition.idle_since),
        }
    }

    fn is_wanted(&self) -> bool { self.is_placed && (self.place == Place::Retiring || self.place == Place::Absent && !self.is_reserved) }

    fn may_leave(&self, stabilization: SignedDuration, now: Timestamp) -> bool {
        match self.place {
            Place::Ordered => !self.is_placed && !self.is_reserved,
            Place::Serving => !self.is_needed && self.idle_since.is_some_and(|since| now.duration_since(since) >= stabilization),
            Place::Absent | Place::Retiring | Place::Interrupted | Place::Leaving => false,
        }
    }

    fn is_misjudged(&self) -> bool { self.place == Place::Serving && self.is_needed == self.idle_since.is_some() }
}

// --- [SCALERS]

pub(super) struct Scaler {
    connections: Pool<Server>,
    clients: BTreeMap<Id<{ Kind::Machine }>, Client>,
    counts: BTreeMap<ProcessReference, (Policy<quantities::Duration>, Autoscaler)>,
    queues: BTreeMap<Id<{ Kind::App }>, QueueHistory>,
    measured: Option<Instant>,
    offers: BTreeMap<Id<{ Kind::MachinePool }>, (Instant, Offering)>,
    asked: Option<(Instant, Question)>,
    solved: Instant,
    followed: BTreeMap<ProcessReference, Instant>,
    requested: BTreeMap<Id<{ Kind::Machine }>, Instant>,
    pub(super) unmet: BTreeMap<Address, UnmetDemand>,
}

impl Default for Scaler {
    fn default() -> Self {
        Self {
            connections: Pool::default(),
            clients: BTreeMap::new(),
            counts: BTreeMap::new(),
            queues: BTreeMap::new(),
            measured: None,
            offers: BTreeMap::new(),
            asked: None,
            solved: Instant::now(),
            followed: BTreeMap::new(),
            requested: BTreeMap::new(),
            unmet: BTreeMap::new(),
        }
    }
}

impl Scaler {
    pub(super) async fn tick(&mut self, run: &Run, document: &Document, environment: &Name, host: &Host, (state, lease): (&Snapshot, Duration)) -> Result<(), DeploymentError> {
        if state.is_stopped() {
            *self = Self::default();
            return Ok(());
        }
        let named = target::environment(document, environment)?;
        let run = &run.over(&self.connections).within(lease.try_into().ok());
        let operator = &Operator::connecting(run, document, Some(named), host);
        let turn = &Turn { run, operator, named, heartbeat: lease / 6, waiting: replacement::waiting(operator, state)? };

        let mut failures = self.count(turn, state).await;
        let demand = self.demand(turn, state);
        self.unmet.retain(|short, _| demand.counted.contains(short) || named.machine_pools.iter().any(|pool| Address::from(&pool.id) == *short));
        let acted = match self.question(named, state, &demand) {
            Some(question) => self.place(turn, state, demand, question).await.map(|()| true),
            None => self.follow(turn, state).await,
        };
        let has_acted = acted.unwrap_or_else(|failure| {
            failures.push(failure);
            true
        });
        let current = OptionFuture::from((has_acted && !named.machine_pools.is_empty()).then(|| run.bounded(async || operator.state().await))).await.transpose()?;
        for pool in &named.machine_pools {
            failures.extend(self.keep(turn, current.as_ref().unwrap_or(state), pool).await.err());
        }
        DeploymentError::all(failures)
    }

    // --- [COUNTS]

    async fn count(&mut self, turn: &Turn<'_>, state: &Snapshot) -> Vec<DeploymentError> {
        let Turn { operator, named, .. } = *turn;
        let ranges = state.replicas.keys().filter_map(|workload| {
            let process = ProcessReference::try_from(workload).ok().filter(|process| !turn.is_waiting(process))?;
            operator.document.app(process.app.name())?.process(&process.process)?;
            let Replicas::Autoscale(policy) = &named.rule(&Workload::from(&process))?.replicas else { return None };
            Some((process, policy))
        });
        let ranges = ranges.collect::<BTreeMap<_, _>>();
        self.counts.retain(|process, (policy, _)| ranges.get(process).is_some_and(|range| **range == *policy));
        let unread = self.read_queues(turn, state, &ranges).await;

        let period = collection::period(named);
        let is_due = !ranges.is_empty() && self.measured.is_none_or(|at| at.elapsed() >= period);
        let usage = OptionFuture::from(is_due.then(|| timeout(period, Usage::read(operator, named, state)))).await;
        self.measured = if is_due { Some(Instant::now()) } else { self.measured };
        let (usage, now) = (usage.and_then(Result::ok).unwrap_or_default(), Timestamp::now());
        for (process, policy) in ranges {
            let address = Address::from(&process);
            let load = usage.load(state, &address, self.queues.get(&process.app).and_then(|history| history.backlogs(&address)));
            let recorded = state.replicas.get(&address).map(|replicas| replicas.desired);
            let (policy, count) = self.counts.remove(&process).unwrap_or_else(|| (policy.clone(), Autoscaler::new(policy, recorded, load.serving, now)));
            self.counts.insert(process, (policy, count.advance(&load, now)));
        }
        unread
    }

    async fn read_queues(&mut self, Turn { run, operator, named, .. }: &Turn<'_>, state: &Snapshot, ranges: &BTreeMap<ProcessReference, &Policy<quantities::Duration>>) -> Vec<DeploymentError> {
        let follows_queue = |policy: &Policy<quantities::Duration>| policy.targets().iter().any(|target| matches!(target, Target::QueueAge(_)));
        let followers = ranges.iter().filter(|(_, policy)| follows_queue(policy)).map(|(process, _)| process.app.clone()).collect::<BTreeSet<_>>();
        self.queues.retain(|app, _| followers.contains(app));
        followers.into_iter().for_each(|app| _ = self.queues.entry(app).or_default());
        let reading = self.queues.iter_mut().filter_map(|(app, history)| Some((operator.document.app(app.name())?, history)));
        let read = join_all(reading.map(async |(app, history)| history.read(run, operator, state, app, COUNTED_JOBS).await)).await;

        let servers = self.queues.values().flat_map(|history| history.servers(state)).collect::<BTreeSet<_>>();
        self.clients.retain(|machine, _| servers.contains(machine));
        let (servers, connections) = (named.machines.iter().filter(|machine| servers.contains(&machine.id)), operator.connections(named));
        let reached = each(servers, run.parallel, async |machine| Some((machine.id.clone(), connections.client(machine, state).await.ok()?))).await;
        self.clients.extend(reached.into_iter().flatten());
        read.into_iter().filter_map(Result::err).collect()
    }

    fn demand(&self, turn: &Turn<'_>, state: &Snapshot) -> Demand {
        let is_standing = |on: &ComputeTarget| on.try_as_machine_ref().is_none_or(|machine| !state.is_down(machine.name()) && !state.is_given_back(machine));
        let counted = self.counts.iter().filter_map(|(process, (_, count))| {
            let (replicas, desired) = (state.replicas.get(&Address::from(process))?, count.desired());
            let placed = replicas.places.iter().filter(|(on, _)| is_standing(on)).map(|(_, copies)| copies).sum::<usize>();
            let is_met = replicas.desired.copies == desired.copies && placed == desired.copies;
            (!is_met).then(|| (process.clone(), (replicas.desired.copies, placed, desired)))
        });
        let counted = counted.collect::<BTreeMap<_, _>>();
        let is_falling = counted.values().any(|(recorded, _, desired)| desired.copies < *recorded);
        let extra = turn.named.machine_pools.iter().filter(|pool| is_falling || self.solved.elapsed() >= Duration::from(pool.stabilization)).flat_map(|pool| {
            let serving = members(turn.named, pool).filter(|member| state.availability(member).accepts_work()).collect_vec();
            if serving.len() > usize::from(pool.min) { serving } else { Vec::new() }
        });
        let extra = extra.map(|member| ComputeTarget::from(member.id.clone())).collect_vec();
        let leaving = state.replicas.iter().filter(|(_, replicas)| extra.iter().any(|on| replicas.places.contains_key(on))).filter_map(|(workload, replicas)| {
            let process = ProcessReference::try_from(workload).ok().filter(|process| !turn.is_waiting(process))?;
            let desired = self.counts.get(&process).map_or(replicas.desired, |(_, count)| count.desired());
            Some((process, desired))
        });
        Demand {
            desired: leaving.chain(counted.iter().map(|(process, (.., desired))| (process.clone(), *desired))).collect(),
            counted: counted.keys().map(Address::from).collect(),
            is_short: counted.values().any(|(_, placed, desired)| *placed < desired.copies),
        }
    }

    fn question(&self, named: &Environment, state: &Snapshot, demand: &Demand) -> Option<Question> {
        let copies = demand.desired.iter().map(|(process, desired)| (process.clone(), desired.copies)).collect::<BTreeMap<_, _>>();
        let machines = named.machines.iter().filter(|machine| state.availability(machine).accepts_work()).map(|machine| machine.id.clone()).collect();
        let question = Question { copies, machines };
        let is_open = self.asked.as_ref().is_none_or(|(until, asked)| *asked != question || *until <= Instant::now());
        (is_open && !question.copies.is_empty()).then_some(question)
    }

    // --- [COPIES]

    async fn place(&mut self, turn: &Turn<'_>, state: &Snapshot, demand: Demand, question: Question) -> Result<(), DeploymentError> {
        let Turn { run, operator, named, heartbeat, .. } = *turn;
        let began = Instant::now();
        self.asked = Some((began + heartbeat, question));
        let mut unoffered = Vec::new();
        let open = named.machine_pools.iter().filter(|pool| !members(named, pool).any(|member| named.builds.reserves(member))).collect_vec();
        for pool in &open {
            let is_awaited = || members(named, pool).any(|member| matches!(state.availability(member), Availability::Ordered { .. }));
            match self.offer(turn, state, pool, demand.is_short).await {
                Err(failure) if is_awaited() && !self.offers.contains_key(&pool.id) => return Err(failure),
                offered => unoffered.extend(offered.err()),
            }
        }
        let offers = open.into_iter().filter_map(|pool| Some((pool.id.clone(), self.offers.get(&pool.id)?.1.clone()))).collect();
        let placing = async |operator: &Operator<'_>, standing: &Standing<'_>| {
            let Standing { processes, moves, unmet, .. } = standing;
            if moves.is_empty() {
                return Ok::<_, DeploymentError>(Some((unmet.clone(), Converged::default())));
            }
            Ok(match copies::place(run, operator, moves).await? {
                Some(_) => None,
                None => Some((unmet.clone(), bring_about(run, operator, standing, processes).await?)),
            })
        };
        let placed = Box::pin(Standing::during(run, operator, state, Selection::Counts { desired: &demand.desired, offers: &offers }, placing)).await?;
        let settled = match placed {
            None => {
                self.asked.iter_mut().for_each(|(until, _)| *until = Instant::now() + began.elapsed());
                Ok(())
            }
            Some((unmet, converged)) => {
                let found = Timestamp::now();
                let since = |process: &Address| self.unmet.get(process).map_or(found, |former| former.since);
                let short = unmet.into_iter().filter(|(process, _)| demand.counted.contains(process)).map(|(process, copies)| (process.clone(), UnmetDemand { since: since(&process), copies }));
                let short = short.collect::<Vec<_>>();
                self.unmet.retain(|short, _| short.kind() == Kind::MachinePool);
                self.unmet.extend(short);
                self.solved = Instant::now();
                self.settle(heartbeat, demand.desired.into_keys(), converged)
            }
        };
        DeploymentError::all(unoffered.into_iter().chain(settled.err()))
    }

    async fn follow(&mut self, turn: &Turn<'_>, state: &Snapshot) -> Result<bool, DeploymentError> {
        let Turn { run, operator, heartbeat, .. } = *turn;
        self.followed.retain(|_, until| *until > Instant::now());
        let starting = self.counts.keys().filter(|process| !self.followed.contains_key(*process) && copies::is_starting(state, process)).cloned().collect::<BTreeSet<_>>();
        if starting.is_empty() {
            return Ok(false);
        }
        let apps = starting.iter().map(|process| Address::from(&process.app)).collect();
        let bringing = async |operator: &Operator<'_>, standing: &Standing<'_>| bring_about(run, operator, standing, &starting).await;
        let converged = Box::pin(Standing::during(run, operator, state, Selection::Apps(&apps), bringing)).await?;
        self.settle(heartbeat, starting, converged).map(|()| true)
    }

    fn settle(&mut self, heartbeat: Duration, processes: impl IntoIterator<Item = ProcessReference>, Converged { waiting, failed, .. }: Converged) -> Result<(), DeploymentError> {
        let goes_on = |process: &ProcessReference| matches!(waiting.get(process), Some(Waiting::Starting { .. } | Waiting::Claimed(_)));
        self.followed.extend(processes.into_iter().filter(|process| !goes_on(process)).map(|process| (process, Instant::now() + heartbeat)));
        DeploymentError::all(failed.into_iter().map(|(process, error)| error.at(Address::from(&process))))
    }

    // --- [MEMBERS]

    async fn offer(&mut self, Turn { run, operator, named, .. }: &Turn<'_>, state: &Snapshot, pool: &MachinePool, is_short: bool) -> Result<(), DeploymentError> {
        let is_concerned = |member: &&Machine| match state.availability(member) {
            Availability::Absent => is_short,
            Availability::Ordered { .. } => true,
            _ => false,
        };
        let is_fresh = self.offers.get(&pool.id).is_some_and(|(at, _)| at.elapsed() < OFFER_LIFETIME);
        let Some(member) = members(named, pool).filter(|_| !is_fresh).find(is_concerned) else { return Ok(()) };
        let offering = run.bounded(async || Ok::<_, DeploymentError>(operator.supplier_accounts().await?.offering(member, named, Timestamp::now()).await?)).await?;
        self.offers.extend(offering.map(|offering| (pool.id.clone(), (Instant::now(), offering))));
        Ok(())
    }

    async fn keep(&mut self, turn: &Turn<'_>, state: &Snapshot, pool: &MachinePool) -> Result<(), DeploymentError> {
        let Turn { run, operator, named, heartbeat, .. } = *turn;
        let (now, least) = (Timestamp::now(), usize::from(pool.min));
        let stabilization = SignedDuration::try_from(Duration::from(pool.stabilization)).unwrap_or(SignedDuration::MAX);
        let members = members(named, pool).map(|machine| Member::of(named, state, machine)).collect_vec();
        let (wanted, others): (Vec<_>, Vec<_>) = members.iter().partition(|member| member.is_wanted());
        let kept = wanted.len() + others.iter().filter(|member| member.place.is_kept()).count();

        let returning = others.iter().filter(|member| member.place == Place::Retiring).take(least.saturating_sub(kept)).collect_vec();
        let missing = least.saturating_sub(kept + returning.len());
        let ordering = wanted.iter().filter(|member| member.place == Place::Absent).count();
        let affordable = if missing == 0 { 0 } else { self.affordable(turn, state, pool).await?.saturating_sub(ordering) };
        let ordered = others.iter().filter(|member| member.place == Place::Absent).take(missing.min(affordable)).collect_vec();
        self.report(pool, (kept + returning.len() + ordered.len(), least));
        let leaving = others.iter().filter(|member| member.may_leave(stabilization, now)).sorted_by_key(|member| member.idle_since).take(kept.saturating_sub(least)).collect_vec();

        self.requested.retain(|_, until| *until > Instant::now());
        let joining = wanted.iter().chain(returning).chain(ordered).map(|member| (member, Wanted::Member));
        let requests = joining.chain(leaving.into_iter().map(|member| (member, Wanted::Gone))).filter(|(member, _)| !self.requested.contains_key(&member.machine.id)).collect_vec();
        let mut failures = Vec::new();
        for (Member { machine, .. }, wanted) in requests {
            let answer = machines::request(operator, machine, wanted).await;
            self.requested.insert(machine.id.clone(), Instant::now() + heartbeat);
            self.offers.remove(&pool.id);
            match answer {
                Ok(Vacancy::Ready) => tracing::info!(machine = %machine.id, ?wanted, "asked for a change of a pool"),
                Ok(Vacancy::Waiting { reason }) => tracing::debug!(machine = %machine.id, ?wanted, reason, "asks again later for a change of a pool"),
                Err(failure) => failures.push(failure.at(&machine.id)),
            }
        }
        for Member { machine, .. } in members.iter().filter(|member| member.is_misjudged()) {
            if !self.requested.contains_key(&machine.id) {
                self.requested.insert(machine.id.clone(), Instant::now() + heartbeat);
                failures.extend(rest(run, operator, machine).await.err());
            }
        }
        DeploymentError::all(failures)
    }

    async fn affordable(&mut self, turn: &Turn<'_>, state: &Snapshot, pool: &MachinePool) -> Result<usize, DeploymentError> {
        let Some(spend) = pool.spend else { return Ok(usize::MAX) };
        self.offer(turn, state, pool, true).await?;
        let billed = members(turn.named, pool).filter(|member| state.availability(member) != Availability::Absent).count();
        let allowed = self.offers.get(&pool.id).and_then(|(_, offering)| offering.rate().ok()?.count_within(spend));
        Ok(allowed.map_or(0, |allowed| usize::try_from(allowed).unwrap_or(usize::MAX).saturating_sub(billed)))
    }

    fn report(&mut self, pool: &MachinePool, (placed, desired): (usize, usize)) {
        let address = Address::from(&pool.id);
        let former = self.unmet.remove(&address);
        if let Some(spend) = pool.spend.filter(|_| placed < desired) {
            let allowed = self.offers.get(&pool.id).and_then(|(_, offering)| offering.rate().ok()?.count_within(spend));
            let limit = match allowed {
                Some(allowed) => PlacementConflict::Spend { pool: pool.id.clone(), members: usize::try_from(allowed).unwrap_or(usize::MAX) },
                None => PlacementConflict::Unpriced { pool: pool.id.clone(), machine: pool.id.name().clone(), currency: spend.currency().to_string() },
            };
            let since = former.map_or_else(Timestamp::now, |former| former.since);
            self.unmet.insert(address, UnmetDemand { since, copies: Unmet { desired, placed, limits: vec![limit] } });
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn bring_about(run: &Run, operator: &Operator<'_>, standing: &Standing<'_>, processes: &BTreeSet<ProcessReference>) -> Result<Converged, DeploymentError> {
    let converged = copies::converge(run, operator, standing, processes).await?;
    let Converged { failed: unreaped, .. } = copies::reap(run, operator, standing, processes).await?;
    Ok(Converged { failed: converged.failed.into_iter().chain(unreaped).collect(), ..converged })
}

async fn rest(run: &Run, operator: &Operator<'_>, member: &Machine) -> Result<(), DeploymentError> {
    let resting = async |claim: &Claim| {
        let is_needed = is_needed(&*claim.current().await?, member);
        let recording = claim.update(|next| {
            let condition = next.conditions.entry(member.id.clone()).or_default();
            condition.idle_since = if is_needed { None } else { condition.idle_since.or_else(|| Some(Timestamp::now())) };
            Ok::<_, DeploymentError>(())
        });
        recording.await
    };
    let scope = Scope::write([Address::from(&member.id).operation()]);
    match operator.claimed(run, scope, format_args!("record since when nothing needs {}", member.id), resting).await {
        Err(DeploymentError::Store(StateFailure::Held { .. })) => Ok(()),
        rested => rested,
    }
}

fn members<'named>(named: &'named Environment, pool: &MachinePool) -> impl Iterator<Item = &'named Machine> { named.machines.iter().filter(move |machine| machine.pool.as_ref() == Some(&pool.id)) }

pub(crate) fn is_needed(state: &Snapshot, member: &Machine) -> bool {
    let on = ComputeTarget::from(member.id.clone());
    let own_proxy = reverse_proxy(Some(member.id.name()), |engine| engine).address();
    let holds_other = || standing(state, &member.id).any(|workload| workload != own_proxy) || state.volumes.local_to(member.id.name()).next().is_some() || state.entrance(&member.id).is_some();
    let is_visited = || state.backends().contains_key(&on);
    let is_changing = || state.record(&Address::from(&member.id).operation()).and_then(Record::open).is_some();
    state.replicas.values().any(|replicas| replicas.stands_on(&on)) || holds_other() || is_visited() || is_changing()
}
