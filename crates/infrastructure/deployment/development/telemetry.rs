use core::future::{pending, ready};
use core::iter;
use core::net::SocketAddr;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use futures::future::join_all;
use futures::stream::{self, BoxStream};
use futures::{FutureExt, StreamExt, TryFutureExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::SeverityNumber;
use opentelemetry_semantic_conventions::attribute::LOG_IOSTREAM;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use url::Url;
use uuid::Uuid;
use zirbana::app::process::Ready;
use zirbana::names::Name;
use zirbana::reference::{Address, ProcessReference};
use zirbana_docker::containers::events::State;
use zirbana_docker::containers::output::{self, Line, Selection, Stream};
use zirbana_docker::containers::{has_ended, ports};
use zirbana_docker::{Docker, DockerError, Label, Project};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::signals::{OutputStream, log_record, output_record, text};
use zirbana_telemetry::storage::{BatchFilter, ErrorFilter, ErrorGroup, JournalEntry, Page, Query, Request, StoreError, StoredBatch};
use zirbana_telemetry::{OtlpReceiver, ServiceIdentity, Signal, TelemetryStore};

use crate::DeploymentError;
use crate::errors::class::FailureClass;
use crate::host::ownership::{Component, NAMESPACE, WorkloadLabel, checkout_name, labelled};
use crate::host::paths::EngineHome;
use crate::host::progress::{Exception, Progress};
use crate::observation::{origin, shared_history, workload};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECEIVER]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SessionValues {
    pub id: Uuid,
    pub receiver: Receiver,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Receiver {
    pub address: SocketAddr,
    pub history: PathBuf,
}

impl Receiver {
    pub(crate) const ALIAS: &str = "telemetry.internal";

    pub(super) fn listen(home: EngineHome<'_>) -> io::Result<(Self, TcpListener)> {
        let candidates = iter::chain([OtlpReceiver::PORT], ports::lasting(&BTreeSet::new()));
        let listener = ports::reserve(candidates)?.ok_or(io::ErrorKind::AddrInUse)?.ipv4;
        listener.set_nonblocking(true)?;
        let listener = TcpListener::from_std(listener)?;
        Ok((Self { address: listener.local_addr()?, history: shared_history(home) }, listener))
    }

    #[must_use]
    pub fn url(&self) -> Url { endpoint(self.address) }

    pub(crate) fn dashboard(&self, project: &Project) -> Url { self.page("checkout", checkout_name(project)) }

    fn page(&self, filter: &str, value: &str) -> Url {
        let mut page = self.url();
        page.query_pairs_mut().append_pair(filter, value);
        page
    }

    pub(super) fn events(&self, project: &Project) -> BoxStream<'static, Progress> {
        let (store, receiver) = (TelemetryStore::new(&self.history), self.clone());
        let origin = ServiceIdentity { checkout: Some(checkout_name(project).to_owned()), ..ServiceIdentity::default() };
        let beginning = async move {
            let after = Some(latest(&store).await);
            let exceptions = Query { origin: origin.clone(), after, ..Query::from(ErrorFilter::default()) };
            let exceptions = follow(store.clone(), exceptions, move |group| receiver.exception(group).into_iter().collect());
            let output = Query { origin, after, ..Query::from(BatchFilter { signal: Some(Signal::Logs), ..BatchFilter::default() }) };
            stream::select(exceptions, follow(store, output, printed))
        };
        beginning.flatten_stream().boxed()
    }

    fn exception(&self, ErrorGroup { service, exception, last, latest_trace, .. }: ErrorGroup) -> Option<Progress> {
        let place = [exception.function, exception.file, exception.frame].into_iter().flatten().join(" ");
        let trace = latest_trace.map(|trace| self.page("trace", &trace));
        let exception = Exception { kind: exception.kind, message: exception.message, place: Some(place).filter(|place| !place.is_empty()), at: last, trace };
        Some(Progress::Exception { address: process(&service)?, exception })
    }
}

// --- [OUTPUT]

#[derive(Debug)]
pub(super) struct Recording {
    stop: CancellationToken,
    running: AbortOnDropHandle<()>,
}

struct Started {
    id: String,
    labels: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{at} {line}")]
struct Position {
    at: Timestamp,
    line: usize,
}

impl Position {
    fn read(text: &str) -> Option<Self> {
        let (at, line) = text.split_once(' ')?;
        Some(Self { at: at.parse().ok()?, line: line.parse().ok()? })
    }

