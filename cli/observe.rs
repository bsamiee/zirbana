use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use clap::builder::{PossibleValuesParser, TypedValueParser, ValueParser};
use clap::{Args, Subcommand};
use futures::StreamExt;
use http::{Method, StatusCode};
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use schemars::JsonSchema;
use serde::Deserialize;
use strum::VariantArray;
use tokio::net::TcpListener;
use url::Url;
use zirbana::definition::Document;
use zirbana::measure::{Duration, Size};
use zirbana::names::Name;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::metrics::{Collection, CollectionError};
use zirbana_deployment::observation::{self, Failure, availability};
use zirbana_deployment::plan::Target;
use zirbana_telemetry::availability::{Alert, Objective, Probe};
use zirbana_telemetry::history::{History, Recorded, Retention};
use zirbana_telemetry::otlp::{Batch, Delivery};
use zirbana_telemetry::receiver::{Limits, serve};
use zirbana_telemetry::records::timestamp;
use zirbana_telemetry::report::{Comparison, Filter, Incident, Page, ServiceLevel, View};

use crate::access::LogTime;
use crate::errors::{CliError, Operation};
use crate::invocation::{EnvironmentReport, EnvironmentSelection};
use crate::project::{Project, blocked, service, shutdown};
use crate::report::show;

pub(crate) const HISTORY_PATH: &str = "ZIRBANA_OBSERVATIONS";

