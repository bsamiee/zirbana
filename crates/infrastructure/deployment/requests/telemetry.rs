use core::fmt;
use core::future::pending;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::str::FromStr;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::{env, io};

use bytesize::ByteSize;
use clap::builder::{PossibleValuesParser, TypedValueParser, ValueParser};
use futures::future::{LocalBoxFuture, OptionFuture};
use futures::{FutureExt, StreamExt};
use http::{Method, StatusCode};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::fmt::friendly::SpanPrinter;
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{As, DeserializeFromStr, DisplayFromStr, serde_as, skip_serializing_none};
use strum::VariantArray;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use url::Url;
use zirbana::names::Name;
use zirbana::quantities::{Duration, Size};
use zirbana_monitoring::alerts::{self, Rule};
use zirbana_monitoring::objectives::{BurnRate, ObjectiveReport};
use zirbana_monitoring::probes::{Check, HttpRequest, ProbeIdentity, Target};
use zirbana_monitoring::storage::RetentionSubject;
use zirbana_monitoring::{InvalidSetting, MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::export::Destinations;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::{Forwarding, TelemetryServer};
use zirbana_telemetry::signals::Severity;
use zirbana_telemetry::storage::{self, Filter, FilterVisitor, QueryKind, QueryReport, StoreError};
use zirbana_telemetry::{OtlpExporter, ServiceIdentity, Signal, TelemetryStore};
use zirbana_terminal::process::ExitStatus;

use super::{Arguments, Assignment, At, Folder, Kind, Moment, Operation, Partial, Project, Reply, Unary, operations, request};
use crate::definition::Definition;
use crate::errors::class::FailureClass;
use crate::host::progress::Progress;
use crate::host::{Host, Run};
use crate::observation::alerts::Dispatch;
use crate::observation::{cost, metrics, release};
use crate::{Cancel, DeploymentError, Operator};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An HTTP request header as name:value")]
pub struct HeaderArgument(pub http::HeaderName, pub http::HeaderValue);

impl FromStr for HeaderArgument {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let header = text.split_once(':').and_then(|(name, value)| Some(Self(name.parse().ok()?, value.trim().parse().ok()?)));
        header.ok_or("expected an HTTP header name, a colon and a value in visible ASCII")
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase")]
pub struct ProbeArguments {
    #[arg(long, help = "Name of the probe")]
    pub name: String,
    #[arg(long, help = "Place the probe runs from")]
    pub location: String,
    #[arg(long, help = "OpenTelemetry service namespace of what is probed")]
    pub namespace: String,
    #[arg(long, help = "OpenTelemetry deployment environment of what is probed")]
    pub environment: String,
    #[arg(long, default_value_t = seconds::<60>(), help = "Interval that holds one check")]
    #[serde(default = "seconds::<60>")]
    pub every: Duration,
}

impl ProbeArguments {
    pub fn identity(&self) -> ProbeIdentity<'_> { ProbeIdentity { namespace: &self.namespace, environment: &self.environment, name: &self.name, location: &self.location } }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct History {
    #[arg(long, help = "SQLite observation database. Defaults to `ZIRBANA_OBSERVATIONS`, then the engine's user store")]
    pub history: Option<PathBuf>,
}

impl History {
    pub fn path(self, host: &Host) -> PathBuf { host.history(self.history) }
}

#[serde_as]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase")]
pub struct Receiver {
    #[arg(long, help = "POST live firing and recovery transitions to this URL. Overrides declared receivers on telemetry alert")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[schemars(with = "Option<Url>")]
    pub webhook: Option<Url>,
    #[arg(long, default_value_t = seconds::<10>(), help = "Maximum time for one request to the webhook")]
    #[serde(default = "seconds::<10>")]
    pub webhook_timeout: Duration,
}

impl Receiver {
    fn webhook(self) -> Result<Option<alerts::Receiver>, InvalidSetting> {
        self.webhook.map(|endpoint| alerts::Receiver::webhook("webhook", endpoint, http::HeaderMap::new(), self.webhook_timeout.into())).transpose()
    }
}

#[request(target)]
pub struct Metrics {
    #[arg(long, help = "Send this sample, after any a collector has yet to accept, using its OTLP environment settings")]
    #[serde(default)]
    pub otlp: bool,
    #[arg(long, help = "Store the sample in the local observation history")]
    #[serde(default)]
    pub retain: bool,
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
}

impl Unary for Metrics {
    type Answer = Partial<metrics::Collection>;

    async fn answer(self, context: At<'_, Self>) -> Result<Partial<metrics::Collection>, DeploymentError> {
        let sampled = context.sample().await?;
        let store = TelemetryStore::new(&self.history.path(context.host));
        let unpublished = if self.retain || self.otlp { context.publish(&sampled, &store, self.otlp).await.err() } else { None };
        let unresolved = sampled.has_failures().then_some(DeploymentError::Unresolved("metric samples"));
        Ok(Partial::new(sampled, unpublished.into_iter().chain(unresolved)))
    }
}

#[request(environment)]
pub struct Cost {
    #[command(flatten)]
    pub billed: Option<BillingPeriod>,
}

#[request]
pub struct BillingPeriod {
    #[arg(long = "billed-from", required = false, requires = "until", help = "Read account billing for a date range starting on this UTC date")]
    #[schemars(with = "String", extend("format" = "date"))]
    pub from: Date,
    #[arg(long = "billed-until", required = false, requires = "from", help = "End date excluded from account billing reads")]
    #[schemars(with = "String", extend("format" = "date"))]
    pub until: Date,
}

#[request(environment)]
pub struct ReleaseImport {
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(long, help = "Also export release signals using OpenTelemetry collector settings")]
    #[serde(default)]
    pub otlp: bool,
}

#[skip_serializing_none]
#[derive(Debug, Deserialize, Serialize, JsonSchema, clap::Args)]
pub struct QueryFilters {
    #[arg(long, value_parser = words::<Signal>(), help = "Signal of the batches")]
    pub signal: Option<Signal>,
    #[arg(long, allow_negative_numbers = true, help = "First timestamp to include in RFC 3339 or Unix seconds. Defaults to one hour before --until")]
    pub since: Option<Moment>,
    #[arg(long, allow_negative_numbers = true, help = "Last timestamp to include in RFC 3339 or Unix seconds. Defaults to the current time")]
    pub until: Option<Moment>,
    #[arg(long, help = "Read only what arrived after this batch sequence, the `after` of an earlier report")]
    pub after: Option<i64>,
    #[arg(long, help = "OpenTelemetry service namespace")]
    pub namespace: Option<String>,
    #[arg(long, help = "OpenTelemetry deployment environment")]
    pub environment: Option<String>,
    #[arg(long, help = "Checkout a local record comes from, as <folder>-<digest>")]
    pub checkout: Option<String>,
    #[arg(long, help = "Local session, or another OpenTelemetry session ID")]
    pub session: Option<String>,
    #[arg(long, help = "OpenTelemetry service name")]
    pub service: Option<String>,
    #[arg(long, help = "Process of the app, such as web")]
    pub process: Option<String>,
    #[arg(long, help = "Container name")]
    pub container: Option<String>,
    #[arg(long, help = "OpenTelemetry service instance ID")]
    pub instance: Option<String>,
    #[arg(long, help = "Exact HTTP path or host and path on the resource")]
    pub route: Option<String>,
    #[arg(long, help = "OpenTelemetry host name")]
    pub host: Option<String>,
    #[arg(long, help = "OpenTelemetry deployment ID")]
    pub deployment: Option<String>,
    #[arg(long, help = "OpenTelemetry trace ID, 32 hexadecimal characters")]
    pub trace: Option<String>,
    #[arg(long, value_parser = words::<Severity>(), help = "Lowest severity of a log record")]
    pub severity: Option<Severity>,
    #[arg(long, help = "Words in the body of a log record, the last one matched from its start")]
    pub contains: Option<String>,
    #[arg(long, help = "Name of a metric")]
    pub metric: Option<String>,
    #[arg(long, help = "Event name of a log record")]
    pub event: Option<String>,
    #[arg(long = "attribute", value_name = "NAME=VALUE", help = "Attribute a record has. Repeat it for each one that has to match")]
    #[serde(default, serialize_with = "attribute_map", skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Assignment<String, String>>")]
    pub attributes: Vec<Assignment<String, String>>,
    #[arg(long, help = "Workload whose routes count for releases, such as app:api/process:web")]
    pub target: Option<String>,
    #[arg(long, help = "Period each sample of a series covers, by default the whole range, or each period of a release, by default a minute")]
    pub step: Option<Duration>,
    #[arg(long, help = "Continue at the returned cursor for an earlier batch")]
    pub before: Option<i64>,
    #[arg(long, help = "Maximum records per report. Defaults to 100")]
    pub limit: Option<NonZero<u32>>,
    #[arg(long, requires = "deployment", conflicts_with = "before", help = "Compare timings and errors with this deployment ID")]
    pub baseline: Option<String>,
}

#[request]
pub struct Query {
    #[arg(value_parser = words::<QueryKind>(), help = "Kind of record. Defaults to batches, or to services with a baseline")]
    pub kind: Option<QueryKind>,
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(long, conflicts_with = "history", help = "Read the shared observation store of this named environment")]
    pub shared: Option<Name>,
    #[arg(long, conflicts_with = "shared", help = "Keep reporting what arrives, also from other processes")]
    #[serde(skip)]
    pub follow: bool,
    #[command(flatten)]
    #[serde(flatten)]
    pub filters: QueryFilters,
}