    fn next(former: Option<Self>, at: Timestamp) -> Self { Self { at, line: former.filter(|former| former.at == at).map_or(1, |former| former.line + 1) } }
}

struct Collector {
    docker: Docker,
    project: Project,
    origin: ServiceIdentity,
    store: TelemetryStore,
    turns: Mutex<BTreeMap<String, Arc<AsyncMutex<()>>>>,
    stop: CancellationToken,
}

impl Recording {
    pub(super) fn start(docker: Docker, checkout: &str, session: Uuid, store: TelemetryStore) -> Self {
        let (project, stop) = (Project::new(NAMESPACE, checkout), CancellationToken::new());
        let origin = ServiceIdentity { session: Some(session.to_string()), ..origin(&project, None) };
        let collector = Collector { docker, project, origin, store, turns: Mutex::default(), stop: stop.clone() };
        Self { stop, running: AbortOnDropHandle::new(tokio::spawn(Arc::new(collector).run())) }
    }

    pub(super) async fn finish(self) {
        let Self { stop, running } = self;
        stop.cancel();
        drop(timeout(Ready::within().into(), running).await);
    }
}

impl Collector {
    async fn run(self: Arc<Self>) {
        let observing = Arc::clone(&self);
        let started = stream::repeat_with(move || Arc::clone(&observing).started()).flatten();
        let containers = started.filter_map(|observed| {
            let collector = Arc::clone(&self);
            async move {
                match observed {
                    Ok(container) => Some(container),
                    Err(DockerError::EventsLost { .. }) => None,
                    Err(error) => {
                        tracing::warn!(project = collector.project.name, error = %Report::new(error), "cannot see which containers start, so their output waits");
                        collector.pause().await;
                        None
                    }
                }
            }
        });
        let reading = containers.take_until(self.stop.clone().cancelled_owned()).for_each_concurrent(None, |container| {
            let collector = Arc::clone(&self);
            async move { collector.read(container).await }
        });
        reading.await;
        self.forget().await.unwrap_or_else(|error| tracing::warn!(project = self.project.name, error = %Report::new(error), "could not forget how far the output of removed containers was read"));
    }

    fn started(self: Arc<Self>) -> impl futures::Stream<Item = Result<Started, DockerError>> + Send {
        let observing = async move {
            let since = Timestamp::now();
            let containers = self.docker.project_containers(&self.project).await?;
            let existing = containers.into_iter().filter_map(|held| Some(Started { id: held.id?, labels: held.labels.unwrap_or_default() }));
            let started = self.docker.events(&self.project, since).try_filter_map(|event| ready(Ok((event.state == State::Started).then_some(Started { id: event.id, labels: event.labels }))));
            Ok::<_, DockerError>(stream::iter(existing.map(Ok)).chain(started))
        };
        observing.try_flatten_stream()
    }

    async fn pause(&self) -> Option<()> { self.stop.run_until_cancelled(sleep(Limits::default().delivery_interval)).await }

    async fn read(&self, Started { id, labels }: Started) {
        let labels = Some(&labels);
        let Some(component) = Component::read(labels) else { return };
        let identity = workload(&self.origin, Some(&component), labelled(labels, Label::Name), labelled(labels, WorkloadLabel::Release));
        let turn = Arc::clone(self.turns.lock().entry(id.clone()).or_default());
        let _turn = turn.lock().await;
        while let Err(error) = self.record(&id, &identity).await {
            match error.class() {
                FailureClass::Unavailable | FailureClass::Retry => {
                    tracing::warn!(container = id, error = %Report::new(error), "could not store the output of a container, which waits");
                    let Some(()) = self.pause().await else { break };
                }
                FailureClass::Refused | FailureClass::Forbidden | FailureClass::Defect => {
                    tracing::warn!(container = id, error = %Report::new(error), "the output of a container is not stored");
                    break;
                }
            }
        }
    }

