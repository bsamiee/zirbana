use core::error::Error;
use core::num::NonZero;
use core::pin::pin;
use core::str::FromStr;
use core::{fmt, iter};
use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::builder::{PossibleValuesParser, TypedValueParser, ValueParser};
use futures::StreamExt;
use futures::future::OptionFuture;
use http::{Method, StatusCode};
use jiff::civil::Date;
use jiff::fmt::friendly::SpanPrinter;
use jiff::{SignedDuration, Timestamp};
use rust_decimal::Decimal;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, DisplayFromStr, serde_as};
use strum::VariantArray;
use url::Url;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::reference::LOCAL;
use zirbana_monitoring::alerts::BurnRateRule;
use zirbana_monitoring::probes::{Check, HttpRequest, ProbeIdentity, Target};
use zirbana_monitoring::storage::{Definition, Webhook, WebhookError};
use zirbana_monitoring::{InvalidSetting, MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::storage::{self, QueryKind, Severity};
use zirbana_telemetry::{Signal, TelemetryStore};

use super::{Moment, Reply, declared};
use crate::errors::class::FailureClass;
use crate::host::{Host, Run};
use crate::observation::history_path;
use crate::{DeploymentError, metrics, observation, plan};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An HTTP request header as name:value")]
pub struct HeaderArgument(pub http::HeaderName, pub http::HeaderValue);

impl FromStr for HeaderArgument {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (name, value) = text.split_once(':').ok_or("expected a header name followed by a colon and value")?;
        Ok(Self(name.parse::<http::HeaderName>().map_err(|error| error.to_string())?, value.trim().parse::<http::HeaderValue>().map_err(|error| error.to_string())?))
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProbeArguments {
    #[arg(long)]
    pub name: String,
    #[arg(long)]
    pub location: String,
    #[arg(long)]
    pub namespace: String,
    #[arg(long)]
    pub environment: String,
    #[arg(long, default_value_t = ProbeArguments::cadence())]
    #[serde(default = "ProbeArguments::cadence")]
    pub every: Duration,
}

impl ProbeArguments {
    const fn cadence() -> Duration { Duration::from_secs(const { NonZero::new(60).unwrap() }) }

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

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Metrics {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: plan::Target,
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

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Query {
    #[arg(default_value_t, value_parser = words::<QueryKind>(), help = "Kind of record")]
    #[schemars(schema_with = "word_schema::<QueryKind>")]
    #[serde(default)]
    pub kind: QueryKind,
    #[arg(long, value_parser = words::<Signal>(), help = "Signal of the batches")]
    #[serde(default)]
    #[schemars(schema_with = "word_schema::<Signal>")]
    pub signal: Option<Signal>,
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(long, allow_negative_numbers = true, help = "First timestamp to include in RFC 3339 or Unix seconds. Defaults to one hour before --until")]
    pub since: Option<Moment>,
    #[arg(long, allow_negative_numbers = true, help = "Last timestamp to include in RFC 3339 or Unix seconds. Defaults to the current time")]
    pub until: Option<Moment>,
    #[arg(long, help = "OpenTelemetry service namespace")]
    pub namespace: Option<String>,
    #[arg(long, help = "OpenTelemetry deployment environment")]
    pub environment: Option<String>,
    #[arg(long)]
    pub service: Option<String>,
    #[arg(long)]
    pub host: Option<String>,
    #[arg(long, help = "OpenTelemetry deployment ID")]
    pub deployment: Option<String>,
    #[arg(long, help = "OpenTelemetry trace ID, 32 hexadecimal characters")]
    pub trace: Option<String>,
    #[arg(long, value_parser = words::<Severity>(), help = "Lowest severity of a log record")]
    #[serde(default)]
    #[schemars(schema_with = "word_schema::<Severity>")]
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
    #[arg(long, requires = "deployment", conflicts_with = "before", help = "Compare route timings with this deployment ID")]
    pub baseline: Option<String>,
}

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
pub struct Objective {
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
    #[arg(long, default_value_t = Objective::week())]
    #[serde(default = "Objective::week")]
    pub window: Duration,
    #[arg(long)]
    pub until: Option<Moment>,
    #[arg(long = "alert", help = "Alert rule as name=budget:short-window:long-window. Both names identify the alert when its settings change")]
    #[serde(default)]
    #[serde_as(as = "Vec<DisplayFromStr>")]
    #[schemars(with = "Vec<String>")]
    pub alerts: Vec<BurnRateRule>,
    #[arg(long, help = "POST firing and recovery transitions to this URL. An alert of this objective whose rule is no longer stated recovers")]
    pub webhook: Option<Url>,
    #[arg(long, default_value_t = Objective::webhook_limit())]
    #[serde(default = "Objective::webhook_limit")]
    pub webhook_timeout: Duration,
}

impl Objective {
    const fn week() -> Duration { Duration::from_secs(const { NonZero::new(7 * 24 * 60 * 60).unwrap() }) }

    const fn webhook_limit() -> Duration { Duration::from_secs(const { NonZero::new(10).unwrap() }) }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(value_parser = words::<Signal>(), help = "Signal whose limits change")]
    #[serde(default)]
    #[schemars(schema_with = "word_schema::<Signal>")]
    pub signal: Option<Signal>,
    #[arg(long, requires = "signal", help = "Keep batches of the signal received within this period, and longer while a delivery or a recurring exception needs them")]
    pub age: Option<Duration>,
    #[arg(long, help = "Keep probe checks started within this period, which bounds the window of an objective")]
    pub checks: Option<Duration>,
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
struct RetentionReport(BTreeMap<String, core::time::Duration>);

impl fmt::Display for RetentionReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.iter().try_for_each(|(subject, age)| writeln!(out, "{subject} · {}", SpanPrinter::new().unsigned_duration_to_string(age))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn words<Word: VariantArray + Copy + Into<&'static str> + FromStr<Err: Into<Box<dyn Error + Send + Sync>> + Send + Sync + 'static> + Clone + Send + Sync + 'static>() -> ValueParser {
    ValueParser::new(PossibleValuesParser::new(Word::VARIANTS.iter().map(|&word| word.into())).try_map(|word| word.parse::<Word>()))
}

fn word_schema<Word: VariantArray + Copy + Into<&'static str>>(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": "string", "enum": Word::VARIANTS.iter().map(|&word| word.into()).collect::<Vec<&'static str>>() })
}

