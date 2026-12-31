use core::convert::identity;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use itertools::Itertools;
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
use zirbana_state::Scope;

use crate::DeploymentError;
use crate::application::copies::{Awaited, Converged};
use crate::host::{Server, each};
use crate::observation::collection;
use crate::observation::load::{QueueHistory, Usage};
use crate::operator::{Claimed, Operator};
use crate::releases::fleet::{Fleet, Selection};
use crate::releases::machines::MachineRequest;
use crate::state::Snapshot;
use crate::state::availability::{Availability, Cause};
use crate::state::controllers::UnmetDemand;
use crate::state::work::lifecycle::{MachineAddition, MachineChange};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Standing {
    Vacant,
    Wanted,
    Retiring,
    Spare(Option<Timestamp>),
    Kept,
    Misjudged,
    Gone,
}

struct Member<'run> {
    machine: &'run Machine,
    standing: Standing,
    change: MachineRequest,
}

impl<'run> Member<'run> {
    fn of(turn: &Turn<'run>, pool: &MachinePool, machine: &'run Machine) -> Self {
        let (state, target) = (turn.state, turn.state.target(machine));
        let is_placed = state.replicas.values().any(|replicas| replicas.places.contains_key(&machine.id.clone().into()));
        let is_reserved = turn.environment.builds.reserves(machine);
        let is_called_back = state.machine_operation(machine.id.name()).is_some_and(|open| open.request.withdrawal().is_some());
        let is_idle = |since| Duration::try_from(Timestamp::now().duration_since(since)).is_ok_and(|idle| idle >= Duration::from(pool.stabilization));
        let (standing, change) = match &target.availability {
            _ if target.is_given_back() => (Standing::Gone, MachineRequest::Continuation),
            Availability::Absent => (if is_placed && !is_reserved { Standing::Wanted } else { Standing::Vacant }, MachineAddition::Capacity.into()),
            Availability::Ordered { .. } =>
                (if is_placed || is_reserved { Standing::Kept } else { Standing::Spare(None) }, MachineRequest::Withdrawal("nothing needs the machine any more".to_owned())),
            Availability::Cordoned { cause: Cause::Retirement, .. } if !is_called_back =>
                (if is_placed { Standing::Wanted } else { Standing::Retiring }, MachineRequest::Withdrawal("the machine is needed again".to_owned())),
            Availability::Active => {
                let standing = match (state.needs(machine), state.condition(machine.id.name()).idle_since) {
                    (true, Some(_)) | (false, None) => Standing::Misjudged,
                    (false, Some(since)) if is_idle(since) => Standing::Spare(Some(since)),
                    (true, None) | (false, Some(_)) => Standing::Kept,
                };
                (standing, MachineChange::Retirement.into())
            }
            Availability::Lost { .. } if turn.environment.recovery.automatic().is_none() => (Standing::Gone, MachineRequest::Continuation),
            Availability::Off { .. } => (Standing::Gone, MachineRequest::Continuation),
            Availability::Cordoned { .. } | Availability::Lost { .. } => (Standing::Kept, MachineRequest::Continuation),
        };
        Self { machine, standing, change }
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
    pub(super) unmet: BTreeMap<Address, UnmetDemand>,
}

impl Scaler {
    pub(super) async fn advance(&mut self, operator: &Operator<'_>, state: Snapshot, lease: Duration) -> Result<(), DeploymentError> {
        if state.is_stopped() {
            *self = Self::default();
            return Ok(());
        }
        let run = operator.run.over(&self.connections).within(lease.try_into().ok());
        let (operator, pools) = (&operator.with_run(&run), &operator.environment.machine_pools);
        let turn = Turn { operator, state: &state, waiting: operator.waiting_writers(&state)?, heartbeat: lease / 6 };

        let mut failures = self.count(&turn).await;
        let demand = self.demand(&turn);
        self.unmet.retain(|short, _| demand.counted.contains(short) || pools.iter().any(|pool| Address::from(&pool.id) == *short));
        let is_open = self.asked.as_ref().is_none_or(|(until, asked)| *asked != demand || *until <= Instant::now());
        let acted = if is_open && !demand.desired.is_empty() { self.place(&turn, demand).await.map(|()| true) } else { self.follow(&turn).await };
        let has_acted = *acted.as_ref().unwrap_or(&true);
        failures.extend(acted.err());
        let Turn { waiting, heartbeat, .. } = turn;
        let state = if has_acted { operator.state().await? } else { state };
        let turn = Turn { operator, state: &state, waiting, heartbeat };
        for pool in pools {
            failures.extend(self.keep(&turn, pool).await.err());
        }
        DeploymentError::all(failures)
    }

