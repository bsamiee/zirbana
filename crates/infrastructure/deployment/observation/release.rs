use core::{fmt, iter};
use std::collections::BTreeMap;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_proto::tonic::trace::v1::{Span, Status};
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::DEPLOYMENT_STATUS;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Request;
use zirbana_state::records::Revision;
use zirbana_telemetry::signals::{log_record, resource_logs, resource_spans, unix_nanos};
use zirbana_telemetry::storage::{BatchFilter, Export, Query};
use zirbana_telemetry::{Batch, ServiceIdentity, Signal, TelemetryStore};

use crate::observation::Recorder;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::work::Infrastructure;
use crate::{DeploymentError, Failure};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Import {
    pub environment: Name,
    pub releases: Vec<Deployment>,
    pub exported: BTreeMap<String, Export<Failure>>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Deployment {
    pub revision: Revision,
    #[schemars(with = "Option<String>")]
    pub ended: Option<Timestamp>,
    pub signals: Vec<StoredSignal>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct StoredSignal {
    pub signal: Signal,
    pub sequence: Option<i64>,
}

impl fmt::Display for Import {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{} · {} releases", self.environment, self.releases.len())?;
        self.releases.iter().try_for_each(|Deployment { revision, ended, signals }| {
            write!(out, "  {} · {}", revision.at, revision.id)?;
            match ended {
                Some(ended) => writeln!(out, " · finished {ended}"),
                None => writeln!(out, " · unfinished, until an import after it finishes"),
            }?;
            signals.iter().try_for_each(|StoredSignal { signal, sequence }| {
                write!(out, "    {signal} · ")?;
                match sequence {
                    Some(sequence) => writeln!(out, "stored as {sequence}"),
                    None => writeln!(out, "already stored"),
                }
            })
        })?;
        self.exported.iter().try_for_each(|(destination, Export { accepted, pending, refused, failures, .. })| {
            writeln!(out, "{destination} accepted {accepted} batches and refused {}, with {pending} pending", refused.len())?;
            refused.iter().try_for_each(|batch| writeln!(out, "  {} batch {} refused · {}", batch.signal, batch.sequence, batch.reason))?;
            failures.iter().try_for_each(|(signal, failure)| writeln!(out, "  {signal} waiting · {failure}"))
        })
    }
}

struct Release<'state> {
    revision: Revision,
    ended: Option<Timestamp>,
    operations: Vec<Operation<'state>>,
}

impl Release<'_> {
    fn unstored(&self, backend: &Name, environment: &Name, stored: &[Batch]) -> [Batch; 2] {
        let origins = || self.operations.iter().map(|operation| (operation.origin(backend, environment), operation));
        let is_new_span = |span: &Span| stored.iter().flat_map(Batch::spans).all(|(_, known)| known != span);
        let is_new_log = |log: &LogRecord| stored.iter().flat_map(Batch::log_records).all(|(_, known)| known != log);
        let spans = grouped::<_, _, Vec<_>>(origins().filter_map(|(origin, operation)| Some((origin, [operation.span().filter(is_new_span)?]))));
        let logs = grouped::<_, _, Vec<_>>(origins().map(|(origin, operation)| (origin, operation.log())).filter(|(_, log)| is_new_log(log)).map(|(origin, log)| (origin, [log])));
        [spans.into_iter().map(|(origin, spans)| resource_spans(origin.attributes(), spans)).collect(), logs.into_iter().map(|(origin, logs)| resource_logs(origin.attributes(), logs)).collect()]
    }
}

struct Operation<'state> {
    release: Uuid,
    id: Uuid,
    address: Address,
    action: Action,
    began: Timestamp,
    ended: Option<Timestamp>,
    failure: Option<&'state str>,
}

impl<'state> Operation<'state> {
    fn root(Revision { at, id }: Revision, ended: Option<Timestamp>) -> Self { Self { release: id, id, address: Segment::Release.into(), action: Action::Update, began: at, ended, failure: None } }

    fn requested(release: Uuid, address: Address, request: &'state Request<Infrastructure>) -> Self {
        Self {
            release,
            id: request.id,
            address,
            action: request.action,
            began: request.at,
            ended: request.outcome.as_ref().map(|outcome| outcome.at.max(request.at)),
            failure: request.outcome.as_ref().and_then(|outcome| outcome.result.as_ref().err()).map(String::as_str),
        }
    }

    fn is_release(&self) -> bool { self.id == self.release }

    fn origin(&self, backend: &Name, environment: &Name) -> ServiceIdentity {
        let release = self.release.to_string();
        let service = self.address.root().try_as_app_ref().map_or(env!("CARGO_PKG_NAME"), AsRef::<str>::as_ref);
        let host = self.address.root().try_as_machine_ref().map(ToString::to_string);
        ServiceIdentity { version: Some(release.clone()), deployment: Some(release), host, ..ServiceIdentity::new(backend.as_ref(), environment.as_ref(), service) }
    }

    fn attributes(&self) -> impl Iterator<Item = KeyValue> {
        let settled = self.ended.filter(|_| self.is_release()).map(|_| KeyValue::new(DEPLOYMENT_STATUS, self.failure.map_or("succeeded", |_| "failed")));
        chain!([KeyValue::new("deployment.action.target", self.address.to_string()), KeyValue::new("deployment.action.id", self.id.to_string())], settled)
    }

