use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Report;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::HOST_NAME;
use opentelemetry_semantic_conventions::metric::{CONTAINER_CPU_TIME, CONTAINER_MEMORY_WORKING_SET};
use serde_json::Value;
use tokio::time::Instant;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::hosting;
use zirbana::names::Name;
use zirbana::quantities;
use zirbana::reference::{Address, Id, Kind};
use zirbana::resource::queue::Role;
use zirbana_jobs::postgres;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_rollouts::autoscaling::{Backlog, Load, Requests, Target, Worker};
use zirbana_telemetry::storage::{CopyFilter, Query, Sample, SeriesFilter, StoredSeries};

use super::metrics::machine_service;
use super::stores::entrances;
use super::{FRESH_PERIODS, collection};
use crate::DeploymentError;
use crate::errors::both;
use crate::host::Run;
use crate::operator::Operator;
use crate::plan::inventory::each;
use crate::services::postgres::queues::session;
use crate::services::{Administration, RecordSource};
use crate::state::Snapshot;
use crate::state::replicas::{Member, Replicas};
use crate::state::work::continuity::Database;
use crate::state::work::{Resource, databases};

// --- [VALUES] --------------------------------------------------------------------------

const COMPARED_AFTER: Duration = Duration::from_secs(10);
const COMPARED_WITHIN: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [USAGE]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Container {
    host: String,
    name: String,
}

#[derive(Debug, Default)]
pub(crate) struct Usage {
    cpu: Option<BTreeMap<Container, f64>>,
    memory: Option<BTreeMap<Container, f64>>,
    requests: Option<Vec<StoredSeries>>,
    fresh_for: SignedDuration,
}

struct Reader<'run> {
    operator: &'run Operator<'run>,
    named: &'run Environment,
    state: &'run Snapshot,
    period: Duration,
    fresh_for: SignedDuration,
}

impl<'run> Reader<'run> {
    fn query<F>(&self, filter: F) -> Query<F> {
        let origin = machine_service(&self.operator.document.backend, self.named.id.name(), None);
        Query { origin, since: Some(Timestamp::now().saturating_sub(self.fresh_for).unwrap_or(Timestamp::MIN)), limit: Some(NonZero::<u32>::MAX), ..Query::from(filter) }
    }

    fn followed(&self, is_followed: impl Fn(&Target<quantities::Duration>) -> bool) -> Option<Vec<&'run Address>> {
        let ranges = self.named.place.iter().filter_map(|rule| if let hosting::Replicas::Autoscale(policy) = &rule.replicas { Some((rule.workload.declared()?, policy.targets())) } else { None });
        let workloads = ranges.filter(|(_, targets)| targets.into_iter().any(&is_followed)).map(|(workload, _)| workload.segments()).collect_vec();
        let covers = |process: &&Address| workloads.iter().any(|workload| process.segments().starts_with(workload));
        (!workloads.is_empty()).then(|| self.state.replicas.keys().filter(covers).collect())
    }

    async fn copies(&self, processes: &[&Address], metric: &str, measure: fn(&Sample) -> Option<f64>) -> Result<BTreeMap<Container, f64>, DeploymentError> {
        let members = processes.iter().filter_map(|process| self.state.replicas.get(*process)).flat_map(Replicas::serving);
        let observers = members.filter_map(|(_, member)| member.on.try_as_machine_ref()).collect();
        let read = self.operator.ask_stores(self.named, self.state, &observers, self.query(CopyFilter { metric: metric.to_owned() })).await?;
        let copies = read.pages.into_iter().flat_map(|page| page.records).filter_map(|copy| {
            let container = Container { host: copy.service.host?, name: copy.service.container? };
            Some((container, measure(copy.reading.as_ref().filter(|reading| reading.age <= self.fresh_for)?)?))
        });
        Ok(copies.collect())
    }

    async fn utilization(&self, processes: Vec<&Address>, metric: &str, limit: &str, measure: fn(&Sample) -> Option<f64>) -> Result<BTreeMap<Container, f64>, DeploymentError> {
        let (used, limits) = tokio::join!(self.copies(&processes, metric, measure), self.copies(&processes, limit, |reading| reading.value));
        let (used, limits) = both(used, limits)?;
        let parts = used.into_iter().filter_map(|(container, used)| {
            let limit = limits.get(&container).filter(|limit| **limit > 0.0)?;
            Some((container, used / limit))
        });
        Ok(parts.collect())
    }

    async fn requests(&self, processes: Vec<&Address>) -> Result<Vec<StoredSeries>, DeploymentError> {
        let observers = processes.into_iter().flat_map(|process| entrances(self.state, process)).collect();
        let filter = SeriesFilter { metric: Some("route.requests".to_owned()), step: SignedDuration::try_from(self.period).ok() };
        Ok(self.operator.ask_stores(self.named, self.state, &observers, self.query(filter)).await?.pages.into_iter().flat_map(|page| page.records).collect())
    }
}

