use core::fmt;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::str::FromStr;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::{env, io};

use bytesize::ByteSize;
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
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{DeserializeFromStr, DisplayFromStr, serde_as, skip_serializing_none};
use strum::VariantArray;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use url::Url;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::{Duration, Size};
use zirbana::reference::LOCAL;
use zirbana_monitoring::alerts::{self, Alert, Coverage, Rule};
use zirbana_monitoring::objectives::{BurnRate, ObjectiveReport};
use zirbana_monitoring::probes::{Check, CheckResult, HttpRequest, ProbeIdentity, Target};
use zirbana_monitoring::thresholds::ThresholdState;
use zirbana_monitoring::{InvalidSetting, MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::export::Destinations;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::{Forwarding, TelemetryServer};
use zirbana_telemetry::signals::Severity;
use zirbana_telemetry::storage::{self, BatchFilter, CopyFilter, ErrorFilter, Filter, QueryKind, QueueQuery, ReleaseFilter, RouteFilter, SeriesFilter, ServiceFilter, StoreError, TraceFilter};
use zirbana_telemetry::{OtlpExporter, ServiceIdentity, Signal, TelemetryStore};

use super::{Answered, Followed, Moment, Operation, Project, Reply, Single, Watch, Watched, declared, operations, report_variants};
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
    fn webhook(self) -> Result<Option<alerts::Receiver>, InvalidSetting> {
        self.webhook.map(|endpoint| alerts::Receiver::webhook("webhook", endpoint, http::HeaderMap::new(), self.webhook_timeout.into())).transpose()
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

impl Operation for Metrics {
    type Answer<'answer> = Single<metrics::Collection>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, otlp, retain, history } = self;
        declared(lifetime, host, environment.name(), async |run, document| {
            let sampled = metrics::collect(run, document, &environment, host).await?;
            let published = OptionFuture::from((retain || otlp).then(|| observation::publish(run, &sampled, document, &environment, host, history.path(host), otlp))).await;
            let sent = reply.send(&sampled);
            let unresolved = sampled.has_failures().then_some(DeploymentError::Unresolved("metric samples"));
            Answered::with(sent, published.and_then(Result::err).into_iter().chain(unresolved))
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

impl Operation for Cost {
    type Answer<'answer> = Single<observation::cost::Report<'answer>>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, billed } = self;
        let dates = billed.map(|BillingPeriod { from, until }| from..until);
        declared(lifetime, host, Some(&environment), async |run, document| {
            let costs = run.observing(async || observation::cost::read(run, document, &environment, host, dates).await).await?;
            reply.send_partial(costs, |costs| costs.is_partial().then_some(DeploymentError::Unresolved("cost observations")))
        })
        .await
    }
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

impl Operation for ReleaseImport {
    type Answer<'answer> = Single<observation::release::Import<'answer>>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, history, otlp } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let imported = observation::import_releases(run, &TelemetryStore::new(&history.path(host)), otlp, document, &environment, host).await?;
            reply.send_partial(imported, |imported| imported.exported.values().any(|export| !export.is_complete()).then_some(DeploymentError::Unresolved("telemetry exports")))
        })
        .await
    }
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
    #[schemars(with = "Vec<Attribute>")]
    pub attributes: Vec<Attribute>,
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

impl Operation for Query {
    type Answer<'answer> = Followed<QueryReport<'answer>>;

    fn project(&self) -> Project {
        match self.shared {
            Some(_) => Project::Required,
            None => Project::Directory,
        }
    }

    async fn answer(self, lifetime: &Run, client: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let kind = self.kind.unwrap_or_else(|| self.filters.baseline.as_ref().map_or_default(|_| QueryKind::Services));
        reply
            .send_each(async |send| match kind {
                QueryKind::Batches => report::<BatchFilter>(self, lifetime, client, |page| send(&QueryReport::Batches(page))).await,
                QueryKind::Copies => report::<CopyFilter>(self, lifetime, client, |page| send(&QueryReport::Copies(page))).await,
                QueryKind::Errors => report::<ErrorFilter>(self, lifetime, client, |page| send(&QueryReport::Errors(page))).await,
                QueryKind::Exports => {
                    let Self { history, shared, follow, filters, .. } = self;
                    (!follow).ok_or_else(|| InvalidSetting { setting: "follow", reason: "reports records that arrive, and an export queue has none".to_owned() })?;
                    send(&QueryReport::Exports(&ask(filtered::<QueueQuery>(&filters)?, history, shared, lifetime, client, |queues, _, _| queues).await?))
                }
                QueryKind::Releases => report::<ReleaseFilter>(self, lifetime, client, |page| send(&QueryReport::Releases(page))).await,
                QueryKind::Routes => report::<RouteFilter>(self, lifetime, client, |page| send(&QueryReport::Routes(page))).await,
                QueryKind::Series => report::<SeriesFilter>(self, lifetime, client, |page| send(&QueryReport::Series(page))).await,
                QueryKind::Services => report::<ServiceFilter>(self, lifetime, client, |page| send(&QueryReport::Services(page))).await,
                QueryKind::Traces => report::<TraceFilter>(self, lifetime, client, |page| send(&QueryReport::Traces(page))).await,
            })
            .await
    }
}

report_variants!(QueryReport {
    Batches(storage::Page<storage::StoredBatch>),
    Copies(storage::Page<storage::CopyUsage>),
    Errors(storage::Page<storage::ErrorGroup>),
    Exports(storage::Queues),
    Releases(storage::Page<storage::ReleaseStatistics>),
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
    #[serde(flatten)]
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

impl Operation for Probe {
    type Answer<'answer> = Followed<Check<'answer>>;

    fn project(&self) -> Project { Project::Directory }

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { history, identity, endpoint, method, headers, timeout, expect_from, expect_to, watch } = self;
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
        reply
            .send_each(async |send| {
                let mut record = async |check: Check<'_>| {
                    let sent = send(&check);
                    store.record_checks(check.probe, &[CheckResult::from(&check)]).await?;
                    sent.map(|()| check.failure.is_none())
                };
                if watch {
                    let mut checks = pin!(probe.checks());
                    return run
                        .serve(async || {
                            while let Some(check) = checks.next().await {
                                record(check).await?;
                            }
                            Ok(())
                        })
                        .await;
                }
                run.bounded(async || record(probe.check().await).await?.ok_or_else(|| DeploymentError::reported(FailureClass::Unavailable, "the endpoint did not answer as the probe expects"))).await
            })
            .await
    }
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
    #[serde(default)]
    #[serde_as(as = "Vec<DisplayFromStr>")]
    #[schemars(with = "Vec<String>")]
    pub alerts: Vec<Rule<BurnRate>>,
    #[command(flatten)]
    #[serde(flatten)]
    pub receiver: Receiver,
}

impl Operation for Evaluation {
    type Answer<'answer> = Single<ObjectiveReport<'answer>>;

    fn project(&self) -> Project { Project::Directory }

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { history, objective, identity, target, window, until, alerts, receiver } = self;
        let objective = ServiceLevelObjective::new(objective.to_string(), target, window.into(), identity.every.into(), alerts)?;
        let receiver = until.is_none().then(|| receiver.webhook()).transpose()?.flatten();
        let (store, probe) = (MonitoringStore::new(&history.path(host)), identity.identity());
        run.bounded(async || {
            let now = Timestamp::now();
            let report = store.evaluate(probe, &objective, until.map_or(now, |moment| moment.0), now).await?;
            let sent = reply.send(&report);
            let notified = receiver.map(async |receiver| notify(run, &store, &report.definition(), &report.evaluation(), report.through, &[receiver]).await);
            Answered::with(sent, OptionFuture::from(notified).await.and_then(Result::err))
        })
        .await
    }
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

impl Operation for Thresholds {
    type Answer<'answer> = Single<ThresholdReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, history, until, end, receiver } = self;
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
                let origin = ServiceIdentity { namespace: Some(document.backend.to_string()), environment: Some(environment.to_string()), ..ServiceIdentity::default() };
                let judged = stream::iter(&named.alerts).then(async |alert| {
                    let (metric, origin) = observation::monitoring::metric(alert, &origin);
                    monitoring.evaluate_metric(&definition, &metric, &telemetry, &origin, through, now).await
                });
                let report = ThresholdReport(judged.try_collect::<Vec<_>>().await?.concat());
                let sent = reply.send(&report);
                let dispatch = live.then(async || {
                    let rules = named.alerts.iter().map(|declared| declared.rule.name.clone()).collect();
                    let evaluation = alerts::Evaluation { rules, alerts: report.0, coverage: Coverage::default() };
                    let required = receiver.is_none() && named.alert_receivers().any(|held| held.variables().next().is_some());
                    let (secrets, unread) = match Secrets::application_if(document, Some(named), host, required).await {
                        Ok(held) => (held, None),
                        Err(source) => (Secrets::default(), Some(DeploymentError::from(source))),
                    };
                    let (settings, missing): (Vec<_>, Vec<_>) = observation::monitoring::receivers(named, &secrets, timeout).filter(|_| receiver.is_none()).partition_result();
                    let (receivers, invalid): (Vec<_>, Vec<_>) = settings.iter().map(ReceiverSettings::receiver).chain(receiver.map(Ok)).partition_result();
                    let delivered = notify(run, &monitoring, &definition, &evaluation, through, &receivers).await;
                    DeploymentError::all(unread.into_iter().chain(missing).chain(invalid).chain(delivered.err()))
                });
                Answered::with(sent, OptionFuture::from(dispatch).await.and_then(Result::err))
            })
            .await
        })
        .await
    }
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

