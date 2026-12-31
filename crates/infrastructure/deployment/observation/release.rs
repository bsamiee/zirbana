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
use zirbana_telemetry::signals::{log_record, resource_logs, resource_spans, text, unix_nanos};
use zirbana_telemetry::storage::{BatchFilter, Export, Query};
use zirbana_telemetry::{Batch, ServiceIdentity, TelemetryStore};

use crate::DeploymentError;
use crate::observation::Recorder;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::work::Infrastructure;

// --- [VALUES] --------------------------------------------------------------------------

const ACTION: &str = "deployment.action.id";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Import {
    pub environment: Name,
    pub releases: Vec<Deployment>,
    pub exported: BTreeMap<String, Export<DeploymentError>>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Deployment {
    pub revision: Revision,
    #[schemars(with = "Option<String>")]
    pub ended: Option<Timestamp>,
    #[schemars(description = "Records that the history lacked before this import.")]
    pub added: usize,
}

impl fmt::Display for Import {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{} · {} releases", self.environment, self.releases.len())?;
        self.releases.iter().try_for_each(|Deployment { revision, ended, added }| {
            write!(out, "  {} · {}", revision.at, revision.id)?;
            match ended {
                Some(ended) => write!(out, " · finished {ended}"),
                None => out.write_str(" · unfinished, until an import after it finishes"),
            }?;
            writeln!(out, " · {added} new records")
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
        Self { release, id: request.id, address, action: request.action, began: request.at, ended: request.ended().map(|ended| ended.max(request.at)), failure: request.rejection() }
    }

    fn is_release(&self) -> bool { self.id == self.release }

    fn events(&self, environment: &ServiceIdentity) -> impl Iterator<Item = Batch> {
        let release = self.release.to_string();
        let service = self.address.root().try_as_app_ref().map_or(env!("CARGO_PKG_NAME"), AsRef::<str>::as_ref);
        let host = self.address.root().try_as_machine_ref().map(ToString::to_string);
        let origin = ServiceIdentity { name: Some(service.to_owned()), version: Some(release.clone()), deployment: Some(release), host, ..environment.clone() };
        let traced = self.span().map(|span| Batch::from(resource_spans(origin.attributes(), vec![span])));
        chain!([Batch::from(resource_logs(origin.attributes(), vec![self.log()]))], traced)
    }

    fn attributes(&self) -> impl Iterator<Item = KeyValue> {
        let settled = self.ended.filter(|_| self.is_release()).map(|_| KeyValue::new(DEPLOYMENT_STATUS, self.failure.map_or("succeeded", |_| "failed")));
        chain!([KeyValue::new("deployment.action.target", self.address.to_string()), KeyValue::new(ACTION, self.id.to_string())], settled)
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

fn identity(event: &Batch) -> Option<Uuid> {
    let logs = event.log_records().map(|(_, log)| (&log.attributes, log.event_name.as_str()));
    let (attributes, name) = logs.chain(event.spans().map(|(_, span)| (&span.attributes, ""))).next()?;
    Some(Uuid::new_v5(&text(attributes, ACTION)?.parse().ok()?, name.as_bytes()))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn import_releases(&self, store: &TelemetryStore, otlp: bool) -> Result<(Import, Option<DeploymentError>), DeploymentError> {
        let (releases, exported) = self.export(store, otlp, async |recorder| self.record_releases(recorder).await).await?;
        let unresolved = exported.values().any(|export| !export.is_complete()).then_some(DeploymentError::unresolved("telemetry exports"));
        let exported = exported.into_iter().map(|(destination, export)| (destination, export.map(DeploymentError::from)));
        Ok((Import { environment: self.name().clone(), releases, exported: exported.collect() }, unresolved))
    }

    async fn record_releases(&self, Recorder { store, destinations }: Recorder<'_>) -> Result<Vec<Deployment>, DeploymentError> {
        let (state, origin, at) = (self.state().await?, self.origin(), Timestamp::now());
        let importing = stream::iter(releases(&state)).then(async |Release { revision, ended, operations }| {
            let known = Query { origin: origin.clone(), ..Query::from(BatchFilter { trace: Some(revision.id), ..BatchFilter::default() }) };
            let owed = match destinations {
                [] => Vec::new(),
                [_, ..] => store.read(&known, at).await?.records,
            };
            let events = owed.into_iter().map(|stored| stored.batch).chain(operations.iter().flat_map(|operation| operation.events(&origin)));
            let identified = events.filter_map(|event| Some((identity(&event)?, event)));
            let recording = stream::iter(identified).then(async |(identity, event)| store.record(&event, at, Some(identity), destinations).await);
            let added = recording.try_collect::<Vec<_>>().await?.into_iter().flatten().count();
            Ok::<_, DeploymentError>(Deployment { revision, ended, added })
        });
        importing.try_collect().await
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
