use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use tokio::time::{Instant, timeout};
use zirbana::declaration::Lookup;
use zirbana::hosting::{Replicas, Workload};
use zirbana::machine::{Machine, MachinePool};
use zirbana::quantities;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_compute::offers::Offering;
use zirbana_placement::PlacementConflict;
use zirbana_placement::scheduling::Unmet;
use zirbana_rollouts::autoscaling::{Autoscaler, Desired, Policy, Target};
use zirbana_ssh::{Client, Pool};
use zirbana_state::{Scope, StateFailure};

use crate::DeploymentError;
use crate::application::copies::{Converged, Waiting};
use crate::host::{Server, each};
use crate::observation::collection;
use crate::observation::load::QueueHistory;
use crate::operator::{Claimed, Operator};
use crate::releases::fleet::{Fleet, Selection};
use crate::releases::machines::Wanted;
use crate::state::Snapshot;
use crate::state::availability::{Availability, Cause, Vacancy};
use crate::state::controllers::UnmetDemand;

// --- [VALUES] --------------------------------------------------------------------------

const COUNTED_JOBS: NonZero<u32> = NonZero::new(10_000).unwrap();
const OFFER_LIFETIME: Duration = Duration::from_mins(5);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TURNS]

#[derive(derive_more::Deref)]
struct Turn<'run> {
    #[deref(forward)]
    operator: &'run Operator<'run>,
    state: &'run Snapshot,
    waiting: BTreeSet<Address>,
    heartbeat: Duration,
}

impl Turn<'_> {
    fn is_waiting(&self, process: &ProcessReference) -> bool { self.waiting.iter().any(|workload| workload.contains(&Address::from(process))) }
}

// --- [DEMAND]

struct Count {
    policy: Policy<quantities::Duration>,
    autoscaler: Autoscaler,
    settled: Option<Instant> = None,
}

#[derive(Clone, PartialEq, Eq)]
struct Demand {
    desired: BTreeMap<ProcessReference, Desired>,
    counted: BTreeSet<Address>,
    machines: BTreeSet<Id<{ Kind::Machine }>>,
    is_short: bool,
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

struct Member<'run> {
    machine: &'run Machine,
    place: Place,
    is_reserved: bool,
    is_placed: bool,
    is_needed: bool,
    idle_since: Option<Timestamp>,
}

impl<'run> Member<'run> {
    fn of(turn: &Turn<'run>, machine: &'run Machine) -> Self {
        let state = turn.state;
        let place = match state.availability(machine) {
            _ if state.is_given_back(&machine.id) => Place::Leaving,
            Availability::Absent => Place::Absent,
            Availability::Ordered { .. } => Place::Ordered,
            Availability::Active => Place::Serving,
            Availability::Cordoned { cause: Cause::Retirement, .. } => Place::Retiring,
            Availability::Cordoned { .. } => Place::Interrupted,
            Availability::Lost { .. } if turn.environment.recovery.automatic().is_some() => Place::Interrupted,
            Availability::Lost { .. } | Availability::Off { .. } => Place::Leaving,
        };
        Self {
            machine,
            place,
            is_reserved: turn.environment.builds.reserves(machine),
            is_placed: state.replicas.values().any(|replicas| replicas.places.contains_key(&machine.id.clone().into())),
            is_needed: state.needs(machine),
            idle_since: state.condition(machine.id.name()).and_then(|condition| condition.idle_since),
        }
    }

    fn is_wanted(&self) -> bool { self.is_placed && (self.place == Place::Retiring || self.place == Place::Absent && !self.is_reserved) }

    fn may_leave(&self, stabilization: Duration, now: Timestamp) -> bool {
        match self.place {
            Place::Ordered => !self.is_placed && !self.is_reserved,
            Place::Serving => !self.is_needed && self.idle_since.is_some_and(|since| Duration::try_from(now.duration_since(since)).is_ok_and(|idle| idle >= stabilization)),
            Place::Absent | Place::Retiring | Place::Interrupted | Place::Leaving => false,
        }
    }

    fn is_misjudged(&self) -> bool { self.place == Place::Serving && self.is_needed == self.idle_since.is_some() }
}

struct Membership<'run> {
    joining: Vec<&'run Machine>,
    leaving: Vec<&'run Machine>,
    vacant: Vec<&'run Machine>,
    missing: usize,
    billed: usize,
}