impl Operation for Retention {
    type Answer<'answer> = Single<RetentionReport>;

    fn project(&self) -> Project { Project::Directory }

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { history, signal, age, checks, abandon } = self;
        (signal.is_some() == age.is_some()).ok_or_else(|| InvalidSetting { setting: "signal", reason: "and its age are stated together".to_owned() })?;
        let path = history.path(host);
        run.bounded(async || {
            let (telemetry, monitoring) = (TelemetryStore::new(&path), MonitoringStore::new(&path));
            let limits = telemetry.retention().await?;
            let changed = signal.zip(age).and_then(|(signal, age)| Some((signal, storage::Retention { age: age.into(), ..*limits.get(&signal)? })));
            OptionFuture::from(changed.map(|limit| telemetry.apply_retention([limit], Timestamp::now()))).await.transpose()?;
            OptionFuture::from(checks.map(|period| monitoring.retain_checks(period.into()))).await.transpose()?;
            OptionFuture::from(abandon.map(async |destination| telemetry.abandon(&destination, Timestamp::now()).await)).await.transpose()?;
            let signals = telemetry.retention().await?.into_iter().map(|(signal, limits)| (signal.to_string(), limits.age));
            reply.send(&RetentionReport(monitoring.retention().await?.into_iter().chain(signals).collect()))
        })
        .await
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct RetentionReport(pub BTreeMap<String, core::time::Duration>);

impl fmt::Display for RetentionReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.iter().try_for_each(|(subject, age)| writeln!(out, "{subject} · {}", SpanPrinter::new().unsigned_duration_to_string(age))) }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Serve {
    #[command(flatten)]
    #[serde(flatten)]
    pub history: History,
    #[arg(long, default_value_t = Serve::address(), help = "Address to listen at")]
    #[serde(default = "Serve::address")]
    pub bind: SocketAddr,
    #[arg(long, help = format!("Maximum encoded and decoded OTLP body size. Defaults to {}", ByteSize(Limits::default().body_bytes.get().into())))]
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
    type Answer<'answer> = Watch<Dashboard>;

