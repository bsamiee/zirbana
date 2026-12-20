use core::num::NonZero;
use core::time::Duration;
use futures::future::OptionFuture;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Args, Subcommand};
use jiff::Timestamp;
use jiff::civil::Date;
use reqwest::{StatusCode, Url};
use serde::Serialize;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use zirbana_deployment::error::DeploymentError;
use zirbana_deployment::plan::Target;
use zirbana_deployment::observation::{self, Error, availability};
use zirbana_deployment::metrics::MetricsError;
use zirbana_metrics::otlp::Delivery;
use zirbana_metrics::receiver::{Limits, serve};
use zirbana_metrics::report::{Filter, View};
use zirbana_metrics::availability::{Alert, Objective, Probe, ProbeKey};
use zirbana_metrics::history::{History, Retention};

use crate::report::show;
use crate::project::{Home, Project, blocked, ran, sited};
use crate::error::CliError;
use crate::invocation::{EnvironmentReport, EnvironmentSelection, targeted, waited};

#[derive(Debug, Subcommand)]
pub(crate) enum Observe {
    #[command(about = "Read retained OpenTelemetry evidence or project a service or incident report")]
    Query {
        #[arg(default_value_t, help = "View to read [all, logs, metrics, traces, services, incidents]")]
        view: View,
        #[command(flatten)]
        query: Search,
        #[arg(long, requires = "deployment", conflicts_with = "before", help = "Compare route timings with this deployment ID")]
        baseline: Option<String>,
    },
    #[command(about = "Probe an HTTP endpoint from this machine and retain the result")]
    Probe {
        #[command(flatten)]
        history: Stored,
        #[command(flatten)]
        identity: ProbeIdentity,
        endpoint: Url,
        #[arg(long, default_value = "10s", value_parser = waited)]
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
    Objective {
        #[command(flatten)]
        history: Stored,
        #[command(flatten)]
        identity: ProbeIdentity,
        #[arg(long, help = "Target availability as a fraction between zero and one")]
        target: f64,
        #[arg(long, default_value = "7d", value_parser = waited)]
        window: Duration,
        #[arg(long)]
        until: Option<Timestamp>,
        #[command(flatten)]
        alert: AlertArgs,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Serve the dashboard and accept OTLP over HTTP")]
    Serve {
        #[command(flatten)]
        history: Stored,
        #[arg(long, default_value = "127.0.0.1:4318")]
        bind: SocketAddr,
        #[arg(long, default_value = "4194304", help = "Maximum encoded and decoded OTLP body size in bytes")]
        request_bytes: NonZero<u32>,
        #[arg(long, default_value = "8", help = "Maximum concurrent ingestion and query requests")]
        in_flight: NonZero<u16>,
        #[arg(long, default_value = "10s", value_parser = waited, help = "Time for one exporter to send its request body")]
        request_timeout: Duration,
    },
    #[command(about = "Import recorded release operations from a named environment into observation history")]
    Releases {
        #[arg(value_parser = targeted())]
        environment: Target,
        #[command(flatten)]
        host: Project,
        #[command(flatten)]
        history: HistoryArgs,
        #[arg(long, help = "Also export release signals using OpenTelemetry collector settings")]
        otlp: bool,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Report provider catalog tariffs and optional account billing evidence")]
    Costs {
        #[arg(value_parser = targeted())]
        environment: Target,
        #[command(flatten)]
        host: Project,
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
    #[command(flatten)]
    history: Stored,
    #[arg(long, help = "First event timestamp to include, in RFC 3339. Defaults to one hour before --until")]
    since: Option<Timestamp>,
    #[arg(long, help = "Last event timestamp to include, in RFC 3339. Defaults to the current time")]
    until: Option<Timestamp>,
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
    #[arg(long, help = "Maximum stored batches to return. Defaults to 100")]
    limit: Option<NonZero<u32>>,
    #[arg(long, help = "Print a compact JSON report")]
    json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct HistoryArgs {
    #[arg(long, env = "ZIRBANA_OBSERVATIONS", help = "SQLite observation database. Defaults to the engine's user store")]
    history: Option<PathBuf>,
    #[arg(long, value_parser = waited, help = "Keep observations received within this period, seven days by default")]
    retain_for: Option<Duration>,
    #[arg(long, help = "Maximum retained batches, 20000 by default")]
    retain_batches: Option<NonZero<u32>>,
    #[arg(long, help = "Maximum retained OTLP payload bytes, 512 MiB by default")]
    retain_bytes: Option<NonZero<u64>>,
}

#[derive(Debug, Args)]
pub(crate) struct Stored {
    #[command(flatten)]
    home: Home,
    #[command(flatten)]
    history: HistoryArgs,
}

#[derive(Debug, Args)]
pub(crate) struct ProbeIdentity {
    #[arg(long)]
    name: String,
    #[arg(long)]
    vantage: String,
    #[arg(long)]
    namespace: String,
    #[arg(long)]
    environment: String,
    #[arg(long, default_value = "1m", value_parser = waited)]
    every: Duration,
}

#[derive(Debug, Args)]
pub(crate) struct AlertArgs {
    #[arg(long, requires_all = ["short_window", "long_window"], help = "Fraction of the error budget consumed within the long window that triggers an alert")]
    budget: Option<f64>,
    #[arg(long, requires = "budget", value_parser = waited)]
    short_window: Option<Duration>,
    #[arg(long, requires = "budget", value_parser = waited)]
    long_window: Option<Duration>,
    #[arg(long, requires = "budget", help = "POST firing and recovery transitions to this URL")]
    webhook: Option<Url>,
    #[arg(long, default_value = "10s", value_parser = waited)]
    webhook_timeout: Duration,
}

impl Observe {
    pub(crate) fn run(self) -> Result<(), CliError> {
        match self {
            Self::Query { view, query, baseline } => blocked(async move {
                let (history, filter, json) = query.open().await?;
                let now = Timestamp::now();
                match baseline {
                    Some(deployment) => {
                        let baseline = Filter { deployment: Some(deployment), ..filter.clone() };
                        let signals = View::Services.signals();
                        let (current, baseline) = tokio::try_join!(filter.read(&history, signals, now), baseline.read(&history, signals, now)).map_err(Error::from)?;
                        print(&current.services().compare(baseline.services()), json)
                    }
                    None => {
                        let page = filter.read(&history, view.signals(), now).await.map_err(Error::from)?;
                        match view {
                            View::Services => print(&page.services(), json),
                            View::Incidents => print(&page.incidents(), json),
                            View::All | View::Logs | View::Metrics | View::Traces => print(&page, json),
                        }
                    }
                }
            }),
            Self::Probe { history, identity, endpoint, timeout, expect_from, expect_to, watch, json } => blocked(async move {
                let history = history.open().await?;
                let ProbeIdentity { name, vantage, namespace, environment, every } = identity;
                let probe = Probe::new(name, vantage, endpoint, timeout, expect_from..=expect_to).map_err(Error::from)?;
                let client = availability::client()?;
                let schedule = availability::Schedule::new(every)?;
                let sample = async |at| {
                    let report = availability::sample(&history, &client, &probe, &namespace, &environment, at).await?;
                    print(&report, json)?;
                    Ok::<_, CliError>(report.sample.available())
                };
                match watch {
                    false => sample(schedule.current(Timestamp::now())?).await?.then_some(()).ok_or_else(|| Error::ProbeUnavailable.into()),
                    true => schedule.watch(Shutdown::listen()?.ended(), async |at| sample(at).await.map(drop)).await,
                }
            }),
            Self::Objective { history, identity, target, window, until, alert, json } => blocked(async move {
                let path = history.history.path(&history.home);
                let history = history.open().await?;
                let objective = Objective::new(target, window, identity.every).map_err(Error::from)?;
                let rule = alert.budget.zip(alert.long_window).zip(alert.short_window).map(|((budget, long), short)| Alert::new(budget, long, short)).transpose().map_err(Error::from)?;
                let now = Timestamp::now();
                let report = availability::objective(&history, identity.key(), objective, rule, until.unwrap_or(now), now).await?;
                print(&report, json)?;
                match alert.webhook.zip(rule) {
                    Some((endpoint, rule)) => Ok(availability::notify(&path, &availability::client()?, endpoint, alert.webhook_timeout, objective, rule, &report).await?),
                    None => Ok(()),
                }
            }),
            Self::Serve { history, bind, request_bytes, in_flight, request_timeout } => blocked(async move {
                let history = history.open().await?;
                let listener = TcpListener::bind(bind).await?;
                writeln!(io::stderr(), "Observation dashboard at http://{}", listener.local_addr()?)?;
                let limits = Limits { body_bytes: request_bytes, requests: in_flight, body_timeout: request_timeout };
                let shutdown = Shutdown::listen()?;
                Ok(serve(listener, history, limits, shutdown.ended()).await?)
            }),
            Self::Releases { environment, host, history, otlp, json } => ran("observe releases", &host, async |run, _, document, controller| {
                let history = history.open(&host.home).await?;
                let fallback = match &environment {
                    Target::Local => None,
                    Target::Named(name) => document.environment(name).and_then(|environment| environment.telemetry.as_ref()),
                }
                .or(document.telemetry.as_ref());
                let collector = otlp.then(|| observation::telemetry::collector(fallback)).transpose().map_err(Error::from)?;
                let report = run.bounded(async || observation::release::import(&history, collector.as_ref(), &document, &environment, &controller).await).await?;
                print(&report, json)?;
                (!report.partial()).then_some(()).ok_or_else(|| Error::PartialRelease.into())
            }),
            Self::Costs { environment, host, billed_from, billed_until, json } => ran("observe costs", &host, async |run, _, document, controller| {
                let dates = billed_from.zip(billed_until).map(|(start, end)| start..end);
                let report = run.bounded(async || observation::cost::read(&document, &environment, &controller, zirbana_deployment::host::processors()?, dates).await).await?;
                print(&report, json)
            }),
        }
    }
}

struct Shutdown {
    interrupted: tokio::signal::unix::Signal,
    terminated: tokio::signal::unix::Signal,
}

impl Shutdown {
    fn listen() -> io::Result<Self> { Ok(Self { interrupted: signal(SignalKind::interrupt())?, terminated: signal(SignalKind::terminate())? }) }

    async fn ended(mut self) {
        tokio::select! { _ = self.interrupted.recv() => (), _ = self.terminated.recv() => () }
    }
}

impl ProbeIdentity {
    fn key(&self) -> ProbeKey<'_> { ProbeKey { namespace: &self.namespace, environment: &self.environment, name: &self.name, vantage: &self.vantage } }
}

impl Search {
    async fn open(self) -> Result<(History, Filter, bool), Error> {
        let Self { history, since, until, namespace, environment, service, host, deployment, trace, before, limit, json } = self;
        let history = history.open().await?;
        let filter = Filter { since, until, namespace, environment, service, host, deployment, trace, before, limit };
        Ok((history, filter, json))
    }
}

impl Stored {
    async fn open(&self) -> Result<History, Error> { self.history.open(&self.home).await }
}

impl HistoryArgs {
    fn path(&self, home: &Home) -> PathBuf { self.history.clone().unwrap_or_else(|| observation::history_file(&home.home)) }

    pub(crate) async fn open(&self, home: &Home) -> Result<History, Error> {
        let path = self.path(home);
        let defaults = observation::retention();
        let retention = Retention { age: self.retain_for.unwrap_or(defaults.age), batches: self.retain_batches.unwrap_or(defaults.batches), bytes: self.retain_bytes.unwrap_or(defaults.bytes) };
        observation::open(&path, retention).await
    }
}

fn print(value: &impl Serialize, json: bool) -> Result<(), CliError> {
    Ok(crate::report::pretty(value, json)?)
}

#[derive(Debug, Args)]
#[command(about = "Sample container resources and PostgreSQL activity", long_about = None)]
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
    pub(crate) fn run(self) -> Result<(), CliError> {
        let Self { otlp, retain, history, report: EnvironmentReport { environment: EnvironmentSelection { environment }, json, host } } = self;
        ran("metrics", &host, async |run, written, document, controller| {
            let report = zirbana_deployment::metrics::collect(run, &document, &environment, &controller).await.map_err(sited(&written, &document))?;
            show(&report, json)?;
            if retain || otlp {
                let batch = report.batch();
                run.bounded(async || {
                    let record = OptionFuture::from(
                        retain.then(async || { history.open(&host.home).await?.record(&batch, Timestamp::now(), None).await.map_err(Error::from) }),
                    );
                    let export = OptionFuture::from(otlp.then(async || {
                        let settings = environment.environment(&document)?.and_then(|environment| environment.telemetry.as_ref()).or(document.telemetry.as_ref());
                        let collector = observation::telemetry::collector(settings).map_err(MetricsError::from)?;
                        match collector.send(&batch).await.map_err(MetricsError::from)? {
                            Delivery::Accepted { warning } => {
                                warning.into_iter().for_each(|warning| tracing::warn!(%warning, "OTLP receiver accepted metrics with a warning"));
                                Ok(())
                            }
                            Delivery::Rejected { records, reason } => Err(DeploymentError::Metrics(MetricsError::Rejected { points: records, message: reason })),
                        }
                    }));
                    let (stored, exported) = tokio::join!(record, export);
                    match (stored.transpose(), exported.transpose()) {
                        (Err(store), Err(export)) => {
                            tracing::error!(error = %export, "OTLP export also failed");
                            Err(CliError::from(store))
                        }
                        (stored, exported) => {
                            stored?;
                            exported?;
                            Ok(())
                        }
                    }
                })
                .await?;
            }
            Ok((!report.has_failures()).then_some(()).ok_or(DeploymentError::PartialMetrics)?)
        })
    }
}
