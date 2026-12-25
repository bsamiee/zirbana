use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_proto::tonic::trace::v1::{Span, Status};
use opentelemetry_proto::transform::common::tonic::Attributes;
use serde::Serialize;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Request;
use zirbana_state::records::Revision;
use zirbana_telemetry::signals::{log_record, resource_logs, resource_spans, unix_nanos};
use zirbana_telemetry::storage::{Export, Query, StoreError};
use zirbana_telemetry::{Batch, ServiceIdentity, Signal, TelemetryStore};

use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Import<'document> {
    pub environment: &'document Name,
    pub releases: Vec<Deployment>,
    pub exported: Option<Export>,
}

#[derive(Debug, Serialize)]
pub struct Deployment {
    pub revision: Revision,
    pub ended: Option<Timestamp>,
    pub signals: Vec<StoredSignal>,
}

#[derive(Debug, Serialize)]
pub struct StoredSignal {
    pub signal: Signal,
    pub sequence: Option<i64>,
}

impl fmt::Display for Import<'_> {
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
        self.exported.iter().try_for_each(|Export { accepted, pending, refused, failures, .. }| {
            writeln!(out, "Collector accepted {accepted} batches and refused {}, with {pending} pending", refused.len())?;
            refused.iter().try_for_each(|batch| writeln!(out, "  {} batch {} refused · {}", batch.signal, batch.sequence, batch.reason))?;
            failures.iter().try_for_each(|failure| writeln!(out, "  {} waiting · {}", failure.signal, Report::new(&failure.error)))
        })
    }
}

struct Extent {
    covers: BTreeSet<Name>,
    ended: Option<Timestamp>,
}

struct Release<'state> {
    revision: Revision,
    ended: Option<Timestamp>,
    requests: Vec<(Address, &'state Request<Address>)>,
}

struct Operation<'state> {
    release: Uuid,
    address: Address,
    action: Action,
    id: Uuid,
    began: Timestamp,
    ended: Option<Timestamp>,
    failure: Option<&'state str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn import<'document>(
    run: &Run,
    store: &TelemetryStore,
    destination: Option<&str>,
    document: &'document Document,
    environment: &'document Environment,
    host: &Host,
) -> Result<Import<'document>, DeploymentError> {
    let state = Operator::open(run, document, Some(environment), host, Scope::Access).await?.state().await?;
    let (name, at) = (environment.id.name(), Timestamp::now());
    let read = stream::iter(performed(&state)).map(async |release| {
        let stored = release.stored(store, at).await?;
        let is_missing = |batch: &Batch| !batch.is_empty() && stored.iter().all(|held| held.signal() != batch.signal());
        let missing = release.signals(&document.backend, name).into_iter().filter(is_missing).collect::<Vec<_>>();
        Ok::<_, DeploymentError>((release, stored, missing))
    });
    let releases = read.buffered(run.parallel.get()).and_then(async |(Release { revision, ended, .. }, stored, missing)| {
        let batches = stored.into_iter().map(|batch| (batch, destination.is_some())).chain(missing.into_iter().map(|batch| (batch, true)));
        let signals = stream::iter(batches).then(async |(batch, is_owed)| {
            let recording = is_owed.then(|| store.record(&batch, at, Some(revision.id), destination.as_slice()));
            let sequence = OptionFuture::from(recording).await.transpose()?.flatten();
            Ok::<_, DeploymentError>(StoredSignal { signal: batch.signal(), sequence })
        });
        Ok(Deployment { revision, ended, signals: signals.try_collect().await? })
    });
    Ok(Import { environment: name, releases: releases.try_collect().await?, exported: None })
}

// --- [ATTRIBUTION]