    fn project(&self) -> Project { Project::Directory }

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { history, bind, request_bytes, in_flight, request_timeout, otlp } = self;
        let defaults = Limits::default();
        let body_bytes = request_bytes.map(|Size(bytes)| NonZero::<u32>::try_from(bytes)).transpose();
        let limits = Limits {
            body_bytes: body_bytes.map_err(|_| InvalidSetting { setting: "request-bytes", reason: format!("is at most {}", ByteSize(u32::MAX.into())) })?.unwrap_or(defaults.body_bytes),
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
        let answered = reply.send(&Dashboard { url })?;
        let (running, stop) = (run.unlimited(), CancellationToken::new());
        let server = TelemetryServer::new(store, limits, Forwarding { destinations: exporter.into_iter().collect(), .. });
        let mut serving = pin!(server.serve(listener, stop.clone().cancelled_owned()));
        let served = tokio::select! {
            biased;
            _ = running.interrupted() => {
                stop.cancel();
                serving.await
            }
            served = &mut serving => served,
        };
        served.map_err(|source| DeploymentError::from(source).during("serve the telemetry receiver"))?;
        Ok(answered)
    }
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[display("telemetry at {url}\n")]
pub struct Dashboard {
    pub url: Url,
}

impl Watched for Dashboard {
    const OVERLAPS: bool = false;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn seconds<const COUNT: u32>() -> Duration { Duration::from_secs(const { NonZero::new(COUNT).unwrap() }) }

fn words<Word: VariantArray + Copy + Send + Sync + Into<&'static str> + FromStr<Err = strum::ParseError>>() -> ValueParser {
    ValueParser::new(PossibleValuesParser::new(Word::VARIANTS.iter().map(|&word| word.into())).try_map(|word| word.parse::<Word>()))
}

async fn report<F: Filter>(request: Query, lifetime: &Run, client: &Host, mut send: impl FnMut(&storage::Page<F::Record>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let Query { history, shared, follow, filters, .. } = request;
    let query = filtered::<storage::Query<F>>(&filters)?;
    if follow {
        let store = TelemetryStore::new(&history.path(client));
        return lifetime
            .serve(async || {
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

fn attribute_map<S: Serializer>(attributes: &[Attribute], serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_map(attributes.iter().map(|Attribute(name, value)| (name, value))) }

fn filtered<Q: storage::Request>(filters: &QueryFilters) -> Result<Q, DeploymentError> {
    Ok(zirbana::decoding::read(&serde_json::to_vec(filters)?).map_err(|error| StoreError::Query(format!("{}: {error}", Q::KIND)))?)
}

async fn notify<Evidence: Serialize>(
    run: &Run,
    store: &MonitoringStore,
    definition: &str,
    evaluation: &alerts::Evaluation<Evidence>,
    through: Timestamp,
    receivers: &[alerts::Receiver],
) -> Result<(), DeploymentError> {
    store.observe(definition, evaluation, through, receivers).await?;
    let report = store.deliver_to(definition, receivers, Timestamp::now()).await?;
    report.resent.into_iter().for_each(|resend| run.progressed(Progress::Resend(resend)));
    DeploymentError::all(report.failures.into_iter().map(|failure| DeploymentError::foreign(failure.source.kind().into(), failure)))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    metrics: Create Metrics, "Sample hosts, containers, daemons, databases, queues, routes, certificates and declared Prometheus endpoints";
    cost: Read Cost, "Report provider catalog tariffs and optional account billing evidence";
    telemetry query: Read Query, "Read retained OpenTelemetry evidence or project a service or error report";
    telemetry probe: Create Probe, "Probe an HTTP, TCP or TLS endpoint from this machine and retain the result";
    telemetry serve: Change Serve, "Serve the dashboard, Prometheus metrics and OpenTelemetry receiver";
    telemetry slo: Change Evaluation, "Evaluate a service level objective against stored independent probes";
    telemetry alert: Change Thresholds, "Judge the declared limits of an environment on its stored metrics, and end the alerts of a subject that is gone";
    telemetry releases: Change ReleaseImport, "Import recorded release operations from a named environment into observation history";
    telemetry retention: Replace Retention, "Show or change how long the observation history keeps each signal and probe checks";
}
