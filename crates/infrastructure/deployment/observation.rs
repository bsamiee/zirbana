use core::fmt::Display;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::env;
use std::path::PathBuf;

use futures::stream::{self, Stream, StreamExt, TryStreamExt};
use http::{HeaderMap, HeaderName, HeaderValue};
use itertools::chain;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::time::{Instant, MissedTickBehavior, interval};
use url::Url;
use zirbana::app::source;
use zirbana::environment::Environment;
use zirbana::errors::{Site, Subject};
use zirbana::names::{self, Endpoint, VariableName};
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind, LOCAL};
use zirbana::telemetry::Telemetry;
use zirbana::values::View;
use zirbana_docker::Project;
use zirbana_provisioning::outputs::Exposed;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::signals::{log_record, resource_attributes, unix_nanos};
use zirbana_telemetry::storage::{Export, RefusedBatch};
use zirbana_telemetry::{Batch, OtlpExporter, Protocol, ServiceIdentity, Signal, TelemetryStore};

use crate::accounts::Secrets;
use crate::accounts::credentials::Secret;
use crate::accounts::requirements::unset;
use crate::definition::values::Values;
use crate::errors::both;
use crate::host::Host;
use crate::host::ownership::{Component, checkout_name};
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::UnitName;
use crate::observation::metrics::Collection;
use crate::operator::Context;
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub mod alerts;
pub(crate) mod collection;
pub(crate) mod comparison;
mod contact;
pub mod cost;
pub(crate) mod duties;
pub(crate) mod load;
pub mod metrics;
pub mod monitoring;
mod monitors;
pub mod release;
pub(crate) mod service;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RESOURCE_ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";
const FRESH_PERIODS: u32 = 3;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, strum::Display, strum::IntoStaticStr)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
enum Source {
    Certificate,
    Container,
    Containers,
    Daemon,
    Docker,
    HostedPostgres,
    Host,
    KeyValue,
    Liveness,
    Pgbouncer,
    Placements,
    Postgres,
    PostgresArchive,
    PostgresSizes,
    PostgresState,
    Prometheus,
    Queue,
    Route,
    RouteTraffic,
    Services,
}

impl Source {
    const LABEL: &'static str = "collection.source";

    fn label(self) -> KeyValue { KeyValue::new(Self::LABEL, <&str>::from(self)) }

    fn failure(self, at: Timestamp, error: impl Display) -> LogRecord {
        LogRecord { observed_time_unix_nano: unix_nanos(at), ..log_record(at, SeverityNumber::Error, "collection.failed", error.to_string(), [self.label()]) }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Recorder<'store> {
    pub(crate) store: &'store TelemetryStore,
    pub(crate) destinations: &'store [&'store str],
}

impl Recorder<'_> {
    pub(crate) async fn record(self, batch: &Batch, received: Timestamp) -> Result<(), DeploymentError> { Ok(self.store.record(batch, received, None, self.destinations).await.map(drop)?) }
}

#[serde_as]
#[derive(Deserialize, Serialize)]
struct Supplied<Declaration> {
    declaration: Declaration,
    #[serde_as(serialize_as = "BTreeMap<_, Exposed>")]
    secrets: BTreeMap<String, SecretString>,
}

impl<Declaration> Supplied<Declaration> {
    fn new<'name>(declaration: Declaration, names: impl Iterator<Item = &'name VariableName>, secrets: &Secrets) -> Self {
        Self { declaration, secrets: names.filter_map(|name| secrets.names.get_key_value(name.as_ref())).map(|(name, secret)| (name.clone(), secret.clone())).collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CADENCE]

fn ticks(period: Duration) -> impl Stream<Item = Instant> {
    let mut clock = interval(period);
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    stream::poll_fn(move |context| clock.poll_tick(context).map(Some))
}

fn before(at: Timestamp, period: Duration, count: u32) -> Timestamp { at.saturating_sub(period.saturating_mul(count)).unwrap_or(Timestamp::MIN) }

// --- [HISTORY]

impl Host {
    pub fn history(&self, stated: Option<PathBuf>) -> PathBuf {
        stated.or_else(|| env::var_os("ZIRBANA_OBSERVATIONS").map(PathBuf::from)).map_or_else(|| EngineHome::User(&self.home).history(), |path| self.root.join(path))
    }
}

impl EngineHome<'_> {
    pub(crate) fn history(self) -> PathBuf { self.path(Location::Store).join("observations.sqlite3") }
}