#[derive(Debug, Subcommand)]
pub(crate) enum Observe {
    #[command(about = "Read retained OpenTelemetry evidence or project a service or incident report")]
    Query {
        #[arg(default_value_t, value_parser = observation_view(), help = "Observation view")]
        view: View,
        #[command(flatten)]
        query: Search,
        #[arg(long, requires = "deployment", conflicts_with = "before", help = "Compare route timings with this deployment ID")]
        baseline: Option<String>,
    },
    #[command(about = "Probe an HTTP endpoint from this machine and retain the result")]
    Probe {
        #[command(flatten)]
        history: HistoryArgs,
        #[command(flatten)]
        identity: ProbeIdentity,
        endpoint: Url,
        #[arg(long, default_value = "GET")]
        method: Method,
        #[arg(long = "header", value_name = "NAME:VALUE", help = "Send an HTTP request header. Repeat for multiple headers")]
        headers: Vec<Header>,
        #[arg(long, default_value = "10s")]
        timeout: Duration,
        #[arg(long, default_value = "200")]
        expect_from: StatusCode,
        #[arg(long, default_value = "299")]
        expect_to: StatusCode,
        #[arg(long, help = "Continue probing on the stated cadence")]
        watch: bool,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Evaluate an availability objective against stored independent probes")]
    #[command(group(clap::ArgGroup::new("alert_rule").args(["budget", "rules"])))]
    Objective {
        #[command(flatten)]
        history: HistoryArgs,
        #[command(flatten)]
        identity: ProbeIdentity,
        #[arg(long, help = "Target availability as a fraction between zero and one")]
        target: f64,
        #[arg(long, default_value = "7d")]
        window: Duration,
        #[arg(long)]
        until: Option<LogTime>,
        #[command(flatten)]
        alert: AlertArgs,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Serve the dashboard, Prometheus metrics and OpenTelemetry receiver")]
    Serve {
        #[command(flatten)]
        history: HistoryArgs,
        #[arg(long, default_value = "127.0.0.1:4318")]
        bind: SocketAddr,
        #[arg(long, default_value = "4MiB", value_parser = body_size, help = "Maximum encoded and decoded OTLP body size")]
        request_bytes: NonZero<u32>,
        #[arg(long, default_value = "8", help = "Maximum concurrent ingestion and query requests")]
        in_flight: NonZero<u16>,
        #[arg(long, default_value = "10s", help = "Time for one exporter to send its request body")]
        request_timeout: Duration,
        #[arg(long, help = "Print the dashboard's bound HTTP address as JSON")]
        json: bool,
    },
    #[command(about = "Import recorded release operations from a named environment into observation history")]
    Releases {
        environment: Name,
        #[command(flatten)]
        history: HistoryArgs,
        #[arg(long, help = "Also export release signals using OpenTelemetry collector settings")]
        otlp: bool,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Report provider catalog tariffs and optional account billing evidence")]
    Costs {
        environment: Name,
        #[arg(long, requires = "billed_until", help = "Read account billing for a date range starting on this UTC date")]
        billed_from: Option<Date>,
        #[arg(long, requires = "billed_from", help = "End date excluded from account billing reads")]
        billed_until: Option<Date>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct Search {
    #[arg(long, env = HISTORY_PATH, help = "SQLite observation database. Defaults to the engine's user store")]
    history: Option<PathBuf>,
    #[arg(long, allow_negative_numbers = true, help = "First timestamp to include in RFC 3339 or Unix seconds. Defaults to one hour before --until")]
    since: Option<LogTime>,
    #[arg(long, allow_negative_numbers = true, help = "Last timestamp to include in RFC 3339 or Unix seconds. Defaults to the current time")]
    until: Option<LogTime>,
    #[arg(long, help = "OpenTelemetry service namespace")]
    namespace: Option<String>,
    #[arg(long, help = "OpenTelemetry deployment environment")]
    environment: Option<String>,
    #[arg(long)]
    service: Option<String>,
    #[arg(long)]
    host: Option<String>,
    #[arg(long, help = "OpenTelemetry deployment ID")]
    deployment: Option<String>,
    #[arg(long, help = "OpenTelemetry trace ID, 32 hexadecimal characters")]
    trace: Option<String>,
    #[arg(long, help = "Continue at the returned cursor for an earlier batch")]
    before: Option<i64>,
    #[arg(long, help = "Maximum raw batches or incident records. Defaults to 100")]
    limit: Option<NonZero<u32>>,
    #[arg(long, help = "Print a compact JSON report")]
    json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct HistoryArgs {
    #[arg(long, env = HISTORY_PATH, help = "SQLite observation database. Defaults to the engine's user store")]
    history: Option<PathBuf>,
    #[arg(long, help = "Keep observations received within this period")]
    retain_for: Option<Duration>,
    #[arg(long, help = "Maximum retained batches")]
    retain_batches: Option<NonZero<u32>>,
    #[arg(long, help = "Maximum retained OTLP payload bytes")]
    retain_bytes: Option<Size>,
}

#[derive(Debug, Args, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProbeIdentity {
    #[arg(long)]
    name: String,
    #[arg(long)]
    vantage: String,
    #[arg(long)]
    namespace: String,
    #[arg(long)]
    environment: String,
    #[arg(long, default_value_t = cadence())]
    #[serde(default = "cadence")]
    pub(crate) every: Duration,
}

#[derive(Debug, Args)]
pub(crate) struct AlertArgs {
    #[arg(long = "alert", help = "Alert rule: budget:short-window:long-window. Repeat for multiple windows")]
    rules: Vec<AlertRule>,
    #[arg(long, requires_all = ["short_window", "long_window"], help = "Fraction of the error budget consumed within the long window that triggers an alert")]
    budget: Option<f64>,
    #[arg(long, requires = "budget")]
    short_window: Option<Duration>,
    #[arg(long, requires = "budget")]
    long_window: Option<Duration>,
    #[arg(long, requires = "alert_rule", help = "POST firing and recovery transitions to this URL")]
    webhook: Option<Url>,
    #[arg(long, default_value = "10s")]
    webhook_timeout: Duration,
}

impl Observe {
    pub(crate) fn run(self, project: &Project) -> Result<(), CliError> {
        match self {
            Self::Query { view, query, baseline } => blocked(async move {
                let file = history_path(project, query.history.as_deref())?;
                let (filter, json) = query.filter();
                show(&search(&file, view, filter, baseline, Timestamp::now()).await?, json)
            }),
            Self::Probe { history, identity, endpoint, method, headers, timeout, expect_from, expect_to, watch, json } => blocked(async move {
                let samples = availability::samples(
                    identity.probe(),
                    endpoint,
                    method,
                    headers.into_iter().map(|Header(name, value)| (name, value)).collect(),
                    identity.every.into(),
                    timeout.into(),
                    expect_from..=expect_to,
                )?;
                let history = history.open(project).await?;
                let mut samples = core::pin::pin!(samples);
                let sample = async |reading| {
                    let report = availability::sample(&history, reading).await?;
                    show(&report, json)?;
                    Ok::<_, CliError>(report.sample.failure.is_none())
                };
                if watch {
                    let mut stopped = core::pin::pin!(shutdown()?);
                    loop {
                        match tokio::select! {
                            reading = samples.next() => reading,
                            () = &mut stopped => None,
                        } {
                            Some(reading) => sample(reading).await.map(drop)?,
                            None => break Ok(()),
                        }
                    }
                } else {
                    sample(samples.next().await.ok_or(Failure::ProbeUnavailable)?).await?.then_some(()).ok_or_else(|| Failure::ProbeUnavailable.into())
                }
            }),
            Self::Objective { history, identity, target, window, until, alert, json } => blocked(async move {
                let rules = alert.rules();
                let history = match &alert.webhook {
                    Some(_) => history.open(project).await?,
                    None => observation::open_read_only(&history.path(project)?).await?,
                };
                let report = objective(&history, &identity, target, window, until.map(LogTime::get), &rules).await?;
                let written = show(&report, json);
                let notified = match alert.webhook {
                    Some(endpoint) => notify(&history, endpoint, alert.webhook_timeout, rules, &report).await,
                    None => Ok(()),
                };
                CliError::multiple([written, notified].into_iter().filter_map(Result::err))
            }),
            Self::Serve { history, bind, request_bytes, in_flight, request_timeout, json } => service(async move {
                let shutdown = shutdown()?;
                let history = history.open(project).await?;
                let listener = TcpListener::bind(bind).await.map_err(|source| Operation::ObserveBind.failure(source))?;
                let address = listener.local_addr().map_err(|source| Operation::ObserveBind.failure(source))?;
                if json {
                    crate::report::json(&serde_json::json!({ "http": address }), false)?
                } else {
                    writeln!(io::stderr(), "Observation dashboard at http://{address}").map_err(|source| Operation::ObserveStatus.failure(source))?
                }
                let limits = Limits { body_bytes: request_bytes, requests: in_flight, body_timeout: request_timeout.into() };
                serve(listener, history, limits, shutdown).await.map_err(|source| Operation::ObserveServe.failure(source))
            }),
            Self::Releases { environment, history, otlp, json } => project.run("observe releases", async |run, _, document, host| {
                let history = history.open(project).await?;
                let report = releases(run, &history, otlp, document, &environment, host).await?;
                let failure = report.partial().then(|| Failure::PartialRelease.into());
                CliError::multiple(show(&report, json).err().into_iter().chain(failure))
            }),
            Self::Costs { environment, billed_from, billed_until, json } => project.run("observe costs", async |run, _, document, host| {
                let dates = billed_from.zip(billed_until).map(|(start, end)| start..end);
                let target = Target::Named(environment);
                let report = run.bounded(async || observation::cost::read(document, &target, host, zirbana_deployment::host::processors()?, dates).await).await?;
                let written = show(&report, json);
                CliError::multiple(written.err().into_iter().chain(cost_failure(&report)))
            }),
        }
    }
}

const fn cadence() -> Duration { Duration::from_secs(const { NonZero::new(60).unwrap() }) }

#[derive(Clone, Debug)]
pub(crate) struct Header(pub(crate) http::HeaderName, pub(crate) http::HeaderValue);

impl core::str::FromStr for Header {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (name, value) = text.split_once(':').ok_or("expected a header name followed by a colon and value")?;
        Ok(Self(name.parse::<http::HeaderName>().map_err(|error| error.to_string())?, value.trim().parse::<http::HeaderValue>().map_err(|error| error.to_string())?))
    }
}

pub(crate) async fn objective<'identity>(
    history: &History,
    identity: &'identity ProbeIdentity,
    target: f64,
    window: Duration,
    until: Option<Timestamp>,
    rules: &[Alert],
) -> Result<availability::Report<'identity>, CliError> {
    let objective = Objective::new(target, window.into(), identity.every.into(), rules.iter().copied()).map_err(Failure::from)?;
    let now = Timestamp::now();
    Ok(availability::objective(history, identity.probe(), &objective, until.unwrap_or(now), now).await?)
}

pub(crate) async fn releases<'document>(
    run: &mut Run,
    history: &History,
    otlp: bool,
    document: &'document Document,
    environment: &Name,
    host: &Host,
) -> Result<observation::release::Import<'document>, CliError> {
    let target = Target::Named(environment.clone());
    let fallback = target.environment(document)?.and_then(|named| named.telemetry.as_ref()).or(document.telemetry.as_ref());
    let collector = otlp.then(|| observation::telemetry::collector(fallback)).transpose().map_err(Failure::from)?;
    Ok(run.bounded(async || observation::release::import(history, collector.as_ref(), document, &target, host).await).await?)
}