impl<'run> Membership<'run> {
    fn new(pool: &MachinePool, members: &[Member<'run>], now: Timestamp) -> Self {
        let least = usize::from(pool.min);
        let (wanted, others): (Vec<_>, Vec<_>) = members.iter().partition(|member| member.is_wanted());
        let kept = wanted.len() + others.iter().filter(|member| matches!(member.place, Place::Ordered | Place::Serving | Place::Interrupted)).count();
        let at = |place: Place| others.iter().filter(move |member| member.place == place).map(|member| member.machine);
        let returning = at(Place::Retiring).take(least.saturating_sub(kept)).collect_vec();
        let leaving = others.iter().filter(|member| member.may_leave(pool.stabilization.into(), now)).sorted_by_key(|member| member.idle_since).take(kept.saturating_sub(least));
        let missing = least.saturating_sub(kept + returning.len());
        Self {
            joining: wanted.iter().map(|member| member.machine).chain(returning).collect(),
            leaving: leaving.map(|member| member.machine).collect(),
            vacant: at(Place::Absent).collect(),
            missing,
            billed: members.iter().filter(|member| member.place != Place::Absent || member.is_wanted()).count(),
        }
    }
}

// --- [SCALERS]

#[derive(Default)]
pub(super) struct Scaler {
    connections: Pool<Server>,
    clients: BTreeMap<Id<{ Kind::Machine }>, Client>,
    counts: BTreeMap<ProcessReference, Count>,
    queues: BTreeMap<Id<{ Kind::App }>, QueueHistory>,
    measured: Option<Instant>,
    offers: BTreeMap<Id<{ Kind::MachinePool }>, (Instant, Offering)>,
    asked: Option<(Instant, Demand)>,
    solved: Option<Instant>,
    requested: BTreeMap<Id<{ Kind::Machine }>, Instant>,
    pub(super) unmet: BTreeMap<Address, UnmetDemand>,
}

impl Scaler {
    pub(super) async fn advance(&mut self, operator: &Operator<'_>, state: &Snapshot, lease: Duration) -> Result<(), DeploymentError> {
        if state.is_stopped() {
            *self = Self::default();
            return Ok(());
        }
        let run = operator.run.over(&self.connections).within(lease.try_into().ok());
        let (operator, pools) = (&operator.with_run(&run), &operator.environment.machine_pools);
        let turn = Turn { operator, state, waiting: operator.waiting_writers(state)?, heartbeat: lease / 6 };

        let mut failures = self.count(&turn).await;
        let demand = self.demand(&turn);
        self.unmet.retain(|short, _| demand.counted.contains(short) || pools.iter().any(|pool| Address::from(&pool.id) == *short));
        let is_open = self.asked.as_ref().is_none_or(|(until, asked)| *asked != demand || *until <= Instant::now());
        let acted = if is_open && !demand.desired.is_empty() { self.place(&turn, demand).await.map(|()| true) } else { self.follow(&turn).await };
        let has_acted = *acted.as_ref().unwrap_or(&true);
        failures.extend(acted.err());
        let current = OptionFuture::from((has_acted && !pools.is_empty()).then(|| operator.state())).await.transpose()?;
        let turn = Turn { state: current.as_ref().unwrap_or(state), ..turn };
        for pool in pools {
            failures.extend(self.keep(&turn, pool).await.err());
        }
        DeploymentError::all(failures)
    }

    // --- [COUNTS]

    async fn count(&mut self, turn: &Turn<'_>) -> Vec<DeploymentError> {
        let ranges = turn.state.replicas.keys().filter_map(|workload| {
            let process = ProcessReference::try_from(workload).ok().filter(|process| !turn.is_waiting(process))?;
            turn.document.apps.find(process.app.name())?.process(&process.process)?;
            let Replicas::Autoscale(policy) = &turn.environment.rule(&Workload::from(&process))?.replicas else { return None };
            Some((process, policy))
        });
        let ranges = ranges.collect::<BTreeMap<_, _>>();
        let unread = self.read_queues(turn, &ranges).await;

        let period = collection::period(turn.environment);
        let is_due = !ranges.is_empty() && self.measured.is_none_or(|at| at.elapsed() >= period);
        let usage = OptionFuture::from(is_due.then(|| timeout(period, turn.usage(turn.state)))).await;
        self.measured = if is_due { Some(Instant::now()) } else { self.measured };
        let (usage, now) = (usage.and_then(Result::ok).unwrap_or_default(), Timestamp::now());
        let counts = ranges.into_iter().map(|(process, policy)| {
            let address = Address::from(&process);
            let load = usage.load(turn.state, &address, self.queues.get(&process.app).and_then(|history| history.backlogs(&address)));
            let count = self.counts.remove(&process).filter(|count| count.policy == *policy).unwrap_or_else(|| {
                let recorded = turn.state.replicas.get(&address).map(|replicas| replicas.desired);
                Count { policy: policy.clone(), autoscaler: Autoscaler::new(policy, recorded, load.serving, now), .. }
            });
            (process, Count { autoscaler: count.autoscaler.advance(&load, now), ..count })
        });
        self.counts = counts.collect();
        unread
    }

