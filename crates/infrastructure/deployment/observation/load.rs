use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Report;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::HOST_NAME;
use opentelemetry_semantic_conventions::metric::{CONTAINER_CPU_TIME, CONTAINER_MEMORY_WORKING_SET};
use tokio::time::Instant;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::hosting;
use zirbana::names::Name;
use zirbana::quantities;
use zirbana::reference::{Address, Id, Kind};
use zirbana::resource::queue::Role;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::postgres::{self, Throughput};
use zirbana_rollouts::autoscaling::{Backlog, Load, Requests, Target, Worker};
use zirbana_telemetry::storage::{CopyFilter, Query, Sample, SeriesFilter, StoredSeries};

use super::monitors::Monitors;
use super::{FRESH_PERIODS, before};
use crate::DeploymentError;
use crate::host::each;
use crate::operator::Operator;
use crate::services::postgres::queues::session;
use crate::services::{Administration, RecordSource};
use crate::state::Snapshot;
use crate::state::replicas::{Member, Replicas};
use crate::state::work::continuity::Database;
use crate::state::work::databases;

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

impl Monitors<'_> {
    fn fresh<F>(&self, filter: F) -> Query<F> { Query { origin: self.operator.origin(), since: Some(before(Timestamp::now(), self.period(), FRESH_PERIODS)), ..Query::from(filter) } }

    async fn utilization(&self, processes: Vec<&Address>, metric: &str, limit: &str, measure: fn(&Sample) -> Option<f64>) -> Result<BTreeMap<Container, f64>, DeploymentError> {
        let members = processes.iter().filter_map(|process| self.state.replicas.get(*process)).flat_map(Replicas::serving);
        let observers = members.filter_map(|(_, member)| member.on.try_as_machine_ref()).collect();
        let filter = CopyFilter { metric: metric.to_owned(), share_of: Some(limit.to_owned()) };
        let read = self.query(&observers, self.fresh(filter)).await?;
        let copies = read.records.into_iter().filter_map(|copy| Some((Container { host: copy.service.host?, name: copy.service.container? }, measure(copy.reading.as_ref()?)?)));
        Ok(copies.collect())
    }

    async fn requests(&self, processes: Vec<&Address>) -> Result<Vec<StoredSeries>, DeploymentError> {
        let observers = processes.into_iter().flat_map(|process| self.state.entrances_to(process)).collect();
        let filter = SeriesFilter { metric: Some("route.requests".to_owned()), step: SignedDuration::try_from(self.period()).ok() };
        Ok(self.query(&observers, self.fresh(filter)).await?.records)
    }
}

impl Operator<'_> {
    pub(crate) async fn usage(&self, state: &Snapshot) -> Usage {
        let monitors = &self.monitors(state);
        let fresh_for = SignedDuration::try_from(monitors.period().saturating_mul(FRESH_PERIODS)).unwrap_or(SignedDuration::MAX);
        let ranges =
            self.environment.place.iter().filter_map(|rule| if let hosting::Replicas::Autoscale(policy) = &rule.replicas { Some((rule.workload.declared()?, policy.targets())) } else { None });
        let ranges = ranges.collect_vec();
        let followed = |is_followed: fn(&Target<quantities::Duration>) -> bool| {
            let workloads = ranges.iter().filter(|(_, targets)| targets.iter().any(is_followed)).map(|(workload, _)| workload.segments()).collect_vec();
            let covers = |process: &&Address| workloads.iter().any(|workload| process.segments().starts_with(workload));
            (!workloads.is_empty()).then(|| state.replicas.keys().filter(covers).collect_vec())
        };
        let cpu = followed(|target| matches!(target, Target::Cpu(_)));
        let cpu = cpu.map(|processes| monitors.utilization(processes, CONTAINER_CPU_TIME, "container.cpu.limit", |reading| reading.rate));
        let memory = followed(|target| matches!(target, Target::Memory(_)));
        let memory = memory.map(|processes| monitors.utilization(processes, CONTAINER_MEMORY_WORKING_SET, "container.memory.usage.limit", |reading| reading.value));
        let requests = followed(|target| matches!(target, Target::Requests(_))).map(|processes| monitors.requests(processes));
        let (cpu, memory, requests) = tokio::join!(OptionFuture::from(cpu), OptionFuture::from(memory), OptionFuture::from(requests));
        Usage { cpu: cpu.and_then(measured), memory: memory.and_then(measured), requests: requests.and_then(measured), fresh_for }
    }
}