    async fn record(&self, id: &str, identity: &ServiceIdentity) -> Result<(), DeploymentError> {
        const PAUSE: Duration = Duration::from_millis(100);
        let journal = journal(id);
        let saved = self.store.position(&journal).await?.and_then(|saved| Position::read(&saved));
        let lines = self.docker.logs(id, Selection { since: saved.map(|saved| saved.at), follow: true, .. }).take_until(self.outlasted(id));
        let numbered = lines.scan(None::<Position>, |former, line| {
            let numbered = line.map(|line| (*former.insert(Position::next(*former, line.at)), line));
            ready(Some(numbered))
        });
        let unread = numbered.try_filter(|(position, _)| ready(saved.is_none_or(|saved| *position > saved)));
        let mut unread = pin!(unread.peekable());
        while unread.as_mut().peek().await.is_some() {
            let written_together = sleep(PAUSE);
            let chunk = unread.as_mut().take(1024).take_until(written_together).collect::<Vec<_>>().await;
            let (lines, errors): (Vec<_>, Vec<_>) = chunk.into_iter().partition_result();
            let received = Timestamp::now();
            let entries = lines.into_iter().map(|(position, Line { at, stream, bytes })| {
                let stream = match stream {
                    Stream::Stdout => OutputStream::Stdout,
                    Stream::Stderr => OutputStream::Stderr,
                };
                JournalEntry { position: Some(position.to_string()), records: vec![(identity.clone(), output_record(at, stream, &output::text(&bytes)))] }
            });
            let oversized = |error: &StoreError| (identity.clone(), log_record(received, SeverityNumber::Error, "collection.failed", error.to_string(), []));
            self.store.record_journal(&journal, &entries.collect::<Vec<_>>(), received, &[], oversized).await?;
            errors.into_iter().next().map_or(Ok(()), Err)?;
        }
        Ok(())
    }

    async fn outlasted(&self, id: &str) {
        self.stop.cancelled().await;
        match self.docker.container(id).await {
            Ok(Some(held)) if !has_ended(&held) => (),
            Ok(_) => pending().await,
            Err(error) => tracing::warn!(container = id, error = %Report::new(error), "cannot see whether a container has more output"),
        }
    }

    async fn forget(&self) -> Result<(), DeploymentError> {
        let read = self.turns.lock().keys().cloned().collect::<Vec<_>>();
        let looked = join_all(read.iter().map(async |id| Ok::<_, DockerError>(self.docker.container(id).await?.is_none().then(|| journal(id))))).await;
        let gone = looked.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
        Ok(self.store.forget_journals(&gone).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "a host and a port form a URL")]
fn endpoint(address: impl core::fmt::Display) -> Url { format!("http://{address}").parse().expect("the URL of a receiver") }

pub(crate) fn container_endpoint() -> Url { endpoint(format_args!("{}:{}", Receiver::ALIAS, OtlpReceiver::PORT)) }

fn journal(container: &str) -> String { format!("container:{container}") }

async fn latest(store: &TelemetryStore) -> i64 {
    let query = Query { limit: Some(NonZero::<u32>::MIN), ..Query::from(BatchFilter::default()) };
    loop {
        match store.read(&query, Timestamp::now()).await {
            Ok(page) => break page.after,
            Err(error) => tracing::warn!(error = %Report::new(error), "cannot read what the apps report, trying again"),
        }
        sleep(Limits::default().delivery_interval).await;
    }
}

fn follow<F, R>(store: TelemetryStore, query: Query<F>, events: impl Fn(R) -> Vec<Progress> + Send + 'static) -> impl futures::Stream<Item = Progress> + Send + 'static
where
    F: Clone + Send + 'static,
    R: Send + 'static,
    Query<F>: Request<Response = Page<R>>,
{
    let query = Query { limit: Some(NonZero::<u32>::MAX), ..query };
    let records = stream::unfold((store.follow(query.clone()).boxed(), store, query), async |(mut pages, store, query)| match pages.next().await? {
        Ok(Page { after, records, .. }) => Some((records, (pages, store, Query { after: Some(after), ..query }))),
        Err(error) => {
            tracing::warn!(error = %Report::new(error), "cannot read what the apps report, trying again");
            sleep(Limits::default().delivery_interval).await;
            Some((Vec::new(), (store.follow(query.clone()).boxed(), store, query)))
        }
    });
    records.flat_map(move |records| stream::iter(records.into_iter().rev().flat_map(&events).collect::<Vec<_>>()))
}

fn printed(StoredBatch { batch, .. }: StoredBatch) -> Vec<Progress> {
    let bodies = batch.log_records().filter_map(|(resource, record)| {
        text(&record.attributes, LOG_IOSTREAM)?;
        let Some(Value::StringValue(body)) = &record.body.as_ref()?.value else { return None };
        Some((process(&ServiceIdentity::read(resource))?, body))
    });
    bodies.flat_map(|(address, body)| body.lines().map(move |line| Progress::Output { address: address.clone(), text: line.to_owned() })).collect()
}

fn process(ServiceIdentity { name, process, .. }: &ServiceIdentity) -> Option<Address> {
    let (app, process) = (name.as_ref()?.parse::<Name>().ok()?, process.as_ref()?.parse().ok()?);
    Some(Address::from(&ProcessReference { app: app.try_into().ok()?, process }))
}
