use core::error::Error;
use core::fmt;
use core::num::NonZero;
use core::pin::pin;
use core::str::FromStr;
use std::path::PathBuf;

use bytesize::ByteSize;
use clap::builder::{PossibleValuesParser, TypedValueParser, ValueParser};
use futures::StreamExt;
use futures::future::OptionFuture;
use http::{Method, StatusCode};
use jiff::civil::Date;
use jiff::fmt::friendly::SpanPrinter;
use jiff::{SignedDuration, Timestamp};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use strum::VariantArray;
use url::Url;
use zirbana::names::Name;
use zirbana::quantities::{Duration, Size};
use zirbana::reference::LOCAL;
use zirbana_monitoring::objectives::AlertRule;
use zirbana_monitoring::probes::{Check, HttpRequest, Target};
use zirbana_monitoring::storage::Webhook;
use zirbana_monitoring::{InvalidSetting, MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::storage::{self, QueryKind, Severity, SignalRetention};
use zirbana_telemetry::{Signal, TelemetryStore};

use super::{HeaderArgument, Moment, ProbeArguments, Reply, Request, defined};
use crate::host::{Host, Run, processors};
use crate::observation::{self, Failure, queries};
use crate::{DeploymentError, metrics, plan};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Metrics {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: plan::Target,
    #[arg(long, help = "Send this sample, after any a collector has yet to accept, using its OTLP environment settings")]
    #[schemars(description = "Send this sample, after any a collector has yet to accept, using its OTLP environment settings")]
    #[serde(default)]
    pub otlp: bool,
    #[arg(long, help = "Store the sample in the local observation history")]
    #[schemars(description = "Store the sample in the local observation history")]
    #[serde(default)]
    pub retain: bool,
    #[arg(long, help = "SQLite observation database. Defaults to `ZIRBANA_OBSERVATIONS`, then the engine's user store")]
    #[schemars(description = "SQLite observation database. Defaults to the engine's user store")]
    pub history: Option<PathBuf>,
}

impl Request for Metrics {
    const NAME: &'static str = "metrics";
    const ABOUT: &'static str = "Sample hosts, containers, PostgreSQL, Redis and declared Prometheus endpoints";

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut impl Reply) -> Result<(), DeploymentError> {
        let Self { environment, otlp, retain, history } = self;
        defined(lifetime, host, async |run, definition| {
            let document = definition.document();
            let sampled = metrics::collect(run, document, &environment, host).await?;
            let sent = reply.send(&sampled).err();
            let publishing = (retain || otlp).then(|| observation::publish(run, &sampled, document, &environment, observation::history_path(host, history), otlp));
            let published = OptionFuture::from(publishing).await.and_then(Result::err);
            DeploymentError::all(sent.into_iter().chain(published).chain(sampled.has_failures().then_some(DeploymentError::PartialMetrics)))
        })
        .await
    }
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
    #[schemars(with = "String", extend("format" = "date"), description = "First UTC date of the account billing to read")]
    pub from: Date,
    #[arg(long = "billed-until", required = false, requires = "from", help = "End date excluded from account billing reads")]
    #[schemars(with = "String", extend("format" = "date"), description = "End date excluded from account billing reads")]
    pub until: Date,
}