#[derive(Debug, Clone, Copy, JsonSchema)]
#[schemars(with = "String", description = "An alert budget, short window and long window as budget:short:long")]
pub(crate) struct AlertRule(pub(crate) Alert);

impl<'de> Deserialize<'de> for AlertRule {
    fn deserialize<D: serde::Deserializer<'de>>(reader: D) -> Result<Self, D::Error> { String::deserialize(reader)?.parse().map_err(serde::de::Error::custom) }
}

impl core::str::FromStr for AlertRule {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (budget, short, long) = text
            .split_once(':')
            .and_then(|(budget, windows)| windows.split_once(':').map(|(short, long)| (budget, short, long)))
            .ok_or("expected budget:short-window:long-window, such as 0.02:5m:1h")?;
        Ok(Self(Alert {
            budget: budget.parse::<f64>().map_err(|error| error.to_string())?,
            short: short.parse::<Duration>().map_err(|error| error.to_string())?.into(),
            long: long.parse::<Duration>().map_err(|error| error.to_string())?.into(),
        }))
    }
}

impl AlertArgs {
    fn rules(&self) -> Vec<Alert> {
        let single = self.budget.zip(self.short_window).zip(self.long_window).map(|((budget, short), long)| Alert { budget, short: short.into(), long: long.into() });
        self.rules.iter().map(|rule| rule.0).chain(single).collect()
    }
}