    // --- [COUNTS]

    async fn count(&mut self, turn: &Turn<'_>) -> Vec<DeploymentError> {
        let ranges = turn.state.processes().filter(|(process, _)| !turn.is_waiting(process)).filter_map(|(process, _)| {
            turn.document.process(&process)?;
            let Replicas::Autoscale(policy) = &turn.environment.rule(&Workload::from(&process))?.replicas else { return None };
            Some((process, policy))
        });
        let ranges = ranges.collect::<BTreeMap<_, _>>();
        let unread = self.read_queues(turn, &ranges).await;

        let period = collection::period(turn.environment);
        let measured = self.measured.filter(|at| at.elapsed() < period);
        let usage = if measured.is_some() { Usage::default() } else { timeout(period, turn.usage(turn.state, &ranges)).await.unwrap_or_default() };
        self.measured = measured.or_else(|| Some(Instant::now()));
        let now = Timestamp::now();
        let counts = ranges.into_iter().filter_map(|(process, policy)| {
            let address = Address::from(&process);
            let load = usage.load(turn.state, &address, self.queues.get(&process.app).and_then(|history| history.backlogs(&address)));
            let recorded = || Some(Count { autoscaler: Autoscaler::new(turn.state.replicas.get(&address)?.desired, now), .. });
            let count = self.counts.remove(&process).or_else(recorded)?;
            Some((process, Count { autoscaler: count.autoscaler.advance(policy, &load, now), ..count }))
        });
        self.counts = counts.collect();
        unread
    }

