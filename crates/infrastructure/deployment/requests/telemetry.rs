use core::num::NonZero;
use core::pin::pin;
use core::str::FromStr;
use core::{fmt, iter};
use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::builder::{PossibleValuesParser, TypedValueParser, ValueParser};
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use http::{Method, StatusCode};
use itertools::Itertools;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::fmt::friendly::SpanPrinter;
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, DisplayFromStr, serde_as, skip_serializing_none};
use strum::VariantArray;
use url::Url;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana::reference::LOCAL;
use zirbana_monitoring::alerts::{self, Alert, Coverage, Rule};
use zirbana_monitoring::objectives::BurnRate;
use zirbana_monitoring::probes::{Check, HttpRequest, ProbeIdentity, Target};
use zirbana_monitoring::storage::{DeliveryError, Destination, MetricRule, Reading};
use zirbana_monitoring::thresholds::ThresholdState;
use zirbana_monitoring::{InvalidSetting, MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::signals::Severity;
use zirbana_telemetry::storage::{self, BatchFilter, ErrorFilter, QueryKind, QueueQuery, RouteFilter, SeriesFilter, ServiceFilter, StoreError, TraceFilter};
use zirbana_telemetry::{ServiceIdentity, Signal, TelemetryStore};

use super::{Moment, Project, Reply, declared, report_variants};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::errors::class::FailureClass;
use crate::host::progress::Progress;
use crate::host::{Host, Run};
use crate::observation::monitoring::notifications::ReceiverSettings;
use crate::observation::{self, history_path, metrics};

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
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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
    #[must_use]
    pub fn identity(&self) -> ProbeIdentity<'_> { ProbeIdentity { namespace: &self.namespace, environment: &self.environment, name: &self.name, location: &self.location } }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct History {
    #[arg(long, help = "SQLite observation database. Defaults to `ZIRBANA_OBSERVATIONS`, then the engine's user store")]
    pub history: Option<PathBuf>,
}

impl History {
    #[must_use]
    pub fn path(self, host: &Host) -> PathBuf { history_path(host, self.history) }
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
    fn webhook(self) -> Result<Option<Destination<'static>>, InvalidSetting> {
        let receiver = self.webhook.map(|endpoint| zirbana_monitoring::storage::Receiver::webhook(endpoint, http::HeaderMap::new(), self.webhook_timeout.into()));
        Ok(receiver.transpose()?.map(|receiver| Destination { name: "webhook", receiver, .. }))
    }
}

#[derive(Debug, Clone, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An attribute of a series as name=value")]
pub struct Attribute(pub String, pub String);