impl Request for Cost {
    const NAME: &'static str = "cost";
    const ABOUT: &'static str = "Report provider catalog tariffs and optional account billing evidence";

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut impl Reply) -> Result<(), DeploymentError> {
        let (target, dates) = (plan::Target::Named(self.environment), self.billed.map(|BillingPeriod { from, until }| from..until));
        defined(lifetime, host, async |run, definition| {
            let costs = run.bounded(async || observation::cost::read(definition.document(), &target, host, processors()?, dates).await).await?;
            reply.send_partial(&costs, costs.partial().then_some(DeploymentError::Unresolved("cost observations")))
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct ReleaseImport {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "SQLite observation database. Defaults to `ZIRBANA_OBSERVATIONS`, then the engine's user store")]
    #[schemars(description = "SQLite observation database. Defaults to the engine's user store")]
    pub history: Option<PathBuf>,
    #[arg(long, help = "Also export release signals using OpenTelemetry collector settings")]
    #[schemars(description = "Also export release signals using OpenTelemetry collector settings")]
    #[serde(default)]
    pub otlp: bool,
}

impl Request for ReleaseImport {
    const NAME: &'static str = "telemetry releases";
    const ABOUT: &'static str = "Import recorded release operations from a named environment into observation history";

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut impl Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let store = TelemetryStore::open(&observation::history_path(host, self.history)).await?;
            let imported = observation::import_releases(run, &store, self.otlp, definition.document(), &self.environment, host).await?;
            let partial = imported.exported.as_ref().is_some_and(|export| !export.is_complete());
            reply.send_partial(&imported, partial.then(|| Failure::PartialExport.into()))
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Query {
    #[arg(default_value_t, value_parser = words::<QueryKind>(), help = "Kind of record")]
    #[schemars(schema_with = "word_schema::<QueryKind>")]
    #[serde(default)]
    pub kind: QueryKind,
    #[arg(long, help = "SQLite observation database. Defaults to `ZIRBANA_OBSERVATIONS`, then the engine's user store")]
    #[schemars(description = "SQLite observation database. Defaults to the engine's user store")]
    pub history: Option<PathBuf>,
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
    #[schemars(schema_with = "word_schema::<Severity>", description = "Lowest severity of a log record")]
    pub severity: Option<Severity>,
    #[arg(long, help = "Words in the body of a log record, the last one matched from its start")]
    #[schemars(description = "Words in the body of a log record, the last one matched from its start")]
    pub contains: Option<String>,
    #[arg(long, help = "Name of a metric")]
    #[schemars(description = "Name of a metric")]
    pub metric: Option<String>,
    #[arg(long, help = "Period each sample of a series covers. Defaults to the latest value alone")]
    #[schemars(description = "Period each sample of a series covers. Defaults to the latest value alone")]
    pub step: Option<Duration>,
    #[arg(long, help = "Continue at the returned cursor for an earlier batch")]
    #[schemars(description = "Continue at the returned cursor for an earlier batch")]
    pub before: Option<i64>,
    #[arg(long, help = "Maximum records per report. Defaults to 100")]
    #[schemars(description = "Maximum records per report. Defaults to 100")]
    pub limit: Option<NonZero<u32>>,
    #[arg(long, requires = "deployment", conflicts_with = "before", help = "Compare route timings with this deployment ID")]
    #[schemars(description = "Compare route timings of `deployment` with this deployment ID")]
    pub baseline: Option<String>,
}

fn words<Word: VariantArray + Copy + Into<&'static str> + FromStr<Err: Into<Box<dyn Error + Send + Sync>> + Send + Sync + 'static> + Clone + Send + Sync + 'static>() -> ValueParser {
    ValueParser::new(PossibleValuesParser::new(Word::VARIANTS.iter().map(|&word| word.into())).try_map(|word| word.parse::<Word>()))
}

fn word_schema<Word: VariantArray + Copy + Into<&'static str>>(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": "string", "enum": Word::VARIANTS.iter().map(|&word| word.into()).collect::<Vec<&'static str>>() })
}

impl Request for Query {
    const NAME: &'static str = "telemetry query";
    const ABOUT: &'static str = "Read retained OpenTelemetry evidence or project a service or error report";

    async fn answer(self, run: &mut Run, client: &Host, reply: &mut impl Reply) -> Result<(), DeploymentError> {
        let Self { kind, history, since, until, namespace, environment, service, host, deployment, trace, severity, contains, metric, step, before, limit, baseline } = self;
        let filter = storage::Query {
            since: since.map(|moment| moment.0),
            until: until.map(|moment| moment.0),
            namespace,
            environment,
            service,
            host,
            deployment,
            baseline,
            trace,
            severity,
            contains,
            metric,
            step: step.map(|step| SignedDuration::try_from(core::time::Duration::from(step)).unwrap_or(SignedDuration::MAX)),
            before,
            limit,
        };
        let file = observation::history_path(client, history);
        run.bounded(async || reply.send(&queries::search(&file, kind, &filter, Timestamp::now()).await?)).await
    }
}

#[serde_as]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Probe {
    #[arg(long, help = "SQLite observation database. Defaults to `ZIRBANA_OBSERVATIONS`, then the engine's user store")]
    #[schemars(description = "SQLite observation database. Defaults to the engine's user store")]
    pub history: Option<PathBuf>,
    #[command(flatten)]
    pub identity: ProbeArguments,
    #[arg(help = "Address to probe, as http://, https://, tcp://host:port or tls://host:port")]
    #[schemars(description = "Address to probe, as http://, https://, tcp://host:port or tls://host:port")]
    pub endpoint: Url,
    #[arg(long, help = "HTTP method. Defaults to GET")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[schemars(with = "Option<String>", description = "HTTP method. Defaults to GET")]
    pub method: Option<Method>,
    #[arg(long = "header", value_name = "NAME:VALUE", help = "Send an HTTP request header. Repeat for multiple headers")]
    #[serde(default)]
    pub headers: Vec<HeaderArgument>,
    #[arg(long = "check-timeout", help = "Maximum time for one check. Defaults to the cadence")]
    #[schemars(description = "Maximum time for one check. Defaults to the cadence")]
    pub timeout: Option<Duration>,
    #[arg(long, help = "First accepted status")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[schemars(with = "Option<String>", description = "First accepted status")]
    pub expect_from: Option<StatusCode>,
    #[arg(long, help = "Last accepted status")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[schemars(with = "Option<String>", description = "Last accepted status")]
    pub expect_to: Option<StatusCode>,
    #[arg(long, help = "Continue probing on the stated cadence")]
    #[serde(skip)]
    pub watch: bool,
}