impl Arguments for Query {
    type On = Project;

    fn on(&self) -> Project { if self.shared.is_some() { Project::Required } else { Project::Directory } }
}

impl Operation for Query {
    type Report<'answer> = QueryReport;
    type Output = QueryReport;

    async fn perform(self, Folder { run, host }: At<'_, Self>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let kind = self.kind.unwrap_or_else(|| self.filters.baseline.as_ref().map_or_default(|_| QueryKind::Services));
        kind.visit(Reading { query: self, run, host, reply }).await.map(|()| Ok(ExitStatus::Exited(0)))
    }
}

struct Reading<'run> {
    query: Query,
    run: &'run Run,
    host: &'run Host,
    reply: &'run mut dyn Reply<Query>,
}

impl<'run> FilterVisitor for Reading<'run> {
    type Output = LocalBoxFuture<'run, Result<(), DeploymentError>>;

    fn visit<F: Filter>(self) -> Self::Output {
        let Self { query: Query { history, shared, follow, filters, .. }, run, host, reply } = self;
        async move {
            let query = zirbana::decoding::read::<storage::Query<F>>(&serde_json::to_vec(&filters)?).map_err(|error| StoreError::Query(format!("{}: {error}", F::KIND)))?;
            let query = storage::Query { limit: query.limit.or(NonZero::new(100)), ..query };
            let Some(shared) = shared else {
                let store = TelemetryStore::new(&history.path(host));
                if !follow {
                    return reply.send(&F::report(run.bounded(async || store.read(&query, Timestamp::now()).await.map_err(DeploymentError::from)).await?));
                }
                let following = async || {
                    let mut pages = pin!(store.follow(query));
                    while let Some(page) = pages.next().await {
                        reply.send(&F::report(page?))?;
                    }
                    Ok::<_, DeploymentError>(())
                };
                return run.serve(following).await;
            };
            let searching = async |operator: &Operator<'_>| {
                let [backend, environment] = [operator.document.backend.to_string(), operator.name().to_string()];
                let of_environment = |origin: ServiceIdentity| ServiceIdentity { namespace: origin.namespace.or(Some(backend)), environment: origin.environment.or(Some(environment)), ..origin };
                let origin = if F::KIND == QueryKind::Exports { query.origin } else { of_environment(query.origin) };
                let query = storage::Query { origin, ..query };
                operator.run.bounded(async || operator.search(&query).await).await
            };
            reply.send(&F::report(Definition::load(run, host).await?.operate(run, host, &shared, searching).await?))
        }
        .boxed_local()
    }
}