impl FromStr for Attribute {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.split_once('=').map(|(name, value)| Self(name.to_owned(), value.to_owned())).ok_or("expected the name of an attribute, `=` and its value")
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Metrics {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: crate::definition::target::Target,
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

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Cost {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[command(flatten)]
    pub billed: Option<BillingPeriod>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BillingPeriod {
    #[arg(long = "billed-from", required = false, requires = "until", help = "Read account billing for a date range starting on this UTC date")]
    #[schemars(with = "String", extend("format" = "date"))]
    pub from: Date,
    #[arg(long = "billed-until", required = false, requires = "from", help = "End date excluded from account billing reads")]
    #[schemars(with = "String", extend("format" = "date"))]
    pub until: Date,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct ReleaseImport {
    #[arg(help = "The named environment")]
    pub environment: Name,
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
    #[arg(long, help = "Period each sample of a series covers. Defaults to the latest value alone")]
    pub step: Option<Duration>,
    #[arg(long, help = "Continue at the returned cursor for an earlier batch")]
    pub before: Option<i64>,
    #[arg(long, help = "Maximum records per report. Defaults to 100")]
    pub limit: Option<NonZero<u32>>,
    #[arg(long, requires = "deployment", conflicts_with = "before", help = "Compare timings and errors with this deployment ID")]
    pub baseline: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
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

report_variants!(QueryReport {
    Batches(storage::Page<storage::StoredBatch>),
    Errors(storage::Page<storage::ErrorGroup>),
    Exports(storage::Queues),
    Routes(storage::Page<storage::RouteStatistics>),
    Series(storage::Page<storage::StoredSeries>),
    #[from(skip)]
    Services(storage::Page<storage::RouteStatistics>),
    Traces(storage::Page<storage::Trace>),
});

#[serde_as]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Probe {
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[command(flatten)]
    pub identity: ProbeArguments,
    #[arg(help = "Address to probe, as http://, https://, tcp://host:port or tls://host:port")]
    #[serde_as(as = "DisplayFromStr")]
    #[schemars(with = "Url")]
    pub endpoint: Url,
    #[arg(long, help = "HTTP method. Defaults to GET")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[schemars(with = "Option<String>")]
    pub method: Option<Method>,
    #[arg(long = "header", value_name = "NAME:VALUE", help = "Send an HTTP request header. Repeat for multiple headers")]
    #[serde(default)]
    pub headers: Vec<HeaderArgument>,
    #[arg(long = "check-timeout", help = "Maximum time for one check. Defaults to the cadence")]
    pub timeout: Option<Duration>,
    #[arg(long, help = "First accepted status")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[schemars(with = "Option<String>")]
    pub expect_from: Option<StatusCode>,
    #[arg(long, help = "Last accepted status")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[schemars(with = "Option<String>")]
    pub expect_to: Option<StatusCode>,
    #[arg(long, help = "Continue probing on the stated cadence")]
    #[serde(skip)]
    pub watch: bool,
}

#[serde_as]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Evaluation {
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(help = "Name of the objective, such as pages. It tells its alerts from those of other objectives for the same probe")]
    pub objective: Name,
    #[command(flatten)]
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
    #[serde(default)]
    #[serde_as(as = "Vec<DisplayFromStr>")]
    #[schemars(with = "Vec<String>")]
    pub alerts: Vec<Rule<BurnRate>>,
    #[command(flatten)]
    #[serde(flatten)]
    pub receiver: Receiver,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Thresholds {
    #[arg(help = "The named environment, whose `alert` rules are judged")]
    pub environment: Name,
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(long, allow_negative_numbers = true, help = "Report at this RFC 3339 or Unix timestamp. Omit to evaluate live and send alerts")]
    pub until: Option<Moment>,
    #[arg(long, value_name = "NAME=VALUE", help = "End the alerts of every series with this attribute, such as host.name of a removed machine. Repeat it to name one subject by more attributes")]
    #[serde(default)]
    pub end: Vec<Attribute>,
    #[command(flatten)]
    #[serde(flatten)]
    pub receiver: Receiver,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct ThresholdReport(pub Vec<Alert<ThresholdState>>);

impl fmt::Display for ThresholdReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|Alert { rule, subject, state, evidence, .. }| {
            write!(out, "{rule} · {} · {state}", subject.iter().format_with(" ", |(name, value), shown| shown(&format_args!("{name}={value}"))))?;
            evidence.latest.iter().try_for_each(|(at, value)| write!(out, " · {value} at {at}"))?;
            writeln!(out)
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(value_parser = words::<Signal>(), help = "Signal whose limits change")]
    pub signal: Option<Signal>,
    #[arg(long, requires = "signal", help = "Keep batches received within this period, including batches waiting for export")]
    pub age: Option<Duration>,
    #[arg(long, help = "Keep probe checks started within this period, which bounds the window of an objective")]
    pub checks: Option<Duration>,
    #[arg(long, value_name = "DESTINATION", help = "Stop owing the batches that wait for this destination, such as backend/environment of a collector that is gone")]
    pub abandon: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct RetentionReport(pub BTreeMap<String, core::time::Duration>);

impl fmt::Display for RetentionReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.iter().try_for_each(|(subject, age)| writeln!(out, "{subject} · {}", SpanPrinter::new().unsigned_duration_to_string(age))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn seconds<const COUNT: u32>() -> Duration { Duration::from_secs(const { NonZero::new(COUNT).unwrap() }) }

fn words<Word: VariantArray + Copy + Send + Sync + Into<&'static str> + FromStr<Err = strum::ParseError>>() -> ValueParser {
    ValueParser::new(PossibleValuesParser::new(Word::VARIANTS.iter().map(|&word| word.into())).try_map(|word| word.parse::<Word>()))
}

pub(super) async fn sample(Metrics { environment, otlp, retain, history }: Metrics, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Metrics>) -> Result<(), DeploymentError> {
    declared(lifetime, host, environment.name(), async |run, document| {
        let sampled = metrics::collect(run, document, &environment, host).await?;
        let published = OptionFuture::from((retain || otlp).then(|| observation::publish(run, &sampled, document, &environment, host, history.path(host), otlp))).await;
        let sent = reply.send(&sampled);
        let unresolved = sampled.has_failures().then_some(DeploymentError::Unresolved("metric samples"));
        DeploymentError::all(iter::once(sent).chain(published).filter_map(Result::err).chain(unresolved))
    })
    .await
}

pub(super) async fn cost(Cost { environment, billed }: Cost, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Cost>) -> Result<(), DeploymentError> {
    let dates = billed.map(|BillingPeriod { from, until }| from..until);
    declared(lifetime, host, Some(&environment), async |run, document| {
        let costs = run.observing(async || observation::cost::read(run, document, &environment, host, dates).await).await?;
        reply.send_partial(costs, |costs| costs.is_partial().then_some(DeploymentError::Unresolved("cost observations")))
    })
    .await
}

pub(super) async fn import(ReleaseImport { environment, history, otlp }: ReleaseImport, lifetime: &Run, host: &Host, reply: &mut dyn Reply<ReleaseImport>) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let imported = observation::import_releases(run, &TelemetryStore::new(&history.path(host)), otlp, document, &environment, host).await?;
        reply.send_partial(imported, |imported| imported.exported.is_some_and(|export| !export.is_complete()).then_some(DeploymentError::Unresolved("telemetry exports")))
    })
    .await
}

