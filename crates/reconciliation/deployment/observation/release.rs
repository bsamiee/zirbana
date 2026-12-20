use std::collections::BTreeMap;
use std::io;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry::trace::{SpanId, TraceId};
use opentelemetry::{Array, KeyValue};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span, Status};
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, HOST_NAME, SERVICE_NAME, SERVICE_NAMESPACE, SERVICE_VERSION};
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use uuid::Uuid;
use zirbana_document::definition::Document;
use zirbana_document::names::Name;
use zirbana_metrics::error::{ExportError, HistoryError};
use zirbana_metrics::history::{History, Retained};
use zirbana_metrics::otlp::{Batch, Collector, Delivery, Signal, unix_nanos};
use zirbana_metrics::records::scope;
use zirbana_state::bucket::Revision;
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};

use super::Error;
use crate::host::Host;
use crate::inventory::access_inputs;
use crate::remote::Storage;
use crate::error::DeploymentError;
use crate::plan::Target;

#[derive(Debug, Serialize)]
pub struct Import<'a> {
    pub environment: &'a Name,
    pub releases: Vec<ObservedRelease>,
}

#[derive(Debug, Serialize)]
pub struct ObservedRelease {
    pub revision: Revision,
    pub signals: Vec<DeliveryReport>,
}

#[serde_as]
#[derive(Debug, Serialize)]
pub struct DeliveryReport {
    pub signal: Signal,
    #[serde_as(serialize_as = "Result<_, DisplayFromStr>")]
    pub retained: Result<Retained, HistoryError>,
    #[serde_as(serialize_as = "Option<Result<_, DisplayFromStr>>")]
    pub collector: Option<Result<Delivery, ExportError>>,
}

impl Import<'_> {
    #[must_use]
    pub fn partial(&self) -> bool {
        self.releases.iter().flat_map(|release| &release.signals).any(|signal| signal.retained.is_err() || matches!(signal.collector, Some(Err(_) | Ok(Delivery::Rejected { .. }))))
    }
}

pub async fn import<'a>(history: &History, collector: Option<&Collector>, document: &'a Document, target: &Target, host: &Host) -> Result<Import<'a>, DeploymentError> {
    let environment = target.environment(document)?.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, Error::Environment))?;
    let (held, _) = access_inputs(document, environment, host).await;
    let storage = Storage::load(document, host, &held).await?;
    let environment = environment.id.name();
    let state = storage.at(&document.backend).read(environment).await?;
    let at = Timestamp::now();
    let releases = stream::iter(state.journal().releases().sorted_unstable_by_key(|(revision, _)| (revision.at, revision.id)))
        .then(async |(revision, operations)| {
            let signals = signals(&document.backend, environment, revision, operations).into_iter().filter(|batch| !batch.is_empty());
            let signals = join_all(signals.map(async |batch| {
                let deliver = OptionFuture::from(collector.map(|collector| collector.send(&batch)));
                let (retained, collector) = tokio::join!(history.record(&batch, at, Some(revision.id)), deliver);
                DeliveryReport { signal: batch.signal(), retained, collector }
            }))
            .await;
            ObservedRelease { revision, signals }
        })
        .collect()
        .await;
    Ok(Import { environment, releases })
}