impl Request for Probe {
    const NAME: &'static str = "telemetry probe";
    const ABOUT: &'static str = "Probe an HTTP, TCP or TLS endpoint from this machine and retain the result";

    async fn answer(self, run: &mut Run, host: &Host, reply: &mut impl Reply) -> Result<(), DeploymentError> {
        let Self { history, identity, endpoint, method, headers, timeout, expect_from, expect_to, watch } = self;
        let is_http = method.is_some() || !headers.is_empty() || expect_from.is_some() || expect_to.is_some();
        let target = match Target::try_from(endpoint)? {
            Target::Http(request) => Target::Http(HttpRequest {
                method: method.unwrap_or(request.method),
                headers: headers.into_iter().map(|HeaderArgument(name, value)| (name, value)).collect(),
                expected: expect_from.unwrap_or(*request.expected.start())..=expect_to.unwrap_or(*request.expected.end()),
                ..request
            }),
            Target::Tcp(_) | Target::Tls(_) if is_http => return Err(InvalidSetting { setting: "endpoint", reason: "takes a method, headers and statuses over HTTP alone".to_owned() }.into()),
            target => target,
        };
        let probe = zirbana_monitoring::Probe::new(identity.identity(), target, &[], identity.every.into())?;
        let probe = timeout.into_iter().fold(probe, |probe, limit| probe.timeout(limit.into()));
        let path = observation::history_path(host, history);
        let store = run.bounded(async || Ok::<_, DeploymentError>(MonitoringStore::open(&path).await?)).await?;
        let mut record = async |check: Check<'_>| {
            store.record_check(&check).await?;
            reply.send(&check)?;
            Ok::<_, DeploymentError>(check.answer.failure.is_none())
        };
        if watch {
            let mut results = pin!(probe.checks());
            run.held(async || {
                while let Some(check) = results.next().await {
                    record(check).await?;
                }
                Ok(())
            })
            .await
        } else {
            run.bounded(async || record(probe.check().await).await?.ok_or_else(|| Failure::ProbeUnavailable.into())).await
        }
    }
}

#[serde_as]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Objective {
    #[arg(long, help = "SQLite observation database. Defaults to `ZIRBANA_OBSERVATIONS`, then the engine's user store")]
    #[schemars(description = "SQLite observation database. Defaults to the engine's user store")]
    pub history: Option<PathBuf>,
    #[command(flatten)]
    pub identity: ProbeArguments,
    #[arg(long, help = "Target availability as a fraction between zero and one")]
    #[schemars(description = "Target availability as a fraction between zero and one")]
    pub target: f64,
    #[arg(long, default_value_t = Objective::week())]
    #[serde(default = "Objective::week")]
    pub window: Duration,
    #[arg(long)]
    pub until: Option<Moment>,
    #[arg(long = "alert", help = "Alert rule as name=budget:short-window:long-window. The name identifies the alert when its settings change")]
    #[serde(default)]
    #[serde_as(as = "Vec<DisplayFromStr>")]
    #[schemars(with = "Vec<String>", description = "Alert rules as name=budget:short-window:long-window. The name identifies an alert when its settings change")]
    pub alerts: Vec<AlertRule>,
    #[arg(long, requires = "alerts", help = "POST firing and recovery transitions to this URL")]
    #[schemars(description = "POST firing and recovery transitions of the alerts to this URL")]
    pub webhook: Option<Url>,
    #[arg(long, default_value_t = Objective::webhook_limit())]
    #[serde(default = "Objective::webhook_limit")]
    pub webhook_timeout: Duration,
}

impl Objective {
    const fn week() -> Duration { Duration::from_secs(const { NonZero::new(7 * 24 * 60 * 60).unwrap() }) }

    const fn webhook_limit() -> Duration { Duration::from_secs(const { NonZero::new(10).unwrap() }) }
}

impl Request for Objective {
    const NAME: &'static str = "telemetry slo";
    const ABOUT: &'static str = "Evaluate a service level objective against stored independent probes";