impl Context<'_> {
    pub async fn publish(&self, sampled: &Collection, store: &TelemetryStore, otlp: bool) -> Result<(), DeploymentError> {
        let ((), exports) = self.export(store, otlp, async |recorder| sampled.retain(recorder, Timestamp::now()).await).await?;
        let incomplete = exports.into_iter().flat_map(|(destination, Export { failures, refused, pending, .. })| {
            let failed = failures.into_iter().map(|(signal, error)| DeploymentError::from(error).during(format!("export {signal} to {destination}"))).collect::<Vec<_>>();
            let refused = refused.into_iter().map(|RefusedBatch { sequence, signal, records, reason }| {
                DeploymentError::reported(FailureClass::Refused, format!("{destination} refused {records} records of {signal} batch {sequence}: {reason}"))
            });
            let awaiting = NonZero::new(pending).map(|pending| DeploymentError::reported(FailureClass::Retry, format!("{pending} telemetry batches still await export to {destination}")));
            chain!(failed, refused, awaiting).collect::<Vec<_>>()
        });
        DeploymentError::all(incomplete)
    }

    async fn export<T>(&self, store: &TelemetryStore, otlp: bool, write: impl AsyncFnOnce(Recorder<'_>) -> Result<T, DeploymentError>) -> Result<(T, BTreeMap<String, Export>), DeploymentError> {
        let subject = format!("{}/{}", self.document.backend, self.name());
        let stores = self.environment.into_iter().flat_map(collection::stores).map(|store| (format!("{subject}/{}", store.on.name()), Some(&store.on))).collect::<Vec<_>>();
        let declared = if stores.is_empty() { vec![(subject, None)] } else { stores };
        let receivers = declared.into_iter().filter(|_| otlp).collect::<BTreeMap<_, _>>();
        let names = receivers.keys().map(String::as_str).collect::<Vec<_>>();
        self.run.bounded(async || both(write(Recorder { store, destinations: &names }).await, self.deliver(store, &receivers).await)).await
    }

    async fn deliver(&self, store: &TelemetryStore, receivers: &BTreeMap<String, Option<&Id<{ Kind::Machine }>>>) -> Result<BTreeMap<String, Export>, DeploymentError> {
        let needs_secrets = receivers.values().any(Option::is_none) && self.telemetry().is_some_and(|telemetry| !telemetry.headers.is_empty());
        let secrets = Secrets::application_if(self.document, self.environment, self.host, needs_secrets).await?;
        let values = Values { secrets: &secrets.names, ..self.values() };
        let exports = stream::iter(receivers).then(async |(name, on)| {
            let exporter = OtlpExporter::new(&values.destinations(*on)?, env::vars_os())?;
            let export = store.deliver(&exporter, name, Timestamp::now()).await?;
            export.warnings.iter().for_each(|warning| tracing::warn!(destination = name, %warning, "OTLP receiver accepted telemetry with a warning"));
            Ok::<_, DeploymentError>((name.clone(), export))
        });
        exports.try_collect().await
    }
}

// --- [DESTINATIONS]

impl Values<'_> {
    pub(crate) fn destinations(&self, on: Option<&Id<{ Kind::Machine }>>) -> Result<Destinations, DeploymentError> {
        let shared = self.environment.and_then(|environment| {
            let own = collection::stores(environment).find(|store| on == Some(&store.on));
            own.or_else(|| collection::stores(environment).next())
        });
        match (shared, View { document: self.document, environment: self.environment }.telemetry()) {
            (Some(store), _) => Ok(collection::receiver(store.endpoint.as_ref().clone())),
            (None, Some(telemetry)) => external(telemetry, self.secrets),
            (None, None) => Ok(Destinations::default()),
        }
    }
}

fn external(telemetry: &Telemetry, secrets: &BTreeMap<String, SecretString>) -> Result<Destinations, DeploymentError> {
    let destination = |url: &Endpoint, protocol: Option<Protocol>| Destination { endpoint: url.as_ref().clone(), protocol };
    let bytes = |limit: Option<Size>, default| limit.map_or(default, |Size(size)| NonZero::<usize>::try_from(size).unwrap_or(NonZero::<usize>::MAX));
    let defaults = Destinations::default();
    let Telemetry { endpoint, protocol, metrics, logs, traces, headers, request, response } = telemetry;
    let signals = [(Signal::Metrics, metrics), (Signal::Logs, logs), (Signal::Traces, traces)];
    Ok(Destinations {
        base: Some(destination(endpoint, *protocol)),
        signals: signals.into_iter().filter_map(|(signal, target)| target.as_ref().map(|export| (signal, destination(&export.endpoint, export.protocol)))).collect(),
        headers: supplied_headers(headers, secrets)?,
        request_bytes: bytes(*request, defaults.request_bytes),
        response_bytes: bytes(*response, defaults.response_bytes),
        ..defaults
    })
}