    async fn read_queues(&mut self, turn: &Turn<'_>, ranges: &BTreeMap<ProcessReference, &Policy<quantities::Duration>>) -> Vec<DeploymentError> {
        let follows_queue = |policy: &Policy<quantities::Duration>| policy.targets().iter().any(|target| matches!(target, Target::QueueAge(_)));
        let followers = ranges.iter().filter(|(_, policy)| follows_queue(policy)).map(|(process, _)| process.app.clone()).collect::<BTreeSet<_>>();
        self.queues.retain(|app, _| followers.contains(app));
        followers.into_iter().for_each(|app| _ = self.queues.entry(app).or_default());
        let reading = self.queues.iter_mut().filter_map(|(app, history)| Some((turn.document.apps.find(app.name())?, history)));
        let read = join_all(reading.map(async |(app, history)| history.read(turn.operator, turn.state, app, COUNTED_JOBS).await)).await;

        let servers = self.queues.values().flat_map(|history| history.servers(turn.state)).collect::<BTreeSet<_>>();
        self.clients.retain(|machine, _| servers.contains(machine));
        let servers = turn.environment.machines.iter().filter(|machine| servers.contains(&machine.id));
        let reached = each(servers, turn.run.parallel, async |machine| Some((machine.id.clone(), turn.client(machine, turn.state).await.ok()?))).await;
        self.clients.extend(reached.into_iter().flatten());
        read.into_iter().filter_map(Result::err).collect()
    }

    fn demand(&mut self, turn: &Turn<'_>) -> Demand {
        let (state, environment) = (turn.state, turn.environment);
        let is_standing = |on: &ComputeTarget| on.try_as_machine_ref().is_none_or(|machine| !state.is_down(machine.name()) && !state.is_given_back(machine));
        let counted = self.counts.iter().filter_map(|(process, count)| {
            let (replicas, desired) = (state.replicas.get(&Address::from(process))?, count.autoscaler.desired());
            let placed = replicas.places.iter().filter(|(on, _)| is_standing(on)).map(|(_, copies)| copies).sum::<usize>();
            let is_met = replicas.desired.copies == desired.copies && placed == desired.copies;
            (!is_met).then(|| (process.clone(), (replicas.desired.copies, placed, desired)))
        });
        let counted = counted.collect::<BTreeMap<_, _>>();
        let is_falling = counted.values().any(|(recorded, _, desired)| desired.copies < *recorded);
        let solved = *self.solved.get_or_insert_with(Instant::now);
        let extra = environment.machine_pools.iter().filter(|pool| is_falling || solved.elapsed() >= Duration::from(pool.stabilization)).flat_map(|pool| {
            let serving = environment.pool_members(&pool.id).filter(|member| state.availability(member).accepts_work()).collect_vec();
            if serving.len() > usize::from(pool.min) { serving } else { Vec::new() }
        });
        let extra = extra.map(|member| ComputeTarget::from(member.id.clone())).collect_vec();
        let leaving = state.replicas.iter().filter(|(_, replicas)| extra.iter().any(|on| replicas.places.contains_key(on))).filter_map(|(workload, replicas)| {
            let process = ProcessReference::try_from(workload).ok().filter(|process| !turn.is_waiting(process))?;
            let desired = self.counts.get(&process).map_or(replicas.desired, |count| count.autoscaler.desired());
            Some((process, desired))
        });
        Demand {
            desired: leaving.chain(counted.iter().map(|(process, (.., desired))| (process.clone(), *desired))).collect(),
            counted: counted.keys().map(Address::from).collect(),
            machines: environment.machines.iter().filter(|machine| state.availability(machine).accepts_work()).map(|machine| machine.id.clone()).collect(),
            is_short: counted.values().any(|(_, placed, desired)| *placed < desired.copies),
        }
    }