pub(super) async fn query(request: Query, lifetime: &Run, client: &Host, reply: &mut dyn Reply<Query>) -> Result<(), DeploymentError> {
    match request.kind.unwrap_or_else(|| request.filters.baseline.as_ref().map_or_default(|_| QueryKind::Services)) {
        QueryKind::Batches => report::<BatchFilter, _>(request, lifetime, client, |page| reply.send(&QueryReport::Batches(page))).await,
        QueryKind::Errors => report::<ErrorFilter, _>(request, lifetime, client, |page| reply.send(&QueryReport::Errors(page))).await,
        QueryKind::Exports => {
            let Query { history, shared, follow, filters, .. } = request;
            (!follow).ok_or_else(|| InvalidSetting { setting: "follow", reason: "reports records that arrive, and an export queue has none".to_owned() })?;
            reply.send(&QueryReport::Exports(&ask(filtered::<QueueQuery>(&filters)?, history, shared, lifetime, client, |queues, _, _| queues).await?))
        }
        QueryKind::Routes => report::<RouteFilter, _>(request, lifetime, client, |page| reply.send(&QueryReport::Routes(page))).await,
        QueryKind::Series => report::<SeriesFilter, _>(request, lifetime, client, |page| reply.send(&QueryReport::Series(page))).await,
        QueryKind::Services => report::<ServiceFilter, _>(request, lifetime, client, |page| reply.send(&QueryReport::Services(page))).await,
        QueryKind::Traces => report::<TraceFilter, _>(request, lifetime, client, |page| reply.send(&QueryReport::Traces(page))).await,
    }
}