#[request(Project::Directory)]
pub struct Probe {
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[command(flatten)]
    #[serde(flatten)]
    pub identity: ProbeArguments,
    #[arg(help = "Address to probe, as http://, https://, tcp://host:port or tls://host:port")]
    #[serde(deserialize_with = "As::<DisplayFromStr>::deserialize")]
    #[schemars(with = "Url")]
    pub endpoint: Url,
    #[command(flatten)]
    #[schemars(description = "What is asked of an HTTP or HTTPS address, and which statuses are accepted")]
    pub http: Option<HttpArguments>,
    #[arg(long = "check-timeout", help = "Maximum time for one check. Defaults to the cadence")]
    pub timeout: Option<Duration>,
    #[arg(long, help = "Continue probing on the stated cadence")]
    #[serde(skip)]
    pub watch: bool,
}

#[request]
pub struct HttpArguments {
    #[arg(long, help = "HTTP method. Defaults to GET")]
    #[serde(default, deserialize_with = "As::<Option<DisplayFromStr>>::deserialize")]
    #[schemars(with = "Option<String>")]
    pub method: Option<Method>,
    #[arg(long = "header", value_name = "NAME:VALUE", help = "Send an HTTP request header. Repeat for multiple headers")]
    #[serde(default)]
    pub headers: Vec<HeaderArgument>,
    #[arg(long, help = "First accepted status")]
    #[serde(default, deserialize_with = "As::<Option<DisplayFromStr>>::deserialize")]
    #[schemars(with = "Option<String>")]
    pub expect_from: Option<StatusCode>,
    #[arg(long, help = "Last accepted status")]
    #[serde(default, deserialize_with = "As::<Option<DisplayFromStr>>::deserialize")]
    #[schemars(with = "Option<String>")]
    pub expect_to: Option<StatusCode>,
}