impl Usage {
    pub(crate) async fn read(operator: &Operator<'_>, named: &Environment, state: &Snapshot) -> Self {
        let period = collection::period(named);
        let fresh_for = SignedDuration::try_from(period.saturating_mul(FRESH_PERIODS)).unwrap_or(SignedDuration::MAX);
        let reader = Reader { operator, named, state, period, fresh_for };
        let cpu = reader.followed(|target| matches!(target, Target::Cpu(_)));
        let cpu = cpu.map(|processes| reader.utilization(processes, CONTAINER_CPU_TIME, "container.cpu.limit", |reading| reading.rate));
        let memory = reader.followed(|target| matches!(target, Target::Memory(_)));
        let memory = memory.map(|processes| reader.utilization(processes, CONTAINER_MEMORY_WORKING_SET, "container.memory.usage.limit", |reading| reading.value));
        let requests = reader.followed(|target| matches!(target, Target::Requests(_))).map(|processes| reader.requests(processes));
        let (cpu, memory, requests) = tokio::join!(OptionFuture::from(cpu), OptionFuture::from(memory), OptionFuture::from(requests));
        Self { cpu: cpu.and_then(measured), memory: memory.and_then(measured), requests: requests.and_then(measured), fresh_for }
    }

    pub(crate) fn load(&self, state: &Snapshot, process: &Address, queues: Option<Vec<Backlog>>) -> Load {
        let stands = |machine: &Id<{ Kind::Machine }>| !state.is_down(machine.name());
        let members = state.replicas.get(process).into_iter().flat_map(Replicas::serving).filter(|(_, member)| member.on.try_as_machine_ref().is_none_or(stands)).collect_vec();
        let of_members = |parts: &BTreeMap<Container, f64>| {
            let used = members.iter().filter_map(|(name, Member { on, .. })| Some((on.try_as_machine_ref()?, *name)));
            used.filter_map(|(machine, name)| parts.get(&Container { host: machine.name().to_string(), name: name.clone() }).copied()).collect()
        };
        let entrances = entrances(state, process).filter(|machine| stands(machine)).map(Id::name).collect::<BTreeSet<_>>();
        Load {
            serving: members.iter().map(|(_, member)| member.copies.count()).sum(),
            cpu: self.cpu.as_ref().map(of_members),
            memory: self.memory.as_ref().map(of_members),
            requests: self.requests.as_ref().filter(|_| !entrances.is_empty()).map(|series| self.requests(series, process, &entrances)),
            queues,
        }
    }

    fn requests(&self, series: &[StoredSeries], process: &Address, entrances: &BTreeSet<&Name>) -> Requests {
        let target = process.to_string();
        let states = |series: &StoredSeries, key: &str, value: &str| series.resource.get(key).and_then(Value::as_str) == Some(value);
        let received = series.iter().filter(|series| states(series, "route.target", &target)).filter_map(|series| {
            let sample = series.samples.last().filter(|sample| sample.age <= self.fresh_for)?;
            Some((*entrances.iter().find(|entrance| states(series, HOST_NAME, entrance.as_ref()))?, sample))
        });
        let newest = received.into_group_map().into_iter().map(|(entrance, samples)| {
            let rates = samples.into_iter().max_set_by_key(|sample| sample.at).into_iter().map(|sample| sample.rate).collect_vec();
            (entrance, (rates.iter().flatten().sum::<f64>(), rates.iter().all(Option::is_some)))
        });
        let newest = newest.collect::<BTreeMap<_, _>>();
        Requests { per_second: newest.values().map(|(rate, _)| rate).sum(), is_complete: entrances.iter().all(|entrance| newest.get(entrance).is_some_and(|(_, is_whole)| *is_whole)) }
    }
}

// --- [QUEUES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Queue {
    database: Database,
    name: String,
    group: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct QueueReading {
    at: Instant,
    queues: BTreeMap<Queue, postgres::Backlog>,
    slots: BTreeMap<Queue, NonZero<u16>>,
}

