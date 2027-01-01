use core::future::{pending, ready};
use core::net::SocketAddr;
use core::num::NonZero;
use core::pin::pin;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use backon::{ConstantBuilder, Retryable};
use futures::future::join_all;
use futures::stream::{self, BoxStream};
use futures::{FutureExt, StreamExt, TryStreamExt};
use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_semantic_conventions::attribute::LOG_IOSTREAM;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use url::Url;
use uuid::Uuid;
use zirbana::app::process::Lifecycle;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, LOCAL, ProcessReference};
use zirbana_docker::containers::events::{Action, ContainerEvent, Followed};
use zirbana_docker::containers::logs::Selection;
use zirbana_docker::{DockerError, Label, Project, ProjectClient, ports};
use zirbana_telemetry::signals::{OutputStream, output_record, text};
use zirbana_telemetry::storage::{BatchFilter, ErrorFilter, ErrorGroup, Forwarding, JournalEntry, Page, Query, StoreError, StoredBatch};
use zirbana_telemetry::{ServiceIdentity, Signal, TelemetryServer, TelemetryStore};
use zirbana_terminal::console;

use crate::DeploymentError;
use crate::host::ownership::{Component, WorkloadLabel, checkout_name, labelled};
use crate::host::paths::EngineHome;
use crate::host::progress::{Exception, Progress};
use crate::observation::{origin, workload};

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
    pub(super) fn listen(home: EngineHome<'_>) -> io::Result<(Self, TcpListener)> {
        let candidates = iter::chain([TelemetryServer::PORT], ports::lasting(&BTreeSet::new()));
        let listener = ports::reserve(candidates)?.ok_or(io::ErrorKind::AddrInUse)?.ipv4;
        listener.set_nonblocking(true)?;
        let listener = TcpListener::from_std(listener)?;
        Ok((Self { address: listener.local_addr()?, history: home.history() }, listener))
    }

    #[expect(clippy::expect_used, reason = "a host and a port form a URL")]
    pub fn url(&self) -> Url { format!("http://{}", self.address).parse().expect("the URL of a receiver") }

    pub(crate) fn dashboard(&self, project: &Project) -> Url { self.page("checkout", checkout_name(project)) }

    pub(super) fn events(&self, project: &Project) -> BoxStream<'static, Progress> {
        let (store, receiver) = (TelemetryStore::new(&self.history), self.clone());
        let origin = ServiceIdentity { checkout: Some(checkout_name(project).to_owned()), ..ServiceIdentity::default() };
        let beginning = async move {
            let latest = Query { limit: Some(NonZero::<u32>::MIN), ..Query::from(BatchFilter::default()) };
            let after = pin!(store.follow(latest).filter_map(readable)).next().await.map(|page| page.after);
            let exceptions = Query { origin: origin.clone(), after, ..Query::from(ErrorFilter::default()) };
            let exceptions = store.follow(exceptions).filter_map(readable).flat_map(|page| stream::iter(page.records.into_iter().rev()));
            let exceptions = exceptions.filter_map(move |group| ready(receiver.exception(group)));
            let output = Query { origin, after, ..Query::from(BatchFilter { signal: Some(Signal::Logs), ..BatchFilter::default() }) };
            let output = store.follow(output).filter_map(readable).flat_map(|page| stream::iter(page.records.into_iter().rev().flat_map(printed)));
            stream::select(exceptions, output)
        };
        beginning.flatten_stream().boxed()
    }

    fn page(&self, filter: &str, value: &str) -> Url {
        let mut page = self.url();
        page.query_pairs_mut().append_pair(filter, value);
        page
    }

    fn exception(&self, ErrorGroup { service, exception, last, latest_trace, .. }: ErrorGroup) -> Option<Progress> {
        let place = exception.place();
        let trace = latest_trace.map(|trace| self.page("trace", &trace));
        let exception = Exception { kind: exception.kind, message: exception.message, place: Some(place).filter(|place| !place.is_empty()), at: last, trace };
        Some(Progress::Exception { address: program(&service)?, exception })
    }
}

// --- [OUTPUT]

#[derive(Debug)]
pub(super) struct Recording {
    stop: CancellationToken,
    running: AbortOnDropHandle<()>,
}

impl Recording {
    pub(super) fn start(docker: ProjectClient, session: Uuid, store: TelemetryStore) -> Self {
        let stop = CancellationToken::new();
        let origin = ServiceIdentity { session: Some(session.to_string()), ..origin(&docker.project, &literal!(Name, LOCAL)) };
        let collector = Collector { docker, origin, store, turns: Mutex::default(), stop: stop.clone() };
        Self { stop, running: AbortOnDropHandle::new(tokio::spawn(Arc::new(collector).run())) }
    }

    pub(super) async fn finish(self) -> io::Result<()> {
        let Self { stop, running } = self;
        stop.cancel();
        timeout(Lifecycle::START_TIMEOUT.into(), running).await?.map_err(io::Error::from)
    }
}