async fn notify(history: &History, endpoint: Url, timeout: Duration, rules: Vec<Alert>, report: &availability::Report<'_>) -> Result<(), CliError> {
    let outcomes = futures::future::join_all(rules.into_iter().map(|rule| availability::notify(history, endpoint.clone(), timeout.into(), rule, report))).await;
    CliError::multiple(outcomes.into_iter().filter_map(Result::err).map(CliError::from))
}

fn elapsed(duration: core::time::Duration) -> impl fmt::Display { fmt::from_fn(move |out| write!(out, "{:#}", SignedDuration::try_from(duration).map_err(|_| fmt::Error)?)) }

pub(crate) fn cost_failure(report: &observation::cost::Report<'_>) -> Option<CliError> {
    (report.quotes.iter().any(|quote| quote.evidence.is_err()) || report.billing.iter().flat_map(|billing| &billing.accounts).any(|account| account.evidence.is_err()))
        .then_some(CliError::Partial("cost observations"))
}

impl ProbeIdentity {
    pub(crate) fn probe(&self) -> Probe<'_> { Probe { namespace: &self.namespace, environment: &self.environment, name: &self.name, vantage: &self.vantage } }
}

impl Search {
    fn filter(self) -> (Filter, bool) {
        let Self { since, until, namespace, environment, service, host, deployment, trace, before, limit, json, .. } = self;
        (Filter { since: since.map(LogTime::get), until: until.map(LogTime::get), namespace, environment, service, host, deployment, trace, before, limit }, json)
    }
}

#[derive(serde::Serialize)]
#[serde(untagged)]
pub(crate) enum QueryReport {
    Comparison(Comparison),
    Services(Page<ServiceLevel>),
    Incidents(Page<Incident>),
    Signals(Page<Recorded>),
}