pub(super) async fn sample(Metrics { environment, otlp, retain, history }: Metrics, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, environment.name(), async |run, document| {
        let sampled = metrics::collect(run, document, &environment, host).await?;
        let sent = reply.send(&sampled);
        let published = OptionFuture::from((retain || otlp).then(|| observation::publish(run, &sampled, document, &environment, history.path(host), otlp))).await.unwrap_or(Ok(()));
        DeploymentError::all([sent, published].into_iter().filter_map(Result::err).chain(sampled.has_failures().then_some(DeploymentError::Unresolved("metric samples"))))
    })
    .await
}

pub(super) async fn cost(Cost { environment, billed }: Cost, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let dates = billed.map(|BillingPeriod { from, until }| from..until);
    declared(lifetime, host, Some(&environment), async |run, document| {
        let costs = run.bounded(async || observation::cost::read(run, document, &environment, host, dates).await).await?;
        reply.send_partial(costs, |costs| costs.partial().then_some(DeploymentError::Unresolved("cost observations")))
    })
    .await
}

pub(super) async fn import(ReleaseImport { environment, history, otlp }: ReleaseImport, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let imported = observation::import_releases(run, &TelemetryStore::new(&history.path(host)), otlp, document, &environment, host).await?;
        let partial = imported.exported.as_ref().is_some_and(|export| !export.is_complete());
        reply.send_partial(imported, |_| partial.then(|| DeploymentError::Unresolved("telemetry exports")))
    })
    .await
}