    // --- [COPIES]

    async fn place(&mut self, turn: &Turn<'_>, demand: Demand) -> Result<(), DeploymentError> {
        let (state, environment, began) = (turn.state, turn.environment, Instant::now());
        self.asked = Some((began + turn.heartbeat, demand.clone()));
        let mut unoffered = Vec::new();
        let open = environment.machine_pools.iter().filter(|pool| !environment.pool_members(&pool.id).any(|member| environment.builds.reserves(member))).collect_vec();
        for pool in &open {
            let is_awaited = || environment.pool_members(&pool.id).any(|member| matches!(state.availability(member), Availability::Ordered { .. }));
            match self.offer(turn, pool, demand.is_short).await {
                Err(failure) if is_awaited() && !self.offers.contains_key(&pool.id) => return Err(failure),
                offered => unoffered.extend(offered.err()),
            }
        }
        let offers = open.into_iter().filter_map(|pool| Some((pool.id.clone(), self.offers.get(&pool.id)?.1.clone()))).collect();
        let settling = async |fleet: &Fleet<'_>| {
            let converged = if fleet.moves.is_empty() { Converged::default() } else { fleet.settle(&fleet.processes).await? };
            Ok::<_, DeploymentError>((fleet.unmet.clone(), converged))
        };
        let (unmet, converged) = Box::pin(turn.fleet(state, Selection::Counts { desired: &demand.desired, offers: &offers }, settling)).await?;
        if !converged.waiting.is_empty() && converged.waiting.values().all(|waiting| matches!(waiting, Waiting::Claimed(_))) {
            self.asked.iter_mut().for_each(|(until, _)| *until = Instant::now() + began.elapsed());
            return DeploymentError::all(unoffered);
        }
        let now = Timestamp::now();
        let short = unmet.into_iter().filter(|(process, _)| demand.counted.contains(process)).map(|(process, copies)| {
            let since = self.unmet.get(&process).map_or(now, |former| former.since);
            (process, UnmetDemand { since, copies })
        });
        let short = short.collect::<Vec<_>>();
        self.unmet.retain(|short, _| short.kind() == Kind::MachinePool);
        self.unmet.extend(short);
        self.solved = Some(Instant::now());
        let settled = self.settle(turn.heartbeat, demand.desired.keys(), converged);
        DeploymentError::all(unoffered.into_iter().chain(settled.err()))
    }

    async fn follow(&mut self, turn: &Turn<'_>) -> Result<bool, DeploymentError> {
        let is_settled = |count: &Count| count.settled.is_some_and(|until| until > Instant::now());
        let starting = self.counts.iter().filter(|(process, count)| !is_settled(count) && turn.state.is_starting(process)).map(|(process, _)| process.clone()).collect::<BTreeSet<_>>();
        if starting.is_empty() {
            return Ok(false);
        }
        let converged = Box::pin(turn.converge_copies(turn.state, &starting)).await?;
        self.settle(turn.heartbeat, &starting, converged).map(|()| true)
    }