pub(crate) async fn search(file: &Path, view: View, filter: Filter, baseline: Option<String>, now: Timestamp) -> Result<QueryReport, CliError> {
    let history = observation::open_read_only(file).await?;
    match (baseline, view) {
        (Some(deployment), _) => {
            let before = Filter { deployment: Some(deployment), ..filter.clone() };
            let (current, before) = tokio::join!(filter.services(&history, now), before.services(&history, now));
            match (current, before) {
                (Ok(current), Ok(before)) => Ok(QueryReport::Comparison(current.compare(before))),
                (Err(current), Ok(_)) => Err(Failure::from(current).into()),
                (Ok(_), Err(before)) => Err(Failure::from(before).into()),
                (Err(current), Err(before)) => Err(CliError::Multiple(Box::new(nonempty_collections::nev![Failure::from(current).into(), Failure::from(before).into()]))),
            }
        }
        (None, View::Services) => Ok(QueryReport::Services(filter.services(&history, now).await.map_err(Failure::from)?)),
        (None, View::Incidents) => Ok(QueryReport::Incidents(filter.incidents(&history, now).await.map_err(Failure::from)?)),
        (None, View::All | View::Logs | View::Metrics | View::Traces) => Ok(QueryReport::Signals(filter.read(&history, view.signals(), now).await.map_err(Failure::from)?)),
    }
}

impl fmt::Display for QueryReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Comparison(report) => {
                writeln!(out, "{} routes compared", report.changes.len())?;
                report.changes.iter().try_for_each(|change| {
                    let route = change.route.endpoint.as_deref().unwrap_or_default();
                    match change.p95_delta_ns {
                        Some(delta) => writeln!(out, "  {route} · {:+#} p95 change", SignedDuration::from_nanos_i128(delta)),
                        None => writeln!(out, "  {route} · p95 change unavailable"),
                    }
                })
            }
            Self::Services(page) => table(out, page, |out, row| {
                writeln!(
                    out,
                    "  {} {} {} · {} requests, {} failed, {} p95",
                    row.route.identity.name.as_deref().unwrap_or_default(),
                    row.route.method.as_deref().unwrap_or_default(),
                    row.route.endpoint.as_deref().unwrap_or_default(),
                    row.requests,
                    row.failed,
                    elapsed(core::time::Duration::from_nanos(row.p95_ns)),
                )
            }),
            Self::Incidents(page) => table(out, page, |out, row| writeln!(out, "  {row}")),
            Self::Signals(page) => table(out, page, |out, row| {
                writeln!(out, "  {} · {} · {}", row.sequence, row.received, row.batch.signal())?;
                match &row.batch {
                    Batch::Logs(_) => row.batch.logs().try_for_each(|(_, log)| {
                        let body = serde_json::to_string(&log.body).map_err(|_| fmt::Error)?;
                        writeln!(out, "    {} · {} · {body}", Batch::log_time(log, row.received), log.severity_text)
                    }),
                    Batch::Traces(_) => row.batch.spans().try_for_each(|(_, span)| {
                        let began = timestamp(span.start_time_unix_nano).unwrap_or(row.received);
                        let duration = core::time::Duration::from_nanos(span.end_time_unix_nano.saturating_sub(span.start_time_unix_nano));
                        writeln!(out, "    {began} · {} · {}", span.name, elapsed(duration))
                    }),
                    Batch::Metrics(request) => request
                        .resource_metrics
                        .iter()
                        .flat_map(|resource| &resource.scope_metrics)
                        .flat_map(|scope| &scope.metrics)
                        .try_for_each(|metric| writeln!(out, "    {} · {}", metric.name, metric.unit)),
                }
            }),
        }
    }
}

fn table<T>(out: &mut fmt::Formatter<'_>, page: &Page<T>, row: impl Fn(&mut fmt::Formatter<'_>, &T) -> fmt::Result) -> fmt::Result {
    writeln!(out, "{} records from {} to {}", page.records.len(), page.since, page.until)?;
    page.records.iter().try_for_each(|record| row(out, record))?;
    (page.omitted > 0).then(|| writeln!(out, "{} additional records omitted", page.omitted)).transpose()?;
    page.before.map_or(Ok(()), |before| writeln!(out, "Earlier records: --before {before}"))
}

impl HistoryArgs {
    fn path(&self, project: &Project) -> Result<PathBuf, CliError> { history_path(project, self.history.as_deref()) }

    async fn open(&self, project: &Project) -> Result<History, CliError> { Ok(observation::open(&self.path(project)?, self.retention()).await?) }