    async fn read_queues(&mut self, turn: &Turn<'_>, ranges: &BTreeMap<ProcessReference, &Policy<quantities::Duration>>) -> Vec<DeploymentError> {
        let follows_queue = |policy: &Policy<quantities::Duration>| policy.targets().iter().any(|target| matches!(target, Target::QueueAge(_)));
        let followers = ranges.iter().filter(|(_, policy)| follows_queue(policy)).map(|(process, _)| process.app.clone()).collect::<BTreeSet<_>>();
        self.queues.retain(|app, _| followers.contains(app));
        followers.into_iter().for_each(|app| _ = self.queues.entry(app).or_default());
        let reading = self.queues.iter_mut().filter_map(|(app, history)| Some((turn.document.apps.find(app)?, history)));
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
        let is_standing = |on: &ComputeTarget| {
            let target = state.target(on);
            !target.is_down() && !target.is_given_back()
        };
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
            let serving = environment.pool_members(&pool.id).filter(|member| state.target(*member).accepts_work()).collect_vec();
            if serving.len() > usize::from(pool.min) { serving } else { Vec::new() }
        });
        let extra = extra.map(|member| ComputeTarget::from(member.id.clone())).collect_vec();
        let leaving = state.processes().filter(|(process, replicas)| extra.iter().any(|on| replicas.places.contains_key(on)) && !turn.is_waiting(process));
        let leaving = leaving.map(|(process, replicas)| {
            let desired = self.counts.get(&process).map_or(replicas.desired, |count| count.autoscaler.desired());
            (process, desired)
        });
        Demand {
            desired: leaving.chain(counted.iter().map(|(process, (.., desired))| (process.clone(), *desired))).collect(),
            counted: counted.keys().map(Address::from).collect(),
            machines: environment.machines.iter().filter(|machine| state.target(*machine).accepts_work()).map(|machine| machine.id.clone()).collect(),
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
            let has = |is: fn(&Availability) -> bool| environment.pool_members(&pool.id).any(|member| is(&state.target(member).availability));
            let is_awaited = has(|availability| matches!(availability, Availability::Ordered { .. }));
            if is_awaited || demand.is_short && has(|availability| *availability == Availability::Absent) {
                match self.offer(turn, pool).await {
                    Err(failure) if is_awaited && !self.offers.contains_key(&pool.id) => return Err(failure),
                    offered => unoffered.extend(offered.err()),
                }
            }
        }
        let offers = open.into_iter().filter_map(|pool| Some((pool.id.clone(), self.offers.get(&pool.id)?.1.clone()))).collect();
        let settling = async |fleet: &Fleet<'_>| {
            let converged = if fleet.moves.is_empty() { Converged::default() } else { fleet.settle(&fleet.processes).await? };
            Ok::<_, DeploymentError>((fleet.unmet.clone(), converged))
        };
        let (unmet, converged) = Box::pin(turn.fleet(state, Selection::Counts { desired: &demand.desired, offers: &offers }, settling)).await?;
        if !converged.waiting.is_empty() && converged.waiting.values().all(|waiting| waiting.awaited == Awaited::Holder) {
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
        let is_starting = |process: &ProcessReference| turn.state.process(process).is_some_and(|process| process.is_starting());
        let starting = self.counts.iter().filter(|(process, count)| !is_settled(count) && is_starting(process)).map(|(process, _)| process.clone()).collect::<BTreeSet<_>>();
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
                && waiting.get(process).is_none_or(|waiting| waiting.awaited > Awaited::Time)
            {
                count.settled = Some(Instant::now() + heartbeat);
            }
        }
        DeploymentError::all(failures)
    }

    // --- [MEMBERS]

    async fn keep(&mut self, turn: &Turn<'_>, pool: &MachinePool) -> Result<(), DeploymentError> {
        let members = turn.environment.pool_members(&pool.id).map(|machine| Member::of(turn, pool, machine)).collect_vec();
        let at = |is_at: fn(Standing) -> bool| members.iter().filter(move |member| is_at(member.standing));
        let (least, kept) = (usize::from(pool.min), at(|standing| matches!(standing, Standing::Wanted | Standing::Spare(_) | Standing::Kept | Standing::Misjudged)).count());
        let (missing, retiring) = (least.saturating_sub(kept), || at(|standing| standing == Standing::Retiring));
        let limit = match pool.spend.filter(|_| missing > retiring().count()) {
            Some(spend) => {
                self.offer(turn, pool).await?;
                let allowed = self.offers.get(&pool.id).and_then(|(_, offering)| offering.cost().ok()?.count_within(spend));
                let unpriced = || PlacementConflict::Unpriced { pool: pool.id.clone(), machine: pool.id.name().clone(), currency: spend.currency };
                Some(allowed.map(|members| usize::try_from(members).unwrap_or(usize::MAX)).ok_or_else(unpriced))
            }
            None => None,
        };
        let billed = at(|standing| standing != Standing::Vacant).count();
        let affordable = limit.as_ref().map_or(usize::MAX, |limit| limit.as_ref().map_or(0, |members| members.saturating_sub(billed)));
        let joining = retiring().chain(at(|standing| standing == Standing::Vacant).take(affordable)).take(missing).collect_vec();

        let (address, placed) = (Address::from(&pool.id), kept + joining.len());
        let former = self.unmet.remove(&address);
        self.unmet.extend(limit.filter(|_| placed < least).map(|limit| {
            let limit = limit.map_or_else(identity, |members| PlacementConflict::Spend { pool: pool.id.clone(), members });
            let since = former.map_or_else(Timestamp::now, |former| former.since);
            (address, UnmetDemand { since, copies: Unmet { desired: least, placed, limits: vec![limit] } })
        }));

        let spare = at(|standing| matches!(standing, Standing::Spare(_))).sorted_by_key(|member| member.standing).take(kept.saturating_sub(least));
        let changing = at(|standing| standing == Standing::Wanted).chain(spare).chain(joining);
        let mut failures = Vec::new();
        for Member { machine, standing, change } in changing.chain(at(|standing| standing == Standing::Misjudged)) {
            let noted = if *standing == Standing::Misjudged {
                turn.rest_machine(machine).await
            } else {
                tracing::info!(machine = %machine.id, ?change, "asks for a change of a pool");
                turn.request_machine(turn.state, machine, change.clone()).await.inspect(|()| drop(self.offers.remove(&pool.id)))
            };
            failures.extend(noted.err().filter(|failure| !failure.is_claimed()).map(|failure| failure.at(&machine.id)));
        }
        DeploymentError::all(failures)
    }

    async fn offer(&mut self, turn: &Turn<'_>, pool: &MachinePool) -> Result<(), DeploymentError> {
        let is_fresh = self.offers.get(&pool.id).is_some_and(|(at, _)| at.elapsed() < OFFER_LIFETIME);
        let Some(member) = turn.environment.pool_members(&pool.id).next().filter(|_| !is_fresh) else { return Ok(()) };
        let offering = turn.run.bounded(async || Ok::<_, DeploymentError>(turn.accounts.offering(member, turn.environment, Timestamp::now()).await?)).await?;
        self.offers.extend(offering.map(|offering| (pool.id.clone(), (Instant::now(), offering))));
        Ok(())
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
            });
            Ok(recording.await?)
        };
        self.claimed(Scope::write([Address::from(&member.id).operation()]), format_args!("record since when nothing needs {}", member.id), resting).await
    }
}