impl QueueReading {
    pub(crate) async fn read(run: &Run, operator: &Operator<'_>, state: &Snapshot, app: &App, most: NonZero<u32>, former: Option<&Self>) -> Result<Self, DeploymentError> {
        let received = app.resources.iter().filter(|(_, request)| matches!(request.queue_role(), Some(Role::Receiver | Role::Private)));
        let stored = received.filter_map(|(key, request)| {
            let message = state.work(&request.address(&app.id, key)).and_then(databases::Message::work)?;
            let (instance, database) = state.services.home(&message.store)?;
            Some((Database { instance: instance.clone().into(), name: database.to_owned() }, [message.name.clone()]))
        });
        let schema = &Schema::default();
        let read = each(grouped::<_, _, BTreeSet<String>>(stored), run.parallel, async |(database, names)| {
            let asking = async |server: Administration<'_>| session(&server, &database.name, None, async |connection| schema.backlog(connection, most).await).await;
            let read = operator.administer(run, RecordSource::Plan(state), &database.instance, asking).await?;
            let own = read.into_iter().filter(|backlog| names.contains(&backlog.queue));
            Ok::<_, DeploymentError>(own.map(|backlog| (Queue { database: database.clone(), name: backlog.queue.clone(), group: backlog.group.clone() }, backlog)).collect_vec())
        });
        let queues = DeploymentError::collected(read.await)?.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let slots = queues.iter().filter_map(|(queue, backlog)| {
            let present = backlog.workers.iter().filter_map(|worker| NonZero::new(worker.slots)).max();
            Some((queue.clone(), present.or_else(|| former?.slots.get(queue).copied())?))
        });
        let slots = slots.collect();
        Ok(Self { at: Instant::now(), queues, slots })
    }

    pub(crate) fn backlogs(&self, process: &Address, former: &Self) -> Vec<Backlog> {
        let process = process.to_string();
        let own = self.queues.iter().filter(|(_, postgres::Backlog { origins, .. })| origins.is_empty() || origins.iter().any(|origin| origin.process == process));
        own.map(|(queue, backlog)| self.backlog(queue, backlog, former)).collect()
    }

    #[expect(clippy::cast_precision_loss, reason = "Jobs between two readings are counted in millions at most")]
    fn backlog(&self, queue: &Queue, current: &postgres::Backlog, former: &Self) -> Backlog {
        let postgres::Backlog { ready, leased, oldest_ready, next_visible, mean_attempt, workers, .. } = current;
        let earlier = former.queues.get(queue).unwrap_or(current);
        let finished = workers.iter().map(|worker| {
            let before = earlier.workers.iter().find(|before| before.id == worker.id);
            let (settled, handled) = before.map_or_default(|before| (before.settled, before.handled));
            [worker.settled.saturating_sub(settled) as f64, worker.handled.saturating_sub(handled).as_secs_f64()]
        });
        let [settled, handled] = finished.fold([0.0; 2], |[settled, handled], [more, longer]| [settled + more, handled + longer]);
        let arrived = (ready + leased) as f64 + settled - (earlier.ready + earlier.leased) as f64;
        let elapsed = self.at.duration_since(former.at).as_secs_f64();
        let attempt = if settled > 0.0 { Duration::try_from_secs_f64(handled / settled).ok() } else { mean_attempt.map(SignedDuration::unsigned_abs) };
        let worker = self.slots.get(queue).zip(attempt).map(|(&slots, attempt)| Worker { slots, attempt });
        Backlog {
            ready: *ready,
            leased: *leased,
            arrivals_per_second: if elapsed > 0.0 { arrived.max(0.0) / elapsed } else { 0.0 },
            oldest_ready: oldest_ready.map(SignedDuration::unsigned_abs),
            next_ready: next_visible.map(SignedDuration::unsigned_abs),
            worker,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct QueueHistory {
    former: VecDeque<QueueReading>,
    current: Option<QueueReading>,
}

impl QueueHistory {
    pub(crate) async fn read(&mut self, run: &Run, operator: &Operator<'_>, state: &Snapshot, app: &App, most: NonZero<u32>) -> Result<(), DeploymentError> {
        self.former.extend(self.current.take());
        let is_older = |reading: Option<&QueueReading>, than: Duration| reading.is_some_and(|reading| reading.at.elapsed() > than);
        while is_older(self.former.get(1), COMPARED_AFTER) || is_older(self.former.front(), COMPARED_WITHIN) {
            self.former.pop_front();
        }
        self.current = Some(QueueReading::read(run, operator, state, app, most, self.former.back()).await?);
        Ok(())
    }

    pub(crate) fn backlogs(&self, process: &Address) -> Option<Vec<Backlog>> {
        let current = self.current.as_ref()?;
        Some(current.backlogs(process, self.former.front().unwrap_or(current)))
    }

    pub(crate) fn servers(&self, state: &Snapshot) -> BTreeSet<Id<{ Kind::Machine }>> {
        let databases = self.current.iter().flat_map(|reading| reading.queues.keys()).map(|queue| &queue.database);
        databases.filter_map(|database| state.writer(&database.instance).ok()?.machine.cloned()).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn measured<T>(read: Result<T, DeploymentError>) -> Option<T> { read.inspect_err(|error| tracing::warn!(error = %Report::new(error), "could not read how much the copies of a process are used")).ok() }