    fn retention(&self) -> Retention {
        let defaults = observation::retention();
        Retention { age: self.retain_for.map_or(defaults.age, Into::into), batches: self.retain_batches.unwrap_or(defaults.batches), bytes: self.retain_bytes.map_or(defaults.bytes, |size| size.0) }
    }
}

fn observation_view() -> ValueParser { ValueParser::new(PossibleValuesParser::new(View::VARIANTS.iter().copied().map(<&str>::from)).try_map(|word| word.parse::<View>())) }

fn body_size(text: &str) -> Result<NonZero<u32>, Box<dyn core::error::Error + Send + Sync>> {
    let Size(bytes) = text.parse()?;
    Ok(NonZero::<u32>::try_from(bytes)?)
}

fn history_path(project: &Project, explicit: Option<&Path>) -> Result<PathBuf, CliError> {
    match explicit {
        Some(path) if path.is_absolute() => Ok(path.to_owned()),
        Some(path) => Ok(project.directory()?.join(path)),
        None => project.home().map(|home| observation::history_file(&home)),
    }
}

pub(crate) fn history_file(host: &Host, explicit: Option<PathBuf>) -> PathBuf {
    explicit.or_else(|| std::env::var_os(HISTORY_PATH).map(PathBuf::from)).map_or_else(|| observation::history_file(&host.home), |path| host.root.join(path))
}

#[derive(Debug, Args)]
#[command(about = "Sample hosts, containers, PostgreSQL, Redis and declared Prometheus endpoints")]
pub(crate) struct Metrics {
    #[arg(long, help = "Send samples to an OpenTelemetry collector using its OTLP environment settings")]
    otlp: bool,
    #[arg(long, help = "Store the sample in the local observation history")]
    retain: bool,
    #[command(flatten)]
    history: HistoryArgs,
    #[command(flatten)]
    report: EnvironmentReport,
}

impl Metrics {
    pub(crate) fn run(self, project: &Project) -> Result<(), CliError> {
        let Self { otlp, retain, history, report: EnvironmentReport { environment: EnvironmentSelection { environment }, json } } = self;
        project.run("metrics", async |run, _, document, host| {
            let report = zirbana_deployment::metrics::collect(run, document, &environment, host).await?;
            let printed = show(&report, json);
            let retained = retain.then(|| history.path(project).map(|file| (file, history.retention()))).transpose();
            let publication = publish(run, &report, document, &environment, retained, otlp).await;
            CliError::multiple([printed, publication].into_iter().filter_map(Result::err).chain(report.has_failures().then(|| DeploymentError::PartialMetrics.into())))
        })
    }
}

pub(crate) async fn publish(run: &mut Run, report: &Collection, document: &Document, target: &Target, retention: Result<Option<(PathBuf, Retention)>, CliError>, otlp: bool) -> Result<(), CliError> {
    use futures::future::OptionFuture;

    match (retention, otlp) {
        (Ok(None), false) => Ok(()),
        (retention, otlp) => {
            let batch = report.batch();
            let received = Timestamp::now();
            run.bounded(async || {
                let stored = async {
                    match retention? {
                        Some((file, limits)) => Ok(observation::open(&file, limits).await?.record(&batch, received, None).await.map_err(Failure::from).map(drop)?),
                        None => Ok::<_, CliError>(()),
                    }
                };
                let exported = OptionFuture::from(otlp.then(async || {
                    let settings = target.environment(document)?.and_then(|environment| environment.telemetry.as_ref()).or(document.telemetry.as_ref());
                    let collector = observation::telemetry::collector(settings).map_err(CollectionError::from).map_err(DeploymentError::from)?;
                    match collector.send(&batch).await.map_err(CollectionError::from).map_err(DeploymentError::from)? {
                        Delivery::Accepted { warning } => {
                            warning.into_iter().for_each(|warning| tracing::warn!(%warning, "OTLP receiver accepted metrics with a warning"));
                            Ok(())
                        }
                        Delivery::Rejected { records, reason } => Err(DeploymentError::Metrics(CollectionError::Rejected { points: records, message: reason }).into()),
                    }
                }));
                let (stored, exported) = tokio::join!(stored, exported);
                CliError::multiple(stored.err().into_iter().chain(exported.and_then(Result::err)))
            })
            .await
        }
    }
}