impl HttpArguments {
    fn request(self, endpoint: Url) -> HttpRequest {
        let (Self { method, headers, expect_from, expect_to }, stated) = (self, HttpRequest::from(endpoint));
        let expected = expect_from.unwrap_or(*stated.expected.start())..=expect_to.unwrap_or(*stated.expected.end());
        HttpRequest { method: method.unwrap_or(stated.method), headers: headers.into_iter().map(|HeaderArgument(name, value)| (name, value)).collect(), expected, ..stated }
    }
}

impl Operation for Probe {
    type Report<'answer> = Check<'answer>;
    type Output = Check<'static>;

    async fn perform(self, Folder { run, host }: At<'_, Self>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let Self { history, identity, endpoint, http, timeout, watch } = self;
        let target = match http {
            Some(http) => Target::Http(http.request(endpoint)),
            None => Target::try_from(endpoint)?,
        };
        let probe = zirbana_monitoring::Probe::new(identity.identity(), target, &[], identity.every.into())?.timeout(timeout.unwrap_or(identity.every).into());
        let store = MonitoringStore::new(&history.path(host));
        let mut record = async |check: Check<'_>| {
            let sent = reply.send(&check);
            store.record_checks(check.probe, [&check]).await?;
            sent.map(|()| check.failure.is_none())
        };
        if watch {
            let watching = async || {
                let mut checks = pin!(probe.checks());
                while let Some(check) = checks.next().await {
                    record(check).await?;
                }
                Ok::<_, DeploymentError>(())
            };
            run.serve(watching).await?;
        } else {
            let unanswered = || DeploymentError::reported(FailureClass::Unavailable, "the endpoint did not answer as the probe expects");
            run.bounded(async || record(probe.check().await).await?.ok_or_else(unanswered)).await?;
        }
        Ok(Ok(ExitStatus::Exited(0)))
    }
}

#[request(Project::Directory)]
pub struct Evaluation {
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(help = "Name of the objective, such as pages. It tells its alerts from those of other objectives for the same probe")]
    pub objective: Name,
    #[command(flatten)]
    #[serde(flatten)]
    pub identity: ProbeArguments,
    #[arg(long, help = "Target availability as a fraction between zero and one")]
    #[schemars(with = "f64")]
    pub target: Decimal,
    #[arg(long, default_value_t = seconds::<604_800>(), help = "Period the objective covers")]
    #[serde(default = "seconds::<604_800>")]
    pub window: Duration,
    #[arg(long, help = "Report on a period ending at this RFC 3339 or Unix timestamp. Omit to evaluate live and send alerts")]
    pub until: Option<Moment>,
    #[arg(long = "alert", help = "Alert rule as name=budget:short-window:long-window. Both names identify the alert when its settings change")]
    #[serde(default, deserialize_with = "As::<Vec<DisplayFromStr>>::deserialize")]
    #[schemars(with = "Vec<String>")]
    pub alerts: Vec<Rule<BurnRate>>,
    #[command(flatten)]
    #[serde(flatten)]
    pub receiver: Receiver,
}

impl Operation for Evaluation {
    type Report<'answer> = ObjectiveReport<'answer>;
    type Output = ObjectiveReport<'static>;