fn signals(backend: &Name, environment: &Name, revision: Revision, operations: &[(OperationId, Operation)]) -> [Batch; 2] {
    let root = operations.iter().find(|(id, _)| matches!((&id.target, id.action), (OperationTarget::Release, OperationAction::Apply))).map(|(_, root)| root.request());
    let trace = TraceId::from_bytes(*revision.id.as_bytes());
    let correlation = (trace != TraceId::INVALID).then(|| trace.to_bytes().to_vec()).unwrap_or_default();
    let mut groups = BTreeMap::<_, (Vec<Span>, Vec<LogRecord>)>::new();
    operations.iter().filter_map(|(id, operation)| Some((id, operation, unix_nanos(operation.at())?))).for_each(|(id, operation, start)| {
        let service = match &id.target {
            OperationTarget::Artifact { app, .. }
            | OperationTarget::ArtifactReplica { app, .. }
            | OperationTarget::Task { app, .. }
            | OperationTarget::Process { app, .. }
            | OperationTarget::Seed { app, .. } => Some(app.name().as_ref()),
            _ => None,
        }
        .unwrap_or(env!("CARGO_PKG_NAME"));
        let machine = operation
            .machine()
            .or(match &id.target {
                OperationTarget::Machine(machine)
                | OperationTarget::Ingress(machine)
                | OperationTarget::Container { machine, .. }
                | OperationTarget::Network { machine, .. }
                | OperationTarget::Process { machine, .. } => Some(machine),
                _ => None,
            })
            .map(|machine| machine.name().as_ref());
        let receipts = operation.receipts().iter().filter_map(|receipt| {
            Some(
                match receipt {
                    NativeReceipt::Artifact { digest } | NativeReceipt::ReleaseGuard { digest } => digest.to_string(),
                    NativeReceipt::Machine { identity, .. }
                    | NativeReceipt::ProviderAllocation { identity, .. }
                    | NativeReceipt::Retirement { identity, .. }
                    | NativeReceipt::Process { id: identity, .. }
                    | NativeReceipt::Task { container: identity, .. }
                    | NativeReceipt::Backup { key: identity } => identity.clone(),
                    NativeReceipt::Preview { commit, .. } | NativeReceipt::ReleaseSource(zirbana_state::journal::ReleaseSource { commit, .. }) => commit.to_string(),
                    NativeReceipt::Rollback { to, .. } => to.id.to_string(),
                    NativeReceipt::Route { .. } | NativeReceipt::Removed => return None,
                }
                .into(),
            )
        });
        let (spans, logs) = groups.entry((service, machine)).or_default();
        let request = operation.request();
        let name = id.action.to_string();
        let outcome = operation.completed_at().zip(operation.outcome());
        let ended = outcome.and_then(|(at, _)| unix_nanos(at));
        let failure = outcome.and_then(|(_, outcome)| match outcome {
            OperationOutcome::Applied => None,
            OperationOutcome::Rejected { reason } => Some(reason.as_str()),
        });
        let span = span_id(request);
        let parent = root.filter(|&root| root != request).map(span_id).filter(|&span| span != SpanId::INVALID);
        let correlated = trace != TraceId::INVALID && span != SpanId::INVALID;
        let attributes = Attributes::from([
            KeyValue::new("deployment.action.target", id.target.to_string()),
            KeyValue::new("deployment.action.id", request.to_string()),
            KeyValue::new("deployment.action.receipt", opentelemetry::Value::Array(Array::String(receipts.collect()))),
        ])
        .0;
        spans.extend(ended.filter(|&end| end >= start && correlated).map(|end| Span {
            name: name.clone(),
            trace_id: correlation.clone(),
            span_id: span.to_bytes().to_vec(),
            parent_span_id: parent.map_or_else(Vec::new, |parent| parent.to_bytes().to_vec()),
            kind: SpanKind::Internal.into(),
            start_time_unix_nano: start,
            end_time_unix_nano: end,
            status: Some(Status { code: failure.map_or(StatusCode::Ok, |_| StatusCode::Error).into(), message: failure.unwrap_or_default().to_owned() }),
            attributes: attributes.clone(),
            ..Span::default()
        }));
        logs.push(LogRecord {
            time_unix_nano: ended.unwrap_or(start),
            trace_id: correlation.clone(),
            span_id: correlated.then(|| span.to_bytes().to_vec()).unwrap_or_default(),
            severity_number: failure.map_or(SeverityNumber::Info, |_| SeverityNumber::Error).into(),
            event_name: outcome.map_or("deployment.action.started", |_| "deployment.action.finished").to_owned(),
            body: Some(opentelemetry::Value::String(failure.map_or(name, str::to_owned).into()).into()),
            attributes,
            ..LogRecord::default()
        });
    });
    let revision = revision.id.to_string();
    let (traces, logs): (Vec<_>, Vec<_>) = groups
        .into_iter()
        .map(|((service, machine), (spans, logs))| {
            let attributes = Attributes::from(
                [
                    KeyValue::new(SERVICE_NAMESPACE, backend.to_string()),
                    KeyValue::new(SERVICE_NAME, service.to_owned()),
                    KeyValue::new(DEPLOYMENT_ENVIRONMENT_NAME, environment.to_string()),
                    KeyValue::new(DEPLOYMENT_ID, revision.clone()),
                    KeyValue::new(SERVICE_VERSION, revision.clone()),
                ]
                .into_iter()
                .chain(machine.map(|machine| KeyValue::new(HOST_NAME, machine.to_owned()))),
            )
            .0;
            let resource = Resource { attributes, ..Resource::default() };
            (
                (!spans.is_empty()).then(|| ResourceSpans {
                    resource: Some(resource.clone()),
                    scope_spans: vec![ScopeSpans { scope: Some(scope()), spans, ..ScopeSpans::default() }],
                    ..ResourceSpans::default()
                }),
                ResourceLogs { resource: Some(resource), scope_logs: vec![ScopeLogs { scope: Some(scope()), log_records: logs, ..ScopeLogs::default() }], ..ResourceLogs::default() },
            )
        })
        .unzip();
    [Batch::Traces(ExportTraceServiceRequest { resource_spans: traces.into_iter().flatten().collect() }), Batch::Logs(ExportLogsServiceRequest { resource_logs: logs })]
}

fn span_id(request: Uuid) -> SpanId {
    let (high, low) = request.as_u64_pair();
    let bits = high ^ low;
    SpanId::from_bytes(
        (match bits {
            0 => high,
            _ => bits,
        })
        .to_be_bytes(),
    )
}