fn performed(state: &Snapshot) -> Vec<Release<'_>> {
    let committed = state.history().rev().map(|held| {
        let revision = held.release.revision;
        (revision, Extent { covers: held.covers, ended: Some(held.at.max(revision.at)) })
    });
    let pending = state.holders().filter_map(|holder| {
        let held = state.unsettled(&zirbana_state::Scope::write([holder]))?;
        Some((held.revision, Extent { covers: app(holder).cloned().into_iter().collect(), ended: None }))
    });
    let extents = committed.chain(pending).into_grouping_map().reduce(|earlier, _, later| Extent { covers: &earlier.covers | &later.covers, ended: later.ended });
    let extents = extents.into_iter().collect::<BTreeMap<_, _>>();
    let during = |address: &Address, request: &Request<Address>| {
        let reached = request.ended.unwrap_or(request.at);
        let open = extents.iter().filter(|(revision, extent)| revision.at <= reached && extent.ended.is_none_or(|ended| reached <= ended));
        open.max_by_key(|(revision, extent)| (app(address).is_some_and(|app| extent.covers.contains(app)), **revision)).map(|(revision, _)| *revision)
    };
    let recorded = state.records.iter().flat_map(|(address, record)| record.requests().map(move |request| (address.clone(), request)));
    let requests = recorded.chain(state.released().map(|(app, request)| (app.child(Segment::Release), request))).unique_by(|(_, request)| request.id);
    let mut requests = grouped::<_, _, Vec<_>>(requests.filter_map(|(address, request)| Some((during(&address, request)?, [(address, request)]))));
    extents.iter().map(|(&revision, extent)| Release { revision, ended: extent.ended, requests: requests.remove(&revision).unwrap_or_default() }).collect()
}

fn app(address: &Address) -> Option<&Name> { if let [Segment::App(name), ..] = address.segments() { Some(name) } else { None } }

// --- [SIGNALS]

impl Release<'_> {
    async fn stored(&self, store: &TelemetryStore, at: Timestamp) -> Result<Vec<Batch>, StoreError> {
        let Some(ended) = self.ended.map(unix_nanos) else { return Ok(Vec::new()) };
        let (root, trace) = (span_id(self.revision.id), self.revision.id.simple().to_string());
        let is_finished = |batch: &Batch| {
            batch.log_records().any(|(_, log)| log.span_id == root && log.time_unix_nano == ended) || batch.spans().any(|(_, span)| span.span_id == root && span.end_time_unix_nano == ended)
        };
        let query = Query { trace: Some(trace), since: Some(Timestamp::UNIX_EPOCH), until: Some(Timestamp::MAX), ..Query::default() };
        Ok(store.batches(&query, at).await?.records.into_iter().map(|stored| stored.batch).filter(is_finished).collect())
    }

    fn signals(&self, backend: &Name, environment: &Name) -> [Batch; 2] {
        let Self { revision, ended, requests } = self;
        let release = revision.id;
        let root = Operation { release, address: Segment::Release.into(), action: Action::Update, id: release, began: revision.at, ended: *ended, failure: None };
        let performed = requests.iter().map(|(address, request)| Operation {
            release,
            address: address.clone(),
            action: request.action,
            id: request.id,
            began: request.at,
            ended: request.ended.map(|at| at.max(request.at)),
            failure: request.outcome.as_ref().and_then(|outcome| outcome.as_ref().err()).map(String::as_str),
        });
        let operations = core::iter::once(root).chain(performed).collect::<Vec<_>>();
        let spans = operations.iter().filter_map(|operation| Some((operation.service(backend, environment), [operation.span()?])));
        let spans = grouped::<_, _, Vec<_>>(spans).into_iter().map(|(service, held)| resource_spans(service.attributes(), held));
        let logs = grouped::<_, _, Vec<_>>(operations.iter().map(|operation| (operation.service(backend, environment), [operation.log()])));
        let logs = logs.into_iter().map(|(service, held)| resource_logs(service.attributes(), held));
        [ExportTraceServiceRequest { resource_spans: spans.collect() }.into(), ExportLogsServiceRequest { resource_logs: logs.collect() }.into()]
    }
}

impl Operation<'_> {
    fn service(&self, backend: &Name, environment: &Name) -> ServiceIdentity {
        let release = self.release.to_string();
        let service = app(&self.address).map_or(env!("CARGO_PKG_NAME"), AsRef::<str>::as_ref);
        let host = if let [Segment::Machine(machine), ..] = self.address.segments() { Some(machine.to_string()) } else { None };
        ServiceIdentity { version: Some(release.clone()), deployment: Some(release), host, ..ServiceIdentity::new(backend.as_ref(), environment.as_ref(), service) }
    }

    fn attributes(&self) -> [KeyValue; 2] { [KeyValue::new("deployment.action.target", self.address.to_string()), KeyValue::new("deployment.action.id", self.id.to_string())] }

    fn span(&self) -> Option<Span> {
        Some(Span {
            name: self.action.to_string(),
            trace_id: self.release.as_bytes().to_vec(),
            span_id: span_id(self.id),
            parent_span_id: if self.id == self.release { Vec::new() } else { span_id(self.release) },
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