    fn span(&self) -> Option<Span> {
        Some(Span {
            name: self.action.to_string(),
            trace_id: self.release.as_bytes().to_vec(),
            span_id: span_id(self.id),
            parent_span_id: if self.is_release() { Vec::new() } else { span_id(self.release) },
            kind: SpanKind::Internal.into(),
            start_time_unix_nano: unix_nanos(self.began),
            end_time_unix_nano: unix_nanos(self.ended?),
            status: Some(Status { code: self.failure.map_or(StatusCode::Ok, |_| StatusCode::Error).into(), message: self.failure.unwrap_or_default().to_owned() }),
            attributes: Attributes::from(self.attributes()).0,
            ..Span::default()
        })
    }

    fn log(&self) -> LogRecord {
        let (reached, event) = self.ended.map_or((self.began, "deployment.action.started"), |ended| (ended, "deployment.action.finished"));
        let severity = self.failure.map_or(SeverityNumber::Info, |_| SeverityNumber::Error);
        let body = self.failure.map_or_else(|| self.action.to_string(), str::to_owned);
        LogRecord { trace_id: self.release.as_bytes().to_vec(), span_id: span_id(self.id), ..log_record(reached, severity, event, body, self.attributes()) }
    }
}

fn span_id(request: Uuid) -> Vec<u8> { request.as_u64_pair().1.to_be_bytes().to_vec() }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn import_releases(&self, store: &TelemetryStore, otlp: bool) -> Result<(Import, Option<DeploymentError>), DeploymentError> {
        let (releases, exported) = self.export(store, otlp, async |recorder| self.record_releases(recorder).await).await?;
        let unresolved = exported.values().any(|export| !export.is_complete()).then_some(DeploymentError::Unresolved("telemetry exports"));
        let exported = exported.into_iter().map(|(destination, export)| (destination, export.map(|error| DeploymentError::from(error).into())));
        Ok((Import { environment: self.name().clone(), releases, exported: exported.collect() }, unresolved))
    }

    async fn record_releases(&self, Recorder { store, destinations }: Recorder<'_>) -> Result<Vec<Deployment>, DeploymentError> {
        let (state, backend, name, at) = (self.state().await?, &self.document.backend, self.name(), Timestamp::now());
        let read = stream::iter(releases(&state)).map(async |release| {
            let query = Query { origin: self.origin(), filter: BatchFilter { trace: Some(release.revision.id), ..BatchFilter::default() }, ..Query::<BatchFilter>::default() };
            let stored = store.read(&query, at).await?.records.into_iter().map(|stored| stored.batch).collect::<Vec<_>>();
            Ok::<_, DeploymentError>((stored, release))
        });
        let imported = read.buffered(self.run.parallel.get()).and_then(async |(stored, release)| {
            let record = async |batch: &Batch| {
                let identity = Uuid::new_v5(&release.revision.id, &batch.to_protobuf());
                Ok::<_, DeploymentError>(StoredSignal { signal: batch.signal(), sequence: store.record(batch, at, Some(identity), destinations).await? })
            };
            stream::iter(destinations.first().iter().flat_map(|_| &stored)).map(Ok).try_for_each(async |batch| record(batch).await.map(drop)).await?;
            let is_known = |batch: &Batch| stored.iter().any(|known| known.signal() == batch.signal());
            let unstored = release.unstored(backend, name, &stored).into_iter().filter(|batch| !batch.is_empty() || is_known(batch)).collect::<Vec<_>>();
            Ok(Deployment { revision: release.revision, ended: release.ended, signals: stream::iter(&unstored).then(record).try_collect().await? })
        });
        imported.try_collect().await
    }
}

fn releases(state: &Snapshot) -> Vec<Release<'_>> {
    let committed = state.releases.history().rev().map(|held| (held.release.revision, Some(held.at.max(held.release.revision.at))));
    let pending = state.releases.unfinished().map(|(_, release)| (release.revision, None));
    let standing = state.records.iter().flat_map(|(address, record)| record.requests().map(move |request| (address.clone(), request)));
    let released = state.released().map(|(app, request)| (app.child(Segment::Release), request));
    let requests = standing.chain(released).unique_by(|(_, request)| request.id);
    let mut operations = grouped::<_, _, Vec<_>>(requests.filter_map(|(address, request)| {
        let release = request.release?;
        Some((release, [Operation::requested(release, address, request)]))
    }));
    let recorded = committed.chain(pending).collect::<BTreeMap<_, _>>().into_iter().map(|(revision, ended)| {
        let requested = operations.remove(&revision.id).unwrap_or_default();
        Release { revision, ended, operations: iter::once(Operation::root(revision, ended)).chain(requested).collect() }
    });
    let recorded = recorded.collect::<Vec<_>>();
    let unrecorded = operations.into_iter().filter_map(|(id, operations)| {
        let at = operations.iter().map(|operation| operation.began).min()?;
        let ended = operations.iter().map(|operation| operation.ended).collect::<Option<Vec<_>>>().and_then(|ended| ended.into_iter().max());
        Some(Release { revision: Revision { at, id }, ended, operations })
    });
    recorded.into_iter().chain(unrecorded).sorted_by_key(|release| release.revision).collect()
}