struct Collector {
    docker: ProjectClient,
    origin: ServiceIdentity,
    store: TelemetryStore,
    turns: Mutex<BTreeMap<String, Arc<sync::Mutex<()>>>>,
    stop: CancellationToken,
}

impl Collector {
    async fn run(self: Arc<Self>) {
        let project = self.docker.project.name.clone();
        let followed = self.docker.follow(vec![self.docker.project.clone()], Forwarding::INTERVAL);
        let containers = followed.flat_map(move |followed| {
            stream::iter(match followed {
                Ok(Followed::Listed(listed)) => listed.into_iter().filter_map(|held| Some((held.id?, held.labels.unwrap_or_default()))).collect(),
                Ok(Followed::Changed(ContainerEvent { id, labels, action: Action::Started, .. })) => vec![(id, labels)],
                Ok(Followed::Changed(_)) => Vec::new(),
                Err(error) => {
                    tracing::warn!(project, error = %Report::new(error), "cannot see which containers start, so their output waits");
                    Vec::new()
                }
            })
        });
        let reading = containers.take_until(self.stop.clone().cancelled_owned()).for_each_concurrent(None, |(id, labels)| {
            let collector = Arc::clone(&self);
            async move { collector.read(id, labels).await }
        });
        reading.await;
        self.forget().await.unwrap_or_else(|error| tracing::warn!(project = self.docker.project.name, %error, "could not forget how far the output of removed containers was read"));
    }

    async fn read(&self, id: String, labels: HashMap<String, String>) {
        let labels = Some(&labels);
        let Some(component) = Component::read(labels) else { return };
        let identity = workload(&self.origin, Some(&component), labelled(labels, Label::Name), labelled(labels, WorkloadLabel::Release));
        let turn = Arc::clone(self.turns.lock().entry(id.clone()).or_default());
        let _turn = turn.lock().await;
        let recording = (|| self.record(&id, &identity)).retry(ConstantBuilder::default().with_delay(Forwarding::INTERVAL).without_max_times());
        let recording = recording.when(|error| error.class().is_transient() && !self.stop.is_cancelled());
        let recorded = recording.notify(|error, _| tracing::warn!(container = id, %error, "could not store the output of a container, which waits")).await;
        recorded.unwrap_or_else(|error| tracing::warn!(container = id, %error, "the output of a container is not stored"));
    }

    async fn record(&self, id: &str, identity: &ServiceIdentity) -> Result<(), DeploymentError> {
        let journal = journal(id);
        let saved = self.store.position(&journal).await?.and_then(|saved| read::<(Timestamp, usize)>(saved.as_bytes()).ok());
        let lines = self.docker.logs(id, Selection { since: saved.map(|(at, _)| at), follow: true, .. }).take_until(self.outlasted(id));
        let numbered = lines.scan((Timestamp::MIN, 0), |(former, repeated), line| {
            let numbered = line.map(|line| {
                *repeated = if mem::replace(former, line.at) == line.at { *repeated + 1 } else { 0 };
                ((line.at, *repeated), line)
            });
            ready(Some(numbered))
        });
        let unread = numbered.try_filter(|(position, _)| ready(saved.is_none_or(|saved| *position > saved)));
        let entries = unread.err_into::<DeploymentError>().map_ok(|(position, line)| {
            let stream = match line.stream {
                console::OutputStream::Stdout => OutputStream::Stdout,
                console::OutputStream::Stderr => OutputStream::Stderr,
            };
            JournalEntry { position: Some(json!(position).to_string()), record: Some((identity.clone(), output_record(line.at, stream, &line.text()))) }
        });
        self.store.follow_journal(&journal, entries).await
    }

    async fn outlasted(&self, id: &str) {
        self.stop.cancelled().await;
        match self.docker.container(id).await {
            Ok(Some(held)) if !held.has_ended() => (),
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

fn journal(container: &str) -> String { format!("container:{container}") }

async fn readable<Record>(page: Result<Page<Record>, StoreError>) -> Option<Page<Record>> {
    if let Err(error) = &page {
        tracing::warn!(error = %Report::new(error), "cannot read what the apps report, trying again");
        sleep(Forwarding::INTERVAL).await;
    }
    page.ok()
}

fn printed(StoredBatch { batch, .. }: StoredBatch) -> Vec<Progress> {
    let bodies = batch.log_records().filter_map(|(resource, record)| {
        text(&record.attributes, LOG_IOSTREAM)?;
        let Some(Value::StringValue(body)) = &record.body.as_ref()?.value else { return None };
        Some((program(&ServiceIdentity::read(resource))?, body))
    });
    bodies.flat_map(|(address, body)| body.lines().map(move |line| Progress::Output { address: address.clone(), text: line.to_owned() })).collect()
}

fn program(ServiceIdentity { name, process, .. }: &ServiceIdentity) -> Option<Address> {
    let owner = name.as_ref()?.parse::<Name>().ok()?;
    match process {
        Some(process) => Some(Address::from(&ProcessReference { app: owner.into(), process: process.parse().ok()? })),
        None => Some(Address::from(&Id::<{ Kind::Container }>::from(owner))),
    }
}