impl Usage {
    pub(crate) fn load(&self, state: &Snapshot, process: &Address, queues: Option<Vec<Backlog>>) -> Load {
        let stands = |machine: &Id<{ Kind::Machine }>| !state.is_down(machine.name());
        let members = state.replicas.get(process).into_iter().flat_map(Replicas::serving).filter(|(_, member)| member.on.try_as_machine_ref().is_none_or(stands)).collect_vec();
        let of_members = |parts: &BTreeMap<Container, f64>| {
            let used = members.iter().filter_map(|(name, Member { on, .. })| Some((on.try_as_machine_ref()?, *name)));
            used.filter_map(|(machine, name)| parts.get(&Container { host: machine.name().to_string(), name: name.clone() }).copied()).collect()
        };
        let entrances = state.entrances_to(process).filter(|machine| stands(machine)).map(Id::name).collect::<BTreeSet<_>>();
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
        let received = series.iter().filter(|series| series.has("route.target", &target)).filter_map(|series| {
            let sample = series.samples.last().filter(|sample| sample.age <= self.fresh_for)?;
            Some((*entrances.iter().find(|entrance| series.has(HOST_NAME, entrance.as_ref()))?, sample))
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
struct QueueReading {
    at: Instant,
    queues: BTreeMap<Queue, postgres::Backlog>,
    slots: BTreeMap<Queue, NonZero<u16>>,
}

impl QueueReading {
    async fn read(operator: &Operator<'_>, state: &Snapshot, app: &App, most: NonZero<u32>, former: Option<&Self>) -> Result<Self, DeploymentError> {
        let received = app.resources.iter().filter(|(_, request)| matches!(request.queue_role(), Some(Role::Receiver | Role::Private)));
        let stored = received.filter_map(|(key, request)| {
            let message = state.work_of::<databases::Message>(&request.address(&app.id, key))?;
            let (instance, database) = state.services.home(&message.store)?;
            Some((Database { instance: instance.clone().into(), name: database.to_owned() }, [message.name.clone()]))
        });
        let schema = &Schema::default();
        let read = each(grouped::<_, _, BTreeSet<String>>(stored), operator.run.parallel, async |(database, names)| {
            let asking = async |server: Administration<'_>| session(&server, &database.name, async |connection| schema.backlog(connection, most).await).await;
            let read = operator.administer(RecordSource::Plan(state), &database.instance, asking).await?;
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

    fn backlogs(&self, process: &Address, former: &Self) -> Vec<Backlog> {
        let process = process.to_string();
        let own = self.queues.iter().filter(|(_, backlog)| backlog.origins.is_empty() || backlog.origins.iter().any(|origin| origin.process == process));
        let compared = own.map(|(queue, backlog)| {
            let Throughput { arrivals_per_second, mean_attempt } = backlog.since(former.queues.get(queue).unwrap_or(backlog), self.at.duration_since(former.at));
            Backlog {
                ready: backlog.ready,
                leased: backlog.leased,
                arrivals_per_second,
                oldest_ready: backlog.oldest_ready.map(SignedDuration::unsigned_abs),
                next_ready: backlog.next_visible.map(SignedDuration::unsigned_abs),
                worker: self.slots.get(queue).zip(mean_attempt).map(|(&slots, attempt)| Worker { slots, attempt }),
            }
        });
        compared.collect()
    }
}

#[derive(Debug, Default)]
pub(crate) struct QueueHistory {
    former: VecDeque<QueueReading>,
    current: Option<QueueReading>,
}

impl QueueHistory {
    pub(crate) async fn read(&mut self, operator: &Operator<'_>, state: &Snapshot, app: &App, most: NonZero<u32>) -> Result<(), DeploymentError> {
        const COMPARED_AFTER: Duration = Duration::from_secs(10);
        const COMPARED_WITHIN: Duration = Duration::from_mins(1);
        self.former.extend(self.current.take());
        let is_older = |reading: Option<&QueueReading>, than: Duration| reading.is_some_and(|reading| reading.at.elapsed() > than);
        while is_older(self.former.get(1), COMPARED_AFTER) || is_older(self.former.front(), COMPARED_WITHIN) {
            self.former.pop_front();
        }
        self.current = Some(QueueReading::read(operator, state, app, most, self.former.back()).await?);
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
