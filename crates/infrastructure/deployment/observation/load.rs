use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::HOST_NAME;
use opentelemetry_semantic_conventions::metric::{CONTAINER_CPU_TIME, CONTAINER_MEMORY_WORKING_SET};
use serde::de::DeserializeOwned;
use tokio::time::Instant;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::quantities;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::resource::connection::Capability;
use zirbana_jobs::postgres::{self, Throughput};
use zirbana_rollouts::autoscaling::{Backlog, Load, Policy, Requests, Target, Worker};
use zirbana_telemetry::storage::{CopyFilter, Filter, Query, Sample, SeriesFilter, StoredSeries};

use super::monitors::Monitors;
use super::{before, freshness};
use crate::DeploymentError;
use crate::host::each;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::replicas::Member;
use crate::state::work::continuity::Database;
use crate::state::work::databases;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [METRICS]

#[derive(Debug, Default)]
pub(crate) struct Usage {
    cpu: Option<BTreeMap<Container, f64>>,
    memory: Option<BTreeMap<Container, f64>>,
    requests: Option<Vec<StoredSeries>>,
}

impl Usage {
    pub(crate) fn load(&self, state: &Snapshot, process: &Address, queues: Option<Vec<Backlog>>) -> Load {
        let stands = |machine: &Id<{ Kind::Machine }>| !state.target(machine.name()).is_down();
        let members = state.replicas_of(process).serving().filter(|(_, member)| member.on.try_as_machine_ref().is_none_or(stands)).collect_vec();
        let of_members = |parts: &BTreeMap<Container, f64>| {
            let used = members.iter().filter_map(|(name, Member { on, .. })| Some((on.try_as_machine_ref()?, *name)));
            used.filter_map(|(machine, name)| parts.get(&Container { host: machine.name().to_string(), name: name.clone() }).copied()).collect()
        };
        let entrances = state.entrances_to(process).filter(|machine| stands(machine)).map(Id::name).collect::<BTreeSet<_>>();
        Load {
            serving: members.iter().map(|(_, member)| member.copies.count()).sum(),
            cpu: self.cpu.as_ref().map(of_members),
            memory: self.memory.as_ref().map(of_members),
            requests: self.requests.as_ref().filter(|_| !entrances.is_empty()).map(|series| requests(series, process, &entrances)),
            queues,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Container {
    host: String,
    name: String,
}

// --- [QUEUES]

#[derive(Debug, Default)]
pub(crate) struct QueueHistory {
    former: VecDeque<QueueReading>,
    current: Option<QueueReading>,
}

impl QueueHistory {
    pub(crate) fn backlogs(&self, process: &Address) -> Option<Vec<Backlog>> {
        let current = self.current.as_ref()?;
        Some(current.backlogs(process, self.former.front().unwrap_or(current)))
    }

    pub(crate) fn servers(&self, state: &Snapshot) -> BTreeSet<Id<{ Kind::Machine }>> {
        let databases = self.current.iter().flat_map(|reading| reading.queues.keys()).map(|queue| &queue.database);
        databases.filter_map(|database| state.writing_machine(&database.instance).cloned()).collect()
    }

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
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Queue {
    database: Database,
    name: String,
    group: Option<String>,
}

#[derive(Debug, Clone)]
struct QueueReading {
    at: Instant,
    queues: BTreeMap<Queue, (postgres::Backlog, Option<NonZero<u16>>)>,
}

impl QueueReading {
    async fn read(operator: &Operator<'_>, state: &Snapshot, app: &App, most: NonZero<u32>, former: Option<&Self>) -> Result<Self, DeploymentError> {
        let received = app.resources.iter().filter(|(_, request)| request.capabilities().contains(&Capability::Receiver));
        let stored = received.filter_map(|(key, request)| {
            let message = state.work_of::<databases::Message>(&request.address(&app.id, key))?;
            let (instance, database) = state.services.home(&message.store)?;
            Some((Database { instance: instance.clone().into(), name: database.to_owned() }, [message.name.clone()]))
        });
        let read = each(grouped::<_, _, BTreeSet<String>>(stored), operator.run.parallel, async |(database, names)| {
            let read = operator.with_queues(state.into(), &database, async |connection, schema| schema.backlog(connection, most).await).await?;
            let own = read.into_iter().filter(|backlog| names.contains(&backlog.queue));
            Ok::<_, DeploymentError>(own.map(|backlog| (Queue { database: database.clone(), name: backlog.queue.clone(), group: backlog.group.clone() }, backlog)).collect_vec())
        });
        let queues = DeploymentError::collected::<_, Vec<_>>(read.await.into_iter().flatten_ok())?.into_iter().map(|(queue, backlog)| {
            let present = backlog.workers.iter().filter_map(|worker| NonZero::new(worker.slots)).max();
            let slots = present.or_else(|| former?.queues.get(&queue)?.1);
            (queue, (backlog, slots))
        });
        Ok(Self { at: Instant::now(), queues: queues.collect() })
    }

    fn backlogs(&self, process: &Address, former: &Self) -> Vec<Backlog> {
        let process = process.to_string();
        let own = self.queues.iter().filter(|(_, (backlog, _))| backlog.origins.is_empty() || backlog.origins.iter().any(|origin| origin.process == process));
        let compared = own.map(|(queue, (backlog, slots))| {
            let Throughput { arrivals_per_second, mean_attempt } = backlog.since(former.queues.get(queue).map_or(backlog, |(former, _)| former), self.at.duration_since(former.at));
            Backlog {
                ready: backlog.ready,
                leased: backlog.leased,
                arrivals_per_second,
                oldest_ready: backlog.oldest_ready.map(SignedDuration::unsigned_abs),
                next_ready: backlog.next_visible.map(SignedDuration::unsigned_abs),
                worker: slots.zip(mean_attempt).map(|(slots, attempt)| Worker { slots, attempt }),
            }
        });
        compared.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) async fn usage(&self, state: &Snapshot, ranges: &BTreeMap<ProcessReference, &Policy<quantities::Duration>>) -> Usage {
        let monitors = &self.monitors(state);
        let followed = |is_followed: fn(&Target<quantities::Duration>) -> bool| {
            ranges.iter().filter(|(_, policy)| policy.targets().iter().any(is_followed)).map(|(process, _)| Address::from(process)).collect_vec()
        };
        let (cpu, memory) = (followed(|target| matches!(target, Target::Cpu(_))), followed(|target| matches!(target, Target::Memory(_))));
        let requested = followed(|target| matches!(target, Target::Requests(_)));
        let received = SeriesFilter { metric: Some("route.requests".to_owned()), step: SignedDuration::try_from(monitors.period()).ok() };
        let (cpu, memory, requests) = tokio::join!(
            monitors.utilization(&cpu, CONTAINER_CPU_TIME, "container.cpu.limit", |reading| reading.rate),
            monitors.utilization(&memory, CONTAINER_MEMORY_WORKING_SET, "container.memory.usage.limit", |reading| reading.value),
            monitors.fresh(requested.iter().flat_map(|process| state.entrances_to(process)), received),
        );
        Usage { cpu, memory, requests }
    }
}

impl Monitors<'_> {
    async fn fresh<'observer, F: Filter<Record: DeserializeOwned>>(&self, observers: impl Iterator<Item = &'observer Id<{ Kind::Machine }>>, filter: F) -> Option<Vec<F::Record>> {
        let observers = observers.collect::<BTreeSet<_>>();
        if observers.is_empty() {
            return Some(Vec::new());
        }
        let query = Query { origin: self.operator.origin(), since: Some(before(Timestamp::now(), freshness(self.period()), 1)), ..Query::from(filter) };
        let read = self.query(&observers, query).await.inspect_err(|error| tracing::warn!(%error, "could not read how much the copies of a process are used"));
        read.ok().map(|(records, _)| records)
    }

    async fn utilization(&self, processes: &[Address], metric: &str, limit: &str, measure: fn(&Sample) -> Option<f64>) -> Option<BTreeMap<Container, f64>> {
        let members = processes.iter().flat_map(|process| self.state.replicas_of(process).serving());
        let filter = CopyFilter { metric: metric.to_owned(), share_of: Some(limit.to_owned()) };
        let copies = self.fresh(members.filter_map(|(_, member)| member.on.try_as_machine_ref()), filter).await?.into_iter();
        Some(copies.filter_map(|copy| Some((Container { host: copy.service.host?, name: copy.service.container? }, measure(copy.reading.as_ref()?)?))).collect())
    }
}

fn requests(series: &[StoredSeries], process: &Address, entrances: &BTreeSet<&Name>) -> Requests {
    let target = process.to_string();
    let received = series.iter().filter(|series| series.has("route.target", &target));
    let received = received.filter_map(|series| Some((*entrances.iter().find(|entrance| series.has(HOST_NAME, entrance.as_ref()))?, series.samples.last()?)));
    let newest = received.into_group_map().into_iter().map(|(entrance, samples)| {
        let rates = samples.into_iter().max_set_by_key(|sample| sample.at).into_iter().map(|sample| sample.rate).collect_vec();
        (entrance, (rates.iter().flatten().sum::<f64>(), rates.iter().all(Option::is_some)))
    });
    let newest = newest.collect::<BTreeMap<_, _>>();
    Requests { per_second: newest.values().map(|(rate, _)| rate).sum(), is_complete: entrances.iter().all(|entrance| newest.get(entrance).is_some_and(|(_, is_whole)| *is_whole)) }
}