async fn report<F, R: Send>(request: Query, lifetime: &Run, client: &Host, mut send: impl FnMut(&storage::Page<R>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError>
where storage::Query<F>: storage::Request<Response = storage::Page<R>> {
    let Query { history, shared, follow, filters, .. } = request;
    let query = filtered::<storage::Query<F>>(&filters)?;
    if follow {
        let store = TelemetryStore::new(&history.path(client));
        return lifetime
            .held(async || {
                let mut pages = pin!(store.follow(query));
                while let Some(page) = pages.next().await {
                    send(&page?)?;
                }
                Ok(())
            })
            .await;
    }
    let of_environment = |query: storage::Query<F>, document: &Document, environment: &Environment| {
        let namespace = query.origin.namespace.or_else(|| Some(document.backend.to_string()));
        let environment = query.origin.environment.or_else(|| Some(environment.id.name().to_string()));
        storage::Query { origin: ServiceIdentity { namespace, environment, ..query.origin }, ..query }
    };
    send(&ask(query, history, shared, lifetime, client, of_environment).await?)
}

async fn ask<Q: storage::Request>(
    request: Q,
    history: History,
    shared: Option<Name>,
    lifetime: &Run,
    client: &Host,
    within: impl FnOnce(Q, &Document, &Environment) -> Q,
) -> Result<Q::Response, DeploymentError> {
    let Some(shared) = shared else {
        let store = TelemetryStore::new(&history.path(client));
        return lifetime.bounded(async || store.read(&request, Timestamp::now()).await.map_err(DeploymentError::from)).await;
    };
    declared(lifetime, client, Some(&shared), async |run, document| {
        let environment = crate::definition::target::environment(document, &shared)?;
        let request = within(request, document, environment);
        run.bounded(async || observation::collection::search(environment, &request).await).await
    })
    .await
}

fn filtered<Q: storage::Request>(filters: &QueryFilters) -> Result<Q, DeploymentError> {
    Ok(zirbana::decoding::read(&serde_json::to_vec(filters)?).map_err(|error| StoreError::Query(format!("{}: {error}", Q::KIND)))?)
}

pub(super) const fn query_project(query: &Query) -> Project {
    match query.shared {
        Some(_) => Project::Required,
        None => Project::Directory,
    }
}

pub(super) async fn probe(request: Probe, run: &Run, host: &Host, reply: &mut dyn Reply<Probe>) -> Result<(), DeploymentError> {
    let Probe { history, identity, endpoint, method, headers, timeout, expect_from, expect_to, watch } = request;
    let is_http = method.is_some() || !headers.is_empty() || expect_from.is_some() || expect_to.is_some();
    let target = match Target::try_from(endpoint)? {
        Target::Http(stated) => Ok(Target::Http(HttpRequest {
            method: method.unwrap_or(stated.method),
            headers: headers.into_iter().map(|HeaderArgument(name, value)| (name, value)).collect(),
            expected: expect_from.unwrap_or(*stated.expected.start())..=expect_to.unwrap_or(*stated.expected.end()),
            ..stated
        })),
        Target::Tcp(_) | Target::Tls(_) if is_http => Err(InvalidSetting { setting: "endpoint", reason: "takes a method, headers and statuses over HTTP alone".to_owned() }),
        target => Ok(target),
    }?;
    let probe = zirbana_monitoring::Probe::new(identity.identity(), target, &[], identity.every.into())?.timeout(timeout.unwrap_or(identity.every).into());
    let store = MonitoringStore::new(&history.path(host));
    let mut record = async |check: Check<'_>| {
        let sent = reply.send(&check);
        store.record_check(&check).await?;
        sent.map(|()| check.failure.is_none())
    };
    if watch {
        let mut checks = pin!(probe.checks());
        run.held(async || {
            while let Some(check) = checks.next().await {
                record(check).await?;
            }
            Ok(())
        })
        .await
    } else {
        run.bounded(async || record(probe.check().await).await?.ok_or_else(|| DeploymentError::Reported("the endpoint did not answer as the probe expects".to_owned()))).await
    }
}

pub(super) async fn evaluate(request: Evaluation, run: &Run, host: &Host, reply: &mut dyn Reply<Evaluation>) -> Result<(), DeploymentError> {
    let Evaluation { history, objective, identity, target, window, until, alerts, receiver } = request;
    let objective = ServiceLevelObjective::new(objective.to_string(), target, window.into(), identity.every.into(), alerts)?;
    let receiver = until.is_none().then(|| receiver.webhook()).transpose()?.flatten();
    let (store, probe) = (MonitoringStore::new(&history.path(host)), identity.identity());
    run.bounded(async || {
        let now = Timestamp::now();
        let report = store.evaluate(probe, &objective, until.map_or(now, |moment| moment.0), now).await?;
        let sent = reply.send(&report);
        let notified = receiver.map(async |destination| notify(&store, &report.definition(), &report.evaluation(), report.through, &[destination]).await);
        DeploymentError::all(sent.err().into_iter().chain(OptionFuture::from(notified).await.and_then(Result::err)))
    })
    .await
}

pub(super) async fn alert(Thresholds { environment, history, until, end, receiver }: Thresholds, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Thresholds>) -> Result<(), DeploymentError> {
    let timeout = receiver.webhook_timeout.into();
    let live = until.is_none();
    let receiver = live.then(|| receiver.webhook()).transpose()?.flatten();
    let subject = end.into_iter().map(|Attribute(name, value)| (name, value)).collect::<BTreeMap<_, _>>();
    declared(lifetime, host, Some(&environment), async |run, document| {
        let named = crate::definition::target::environment(document, &environment)?;
        let definition = format!("{}/{environment}/manual/metrics", document.backend);
        let path = history.path(host);
        let (telemetry, monitoring) = (TelemetryStore::new(&path), MonitoringStore::new(&path));
        run.bounded(async || {
            let now = Timestamp::now();
            let through = until.map_or(now, |moment| moment.0);
            OptionFuture::from((live && !subject.is_empty()).then(|| monitoring.end_subject(&definition, &subject, through))).await.transpose()?;
            let judged = stream::iter(&named.alerts).then(async |declared| {
                let reading = if declared.rate { Reading::Rate } else { Reading::Value };
                let metric = MetricRule { rule: Rule { severity: declared.severity, ..declared.rule.clone() }, metric: declared.metric.clone(), reading, .. };
                let service = declared.service.as_ref().map(Name::to_string);
                let origin = ServiceIdentity { namespace: Some(document.backend.to_string()), environment: Some(environment.to_string()), name: service, ..ServiceIdentity::default() };
                monitoring.evaluate_metric(&definition, &metric, &telemetry, &origin, through, now).await
            });
            let report = ThresholdReport(judged.try_collect::<Vec<_>>().await?.concat());
            let sent = reply.send(&report);
            let dispatch = live.then(async || {
                let rules = named.alerts.iter().map(|declared| declared.rule.name.clone()).collect();
                let evaluation = alerts::Evaluation { rules, alerts: report.0, coverage: Coverage::default() };
                let declared = named.alert_receivers().filter(|_| receiver.is_none());
                let required = receiver.is_none() && named.alert_receivers().any(|held| held.variables().next().is_some());
                let (secrets, unread) = match Secrets::application_if(document, Some(named), host, required).await {
                    Ok(held) => (held, None),
                    Err(source) => (Secrets::default(), Some(DeploymentError::from(source))),
                };
                let (settings, missing): (Vec<_>, Vec<_>) = declared.map(|held| ReceiverSettings::resolve(held, &secrets, timeout)).partition_result();
                let on_resend = |resend| run.progressed(Progress::Resend(resend));
                let configured = settings.iter().map(ReceiverSettings::destination).map_ok(|destination| Destination { on_resend: &on_resend, ..destination });
                let (destinations, invalid): (Vec<_>, Vec<_>) = configured.chain(receiver.map(Ok)).partition_result();
                let delivered = notify(&monitoring, &definition, &evaluation, through, &destinations).await;
                DeploymentError::all(unread.into_iter().chain(missing).chain(invalid).chain(delivered.err()))
            });
            DeploymentError::all(sent.err().into_iter().chain(OptionFuture::from(dispatch).await.and_then(Result::err)))
        })
        .await
    })
    .await
}

async fn notify<Evidence: Serialize>(
    store: &MonitoringStore,
    definition: &str,
    evaluation: &alerts::Evaluation<Evidence>,
    through: Timestamp,
    destinations: &[Destination<'_>],
) -> Result<(), DeploymentError> {
    store.observe(definition, evaluation, through, destinations).await?;
    let report = store.deliver_to(definition, destinations, Timestamp::now()).await?;
    DeploymentError::all(report.failures.into_iter().map(|failure| {
        let class = match (&failure.source, failure.retry_at) {
            (DeliveryError::Record { source, .. }, _) => source.into(),
            (DeliveryError::Http { status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, .. }, _) => FailureClass::Forbidden,
            (_, None) => FailureClass::Refused,
            (DeliveryError::Http { status, .. }, Some(_)) if status.is_client_error() => FailureClass::Retry,
            _ => FailureClass::Unavailable,
        };
        DeploymentError::foreign(class, failure)
    }))
}

pub(super) async fn retain(Retention { history, signal, age, checks, abandon }: Retention, run: &Run, host: &Host, reply: &mut dyn Reply<Retention>) -> Result<(), DeploymentError> {
    (signal.is_some() == age.is_some()).ok_or_else(|| InvalidSetting { setting: "signal", reason: "and its age are stated together".to_owned() })?;
    let path = history.path(host);
    run.bounded(async || {
        let (telemetry, monitoring) = (TelemetryStore::new(&path), MonitoringStore::new(&path));
        OptionFuture::from(signal.zip(age).map(|(signal, age)| telemetry.retain(signal, age.into(), Timestamp::now()))).await.transpose()?;
        OptionFuture::from(checks.map(|period| monitoring.retain_checks(period.into()))).await.transpose()?;
        OptionFuture::from(abandon.map(async |destination| telemetry.abandon(&destination, Timestamp::now()).await)).await.transpose()?;
        reply.send(&RetentionReport(telemetry.retention().await?))
    })
    .await
}