fn supplied_headers<'declared>(
    declared: impl IntoIterator<Item = (&'declared names::HeaderName, &'declared VariableName)>,
    secrets: &BTreeMap<String, SecretString>,
) -> Result<HeaderMap, DeploymentError> {
    let headers = declared.into_iter().map(|(header, name)| {
        let unsent = || Site::from(Subject::Backend).refuse(format!("{name} holds text that no `{header}` header carries"));
        let text = secrets.get(name.as_ref()).ok_or_else(|| unset(&Secret::Named(name.clone()), Subject::Backend))?;
        let mut value = HeaderValue::try_from(text.expose_secret()).map_err(|_| unsent())?;
        value.set_sensitive(true);
        Ok::<_, DeploymentError>((HeaderName::try_from(header.as_ref()).map_err(|_| unsent())?, value))
    });
    headers.collect()
}

pub(crate) fn session_exporter<'name>(declared: Vec<(String, String)>, receiver: Url, variables: impl Iterator<Item = &'name str>) -> Vec<(String, String)> {
    if !declared.is_empty() {
        return declared;
    }
    let destinations = Destinations::beside(receiver, variables);
    let delays = [(Signal::Traces, "OTEL_BSP_SCHEDULE_DELAY", "1000"), (Signal::Metrics, "OTEL_METRIC_EXPORT_INTERVAL", "10000")];
    let delays = delays.into_iter().filter(|(signal, ..)| destinations.base.is_some() || destinations.signals.contains_key(signal));
    destinations.variables().chain(delays.map(|(_, name, millis)| (name.to_owned(), millis.to_owned()))).collect()
}

// --- [ORIGINS]

impl Context<'_> {
    pub(crate) fn origin(&self) -> ServiceIdentity { origin(&self.project, self.environment) }
}

pub(crate) fn origin(project: &Project, environment: Option<&Environment>) -> ServiceIdentity {
    let backend = project.name.split_once('.').map_or(project.name.as_str(), |(backend, _)| backend);
    let (environment, checkout) = environment.map_or_else(|| (LOCAL, Some(checkout_name(project))), |named| (named.id.name().as_ref(), None));
    ServiceIdentity { namespace: Some(backend.to_owned()), environment: Some(environment.to_owned()), checkout: checkout.map(str::to_owned), ..ServiceIdentity::default() }
}

pub(crate) fn container_name<'name>(component: Option<&Component>, label: Option<&'name str>, own: Option<&'name str>) -> Option<&'name str> {
    match component {
        Some(Component::Process { replica: Some(_), .. }) => own.or(label),
        _ => label.or(own),
    }
}

pub(crate) fn workload(machine: &ServiceIdentity, component: Option<&Component>, container: Option<&str>, release: Option<&str>) -> ServiceIdentity {
    let (name, process) = match component {
        Some(Component::Process { process, .. }) => (Some(process.app.name().to_string()), Some(process.process.to_string())),
        Some(Component::Container(id)) => (Some(id.name().to_string()), None),
        Some(Component::Service { instance, .. }) => (Some(instance.to_string()), None),
        Some(ingress @ (Component::Ingress | Component::Tunnel(_))) => (Some(ingress.to_string()), None),
        None => (container.map(str::to_owned), None),
    };
    let [container, release] = [container, release].map(|name| name.map(str::to_owned));
    ServiceIdentity { name, process, container: container.clone(), instance: container, version: release.clone(), deployment: release, ..machine.clone() }
}

pub(crate) fn unit(machine: &ServiceIdentity, project: &Project, service: &str) -> ServiceIdentity {
    let name = UnitName::read(project, service).map_or_else(|| service.to_owned(), |unit| unit.to_string());
    ServiceIdentity { name: Some(name), instance: Some(service.to_owned()), ..machine.clone() }
}

pub(crate) fn instrumentation(service: &ServiceIdentity, exporter: &[(String, String)], source: &source::Source) -> Vec<(String, String)> {
    let runtime = match source {
        source::Source::Base(source::Base::Node(_)) => Some(("OTEL_NODE_RESOURCE_DETECTORS", "host,os,process,env".to_owned())),
        source::Source::Base(source::Base::Python(_)) => Some(("OTEL_PYTHON_LOG_CORRELATION", "true".to_owned())),
        source::Source::Base(source::Base::Rust(_) | source::Base::Dotnet(_)) | source::Source::Files(_) | source::Source::Dockerfile(_) | source::Source::Image(_) => None,
    };
    let name = service.name.clone().map(|name| ("OTEL_SERVICE_NAME", name));
    let own = name.into_iter().chain([(RESOURCE_ATTRIBUTES, resource_attributes(service.attributes()))]).chain(runtime);
    own.map(|(variable, value)| (variable.to_owned(), value)).chain(exporter.iter().cloned()).collect()
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use contact::{Contacts, Observer};