    async fn perform(self, Folder { run, host }: At<'_, Self>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let Self { history, objective, identity, target, window, until, alerts, receiver } = self;
        let objective = ServiceLevelObjective::new(objective.to_string(), target, window.into(), identity.every.into(), alerts)?;
        let receiver = until.is_none().then(|| receiver.webhook()).transpose()?.flatten();
        let (store, probe) = (MonitoringStore::new(&history.path(host)), identity.identity());
        let evaluating = async || {
            let now = Timestamp::now();
            let report = store.evaluate(probe, &objective, until.map_or(now, |moment| moment.0), now).await?;
            let sent = reply.send(&report);
            let telling = receiver.map(async |receiver| run.tell(&store, &report.definition(), &report.evaluation(), report.through, &[receiver]).await);
            DeploymentError::all(sent.err().into_iter().chain(OptionFuture::from(telling).await.and_then(Result::err)))
        };
        run.bounded(evaluating).await.map(|()| Ok(ExitStatus::Exited(0)))
    }
}

#[request(environment, "The named environment, whose `alert` rules are judged")]
pub struct Thresholds {
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(long, allow_negative_numbers = true, help = "Report at this RFC 3339 or Unix timestamp. Omit to evaluate live and send alerts")]
    pub until: Option<Moment>,
    #[arg(long, value_name = "NAME=VALUE", help = "End the alerts of every series with this attribute, such as host.name of a removed machine. Repeat it to name one subject by more attributes")]
    #[serde(default)]
    pub end: Vec<Assignment<String, String>>,
    #[command(flatten)]
    #[serde(flatten)]
    pub receiver: Receiver,
}

impl Unary for Thresholds {
    type Answer = Partial<ThresholdReport>;

    async fn answer(self, operator: At<'_, Self>) -> Result<Partial<ThresholdReport>, DeploymentError> {
        let Self { history, until, end, receiver, .. } = self;
        let live = || {
            let (ended, timeout) = (end.into_iter().map(|Assignment(name, value)| (name, value)).collect(), receiver.webhook_timeout.into());
            Ok::<_, DeploymentError>(Dispatch { ended, receiver: receiver.webhook()?, timeout })
        };
        let dispatch = until.is_none().then(live).transpose()?;
        operator.judge_alerts(&history.path(operator.host), until.map_or_else(Timestamp::now, |moment| moment.0), dispatch).await.map(Into::into)
    }
}

#[request(Project::Directory)]
pub struct Retention {
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(
        long,
        value_name = "SUBJECT=AGE",
        help = "Keep a signal, `checks` or `alerts` this long, such as logs=30d. Repeat it for each. Batches that wait for export expire too, and the age of checks bounds the window of an objective"
    )]
    #[serde(default)]
    pub keep: Vec<Assignment<RetentionSubject, Duration>>,
    #[arg(long, value_name = "DESTINATION", help = "Stop owing the batches that wait for this destination, such as backend/environment of a collector that is gone")]
    pub abandon: Option<String>,
}

impl Unary for Retention {
    type Answer = RetentionReport;

    async fn answer(self, Folder { run, host }: At<'_, Self>) -> Result<RetentionReport, DeploymentError> {
        let Self { history, keep, abandon } = self;
        let (path, now) = (history.path(host), Timestamp::now());
        let (telemetry, monitoring) = (TelemetryStore::new(&path), MonitoringStore::new(&path));
        let retaining = async || {
            if !keep.is_empty() {
                monitoring.retain(keep.iter().map(|&Assignment(subject, age)| (subject, age.into())), now).await?;
            }
            OptionFuture::from(abandon.as_deref().map(|destination| telemetry.abandon(destination, now))).await.transpose()?;
            let signals = telemetry.retention().await?.into_iter().map(|(signal, limits)| (RetentionSubject::Signal(signal), limits.age));
            Ok::<_, DeploymentError>(RetentionReport(signals.chain(monitoring.retention().await?).collect()))
        };
        run.bounded(retaining).await
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct RetentionReport(pub BTreeMap<RetentionSubject, core::time::Duration>);

impl fmt::Display for RetentionReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.iter().try_for_each(|(subject, age)| writeln!(out, "{subject} · {}", SpanPrinter::new().unsigned_duration_to_string(age))) }
}

#[request(Project::Directory)]
pub struct Serve {
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(long, default_value_t = Serve::address(), help = "Address to listen at")]
    #[serde(default = "Serve::address")]
    pub bind: SocketAddr,
    #[arg(long, help = format!("Maximum encoded and decoded OTLP body size. Defaults to {}", ByteSize(Limits::default().body_bytes.get())))]
    pub request_bytes: Option<Size>,
    #[arg(long, help = format!("Maximum concurrent exports and, separately, maximum concurrent queries. Defaults to {}", Limits::default().requests))]
    pub in_flight: Option<NonZero<u16>>,
    #[arg(long, help = "Time one export or query may take, its wait included")]
    pub request_timeout: Option<Duration>,
    #[arg(long, value_name = "DESTINATION", help = "Forward received telemetry to the collector configured by OTEL_EXPORTER_OTLP_* and retry pending exports for this destination")]
    pub otlp: Option<String>,
}