    fn settle<'process>(
        &mut self,
        heartbeat: Duration,
        processes: impl IntoIterator<Item = &'process ProcessReference>,
        Converged { waiting, failures, .. }: Converged,
    ) -> Result<(), DeploymentError> {
        for process in processes {
            if let Some(count) = self.counts.get_mut(process)
                && !matches!(waiting.get(process), Some(Waiting::Starting { .. } | Waiting::Claimed(_)))
            {
                count.settled = Some(Instant::now() + heartbeat);
            }
        }
        DeploymentError::all(failures)
    }

    // --- [MEMBERS]

    async fn keep(&mut self, turn: &Turn<'_>, pool: &MachinePool) -> Result<(), DeploymentError> {
        let members = turn.environment.pool_members(&pool.id).map(|machine| Member::of(turn, machine)).collect_vec();
        let Membership { joining, leaving, vacant, missing, billed } = Membership::new(pool, &members, Timestamp::now());
        let affordable = if missing > 0 && pool.spend.is_some() {
            self.offer(turn, pool, true).await?;
            self.allowed(pool).map_or(0, |allowed| allowed.saturating_sub(billed))
        } else {
            usize::MAX
        };
        let ordered = vacant.into_iter().take(missing.min(affordable)).collect_vec();
        self.report(pool, missing - ordered.len());

        self.requested.retain(|_, until| *until > Instant::now());
        let joining = joining.into_iter().chain(ordered).map(|machine| (machine, Some(Wanted::Member)));
        let misjudged = members.iter().filter(|member| member.is_misjudged()).map(|member| (member.machine, None));
        let mut failures = Vec::new();
        for (machine, wanted) in chain!(joining, leaving.into_iter().map(|machine| (machine, Some(Wanted::Gone))), misjudged) {
            if self.requested.contains_key(&machine.id) {
                continue;
            }
            self.requested.insert(machine.id.clone(), Instant::now() + turn.heartbeat);
            let Some(wanted) = wanted else {
                failures.extend(turn.rest_machine(machine).await.err());
                continue;
            };
            self.offers.remove(&pool.id);
            match turn.request_machine(machine, wanted).await {
                Ok(Vacancy::Ready) => tracing::info!(machine = %machine.id, ?wanted, "asked for a change of a pool"),
                Ok(Vacancy::Waiting { reason }) => tracing::debug!(machine = %machine.id, ?wanted, reason, "asks again later for a change of a pool"),
                Err(failure) => failures.push(failure.at(&machine.id)),
            }
        }
        DeploymentError::all(failures)
    }

    async fn offer(&mut self, turn: &Turn<'_>, pool: &MachinePool, is_short: bool) -> Result<(), DeploymentError> {
        let is_concerned = |member: &&Machine| match turn.state.availability(member) {
            Availability::Absent => is_short,
            Availability::Ordered { .. } => true,
            Availability::Active | Availability::Cordoned { .. } | Availability::Off { .. } | Availability::Lost { .. } => false,
        };
        let is_fresh = self.offers.get(&pool.id).is_some_and(|(at, _)| at.elapsed() < OFFER_LIFETIME);
        let Some(member) = turn.environment.pool_members(&pool.id).filter(|_| !is_fresh).find(is_concerned) else { return Ok(()) };
        let offering = turn.run.bounded(async || Ok::<_, DeploymentError>(turn.accounts.offering(member, turn.environment, Timestamp::now()).await?)).await?;
        self.offers.extend(offering.map(|offering| (pool.id.clone(), (Instant::now(), offering))));
        Ok(())
    }

    fn allowed(&self, pool: &MachinePool) -> Option<usize> {
        let (_, offering) = self.offers.get(&pool.id)?;
        Some(usize::try_from(offering.rate().ok()?.count_within(pool.spend?)?).unwrap_or(usize::MAX))
    }

    fn report(&mut self, pool: &MachinePool, short: usize) {
        let (address, least) = (Address::from(&pool.id), usize::from(pool.min));
        let former = self.unmet.remove(&address);
        if let Some(spend) = pool.spend.filter(|_| short > 0) {
            let limit = match self.allowed(pool) {
                Some(members) => PlacementConflict::Spend { pool: pool.id.clone(), members },
                None => PlacementConflict::Unpriced { pool: pool.id.clone(), machine: pool.id.name().clone(), currency: spend.currency().to_string() },
            };
            let since = former.map_or_else(Timestamp::now, |former| former.since);
            self.unmet.insert(address, UnmetDemand { since, copies: Unmet { desired: least, placed: least - short, limits: vec![limit] } });
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    async fn rest_machine(&self, member: &Machine) -> Result<(), DeploymentError> {
        let resting = async |claimed: &Claimed<'_>| {
            let is_needed = claimed.claim.current().await?.needs(member);
            let recording = claimed.claim.update(|next| {
                let condition = next.conditions.entry(member.id.clone()).or_default();
                condition.idle_since = if is_needed { None } else { condition.idle_since.or_else(|| Some(Timestamp::now())) };
                Ok::<_, DeploymentError>(())
            });
            recording.await
        };
        let scope = Scope::write([Address::from(&member.id).operation()]);
        match self.claimed(scope, format_args!("record since when nothing needs {}", member.id), resting).await {
            Err(DeploymentError::Store(StateFailure::Held { .. })) => Ok(()),
            rested => rested,
        }
    }
}