pub(super) async fn query(request: Query, run: &Run, client: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let Query { kind, signal, history, since, until, namespace, environment, service, host, deployment, trace, severity, contains, metric, step, before, limit, baseline } = request;
    let (since, until) = (since.map(|moment| moment.0), until.map(|moment| moment.0));
    let step = step.map(|step| SignedDuration::try_from(core::time::Duration::from(step)).unwrap_or(SignedDuration::MAX));
    let filter = storage::Query { signal, since, until, namespace, environment, service, host, deployment, baseline, trace, severity, contains, metric, step, before, limit };
    let kind = if kind == QueryKind::Batches && filter.baseline.is_some() { QueryKind::Services } else { kind };
    run.bounded(async || reply.send(&TelemetryStore::new(&history.path(client)).search(kind, &filter, Timestamp::now()).await?)).await
}

pub(super) async fn probe(request: Probe, run: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let Probe { history, identity, endpoint, method, headers, timeout, expect_from, expect_to, watch } = request;
    let is_http = method.is_some() || !headers.is_empty() || expect_from.is_some() || expect_to.is_some();
    let target = match Target::try_from(endpoint)? {
        Target::Http(stated) => Target::Http(HttpRequest {
            method: method.unwrap_or(stated.method),
            headers: headers.into_iter().map(|HeaderArgument(name, value)| (name, value)).collect(),
            expected: expect_from.unwrap_or(*stated.expected.start())..=expect_to.unwrap_or(*stated.expected.end()),
            ..stated
        }),
        Target::Tcp(_) | Target::Tls(_) if is_http => return Err(InvalidSetting { setting: "endpoint", reason: "takes a method, headers and statuses over HTTP alone".to_owned() }.into()),
        target => target,
    };
    let probe = zirbana_monitoring::Probe::new(identity.identity(), target, &[], identity.every.into())?;
    let probe = timeout.into_iter().fold(probe, |probe, limit| probe.timeout(limit.into()));
    let store = MonitoringStore::new(&history.path(host));
    let mut record = async |check: Check<'_>| {
        store.record_check(&check).await?;
        reply.send(&check)?;
        Ok::<_, DeploymentError>(check.failure.is_none())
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

pub(super) async fn evaluate(request: Objective, run: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let Objective { history, objective, identity, target, window, until, alerts, webhook, webhook_timeout } = request;
    let objective = ServiceLevelObjective::new(objective.to_string(), target, window.into(), identity.every.into(), alerts)?;
    let receiver = webhook.map(|endpoint| Webhook::new(endpoint, webhook_timeout.into())).transpose()?;
    let store = MonitoringStore::new(&history.path(host));
    run.bounded(async || {
        let now = Timestamp::now();
        let report = store.evaluate(identity.identity(), &objective, until.map_or(now, |moment| moment.0), now).await?;
        let sent = reply.send(&report);
        let notifying = receiver.as_ref().map(async |held| {
            let (definition, rules) = (report.definition(), report.rules().collect::<Vec<_>>());
            let stated = Definition { name: &definition, rules: &rules, destinations: &[&definition] };
            store.record_alerts(&stated, report.alerts(), report.through).await?;
            store.deliver(&definition, held).await
        });
        let undelivered = OptionFuture::from(notifying).await.transpose()?.map_or_default(|held| iter::chain(held.refused, held.failures).collect::<Vec<_>>());
        let undelivered = undelivered.into_iter().map(|(alert, source)| {
            let class = if let WebhookError::Status { status, .. } = source { Some(status).into() } else { FailureClass::Unavailable };
            DeploymentError::foreign(class, source).during(format!("deliver the {} alert", alert.rule))
        });
        DeploymentError::all(sent.err().into_iter().chain(undelivered))
    })
    .await
}

pub(super) async fn retain(Retention { history, signal, age, checks }: Retention, run: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    (signal.is_some() == age.is_some()).ok_or_else(|| InvalidSetting { setting: "signal", reason: "and its age are stated together".to_owned() })?;
    let path = history.path(host);
    run.bounded(async || {
        let telemetry = TelemetryStore::new(&path);
        if let (Some(signal), Some(age)) = (signal, age) {
            telemetry.retain(signal, age.into(), Timestamp::now()).await?;
        }
        if let Some(period) = checks {
            MonitoringStore::new(&path).retain(period.into()).await?;
        }
        reply.send(&RetentionReport(telemetry.retention().await?))
    })
    .await
}