impl Serve {
    fn address() -> SocketAddr { (Ipv4Addr::LOCALHOST, TelemetryServer::PORT.get()).into() }
}

impl Operation for Serve {
    type Report<'answer> = Dashboard;
    type Output = Dashboard;

    const KIND: Kind = Kind::Watch { overlaps: false };

    async fn perform(self, Folder { run, host }: At<'_, Self>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let Self { history, bind, request_bytes, in_flight, request_timeout, otlp } = self;
        let defaults = Limits::default();
        let limits = Limits {
            body_bytes: request_bytes.map_or(defaults.body_bytes, |Size(bytes)| bytes),
            requests: in_flight.unwrap_or(defaults.requests),
            timeout: request_timeout.map_or(defaults.timeout, Into::into),
        };
        let exporter = otlp.map(|destination| OtlpExporter::new(&Destinations::default(), env::vars_os()).map(|exporter| (destination, exporter))).transpose()?;
        let listening = |source: io::Error| DeploymentError::from(source).during("listen for telemetry");
        let listener = TcpListener::bind(bind).await.map_err(listening)?;
        let address = listener.local_addr().map_err(listening)?;
        let url = Url::parse(&format!("http://{address}")).map_err(|error| InvalidSetting { setting: "bind", reason: format!("gives no URL. {address}: {error}") })?;
        let store = TelemetryStore::new(&history.path(host));
        store.expire(Timestamp::now()).await?;
        run.progressed(Progress::Dashboard { url: url.clone() });
        reply.send(&Dashboard { url })?;
        reply.settled();
        let (running, stop) = (run.unlimited(), CancellationToken::new());
        let server = TelemetryServer::new(store, limits, Forwarding { destinations: exporter.into_iter().collect(), .. });
        let stopping = async {
            running.interrupted().await;
            stop.cancel();
            pending().await
        };
        let served = tokio::select! {
            served = server.serve(listener, stop.clone().cancelled_owned()) => served,
            unending = stopping => unending,
        };
        served.map_err(|source| DeploymentError::from(source).during("serve the telemetry receiver"))?;
        Ok(Ok(ExitStatus::Exited(0)))
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display("telemetry at {url}\n")]
pub struct Dashboard {
    pub url: Url,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn seconds<const COUNT: u32>() -> Duration { Duration::from_secs(const { NonZero::new(COUNT).unwrap() }) }

fn words<Word: VariantArray + Copy + Send + Sync + Into<&'static str> + FromStr<Err = strum::ParseError>>() -> ValueParser {
    ValueParser::new(PossibleValuesParser::new(Word::VARIANTS.iter().map(|&word| word.into())).try_map(|word| word.parse::<Word>()))
}

fn attribute_map<S: Serializer>(attributes: &[Assignment<String, String>], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_map(attributes.iter().map(|Assignment(name, value)| (name, value)))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    metrics: Create Metrics, "Sample hosts, containers, daemons, databases, queues, routes, certificates and declared Prometheus endpoints";
    cost: Read Cost(billed) = operator.costs(billed.map(|BillingPeriod { from, until }| from..until)) => Partial<cost::Report>, "Report provider catalog tariffs and optional account billing evidence";
    telemetry query: Read Query, "Read retained OpenTelemetry evidence or project a service or error report";
    telemetry probe: Create Probe, "Probe an HTTP, TCP or TLS endpoint from this machine and retain the result";
    telemetry serve: Change Serve, "Serve the dashboard, Prometheus metrics and OpenTelemetry receiver";
    telemetry slo: Change Evaluation, "Evaluate a service level objective against stored independent probes";
    telemetry alert: Change Thresholds, "Judge the declared limits of an environment on its stored metrics, and end the alerts of a subject that is gone";
    telemetry releases: Change ReleaseImport(history, otlp) = operator.import_releases(&TelemetryStore::new(&history.path(operator.host)), otlp) => Partial<release::Import>,
        "Import recorded release operations from a named environment into observation history";
    telemetry retention: Replace Retention, "Show or change how long the observation history keeps each signal and probe checks";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::observation::alerts::ThresholdReport;