    async fn answer(self, run: &mut Run, host: &Host, reply: &mut impl Reply) -> Result<(), DeploymentError> {
        let Self { history, identity, target, window, until, alerts, webhook, webhook_timeout } = self;
        let objective = ServiceLevelObjective::new(target, window.into(), identity.every.into(), alerts)?;
        let webhook = webhook.map(|endpoint| Webhook::new(endpoint, webhook_timeout.into())).transpose()?;
        let (path, receiver) = (observation::history_path(host, history), identity.identity().to_string());
        run.bounded(async || {
            let store = match &webhook {
                Some(_) => MonitoringStore::open(&path).await,
                None => MonitoringStore::open_read_only(&path).await,
            };
            let (store, now) = (store?, Timestamp::now());
            let report = store.evaluate(identity.identity(), &objective, until.map_or(now, |moment| moment.0), now).await?;
            let sent = reply.send(&report).err();
            let undelivered = match &webhook {
                Some(webhook) => {
                    store.record_alerts(report.alerts(), &[&receiver], report.through).await?;
                    store.deliver(&receiver, webhook).await?.failures
                }
                None => Vec::new(),
            };
            DeploymentError::all(sent.into_iter().chain(undelivered.into_iter().map(|(alert, source)| Failure::Notification { alert, source }.into())))
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    #[arg(long, help = "SQLite observation database. Defaults to `ZIRBANA_OBSERVATIONS`, then the engine's user store")]
    #[schemars(description = "SQLite observation database. Defaults to the engine's user store")]
    pub history: Option<PathBuf>,
    #[arg(value_parser = words::<Signal>(), help = "Signal whose limits change")]
    #[serde(default)]
    #[schemars(schema_with = "word_schema::<Signal>", description = "Signal whose limits change")]
    pub signal: Option<Signal>,
    #[arg(long, requires = "signal", help = "Keep batches of the signal received within this period")]
    #[schemars(description = "Keep batches of the signal received within this period")]
    pub age: Option<Duration>,
    #[arg(long, requires = "signal", help = "Largest number of batches kept of the signal")]
    #[schemars(description = "Largest number of batches kept of the signal")]
    pub batches: Option<NonZero<u32>>,
    #[arg(long, requires = "signal", help = "Most OTLP payload bytes kept of the signal")]
    #[schemars(description = "Most OTLP payload bytes kept of the signal")]
    pub bytes: Option<Size>,
    #[arg(long, help = "Keep probe checks started within this period, which bounds the window of an objective")]
    #[schemars(description = "Keep probe checks started within this period, which bounds the window of an objective")]
    pub checks: Option<Duration>,
}

#[derive(Debug, Serialize)]
struct RetentionReport {
    signals: Vec<SignalRetention>,
    checks: Option<core::time::Duration>,
}

impl fmt::Display for RetentionReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let duration = |value| SpanPrinter::new().unsigned_duration_to_string(&value);
        self.signals.iter().try_for_each(|SignalRetention { signal, limits, held_batches, held_bytes }| {
            writeln!(out, "{signal} · {} · {held_batches} of {} batches · {} of {}", duration(limits.age), limits.batches, ByteSize(*held_bytes), ByteSize(limits.bytes.get()))
        })?;
        self.checks.iter().try_for_each(|age| writeln!(out, "checks · {}", duration(*age)))
    }
}

impl Request for Retention {
    const NAME: &'static str = "telemetry retention";
    const ABOUT: &'static str = "Show or change how long the observation history keeps each signal and probe checks";

    async fn answer(self, run: &mut Run, host: &Host, reply: &mut impl Reply) -> Result<(), DeploymentError> {
        let Self { history, signal, age, batches, bytes, checks } = self;
        (signal.is_some() || (age.is_none() && batches.is_none() && bytes.is_none())).ok_or_else(|| InvalidSetting { setting: "signal", reason: "names the signal whose limits change".to_owned() })?;
        let path = observation::history_path(host, history);
        run.bounded(async || {
            let (telemetry, monitoring) = (TelemetryStore::open(&path).await?, MonitoringStore::open(&path).await?);
            let held = telemetry.retention().await?;
            if let Some(SignalRetention { signal, limits, .. }) = held.into_iter().find(|held| Some(held.signal) == signal) {
                let limits = storage::Retention { age: age.map_or(limits.age, Into::into), batches: batches.unwrap_or(limits.batches), bytes: bytes.map_or(limits.bytes, |size| size.0) };
                telemetry.retain(signal, limits, Timestamp::now()).await?;
            }
            if let Some(period) = checks {
                monitoring.retain(period.into()).await?;
            }
            let report = RetentionReport { signals: telemetry.retention().await?, checks: monitoring.retention().await? };
            reply.send(&report)
        })
        .await
    }
}
