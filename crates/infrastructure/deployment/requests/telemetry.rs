use core::num::NonZero;
use core::pin::pin;
use std::path::PathBuf;

use async_trait::async_trait;
use clap::builder::{PossibleValuesParser, TypedValueParser, ValueParser};
use futures::StreamExt;
use http::{Method, StatusCode};
use jiff::Timestamp;
use jiff::civil::Date;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde_with::{DisplayFromStr, serde_as};
use strum::VariantArray;
use url::Url;
use zirbana::names::Name;
use zirbana::quantities::{Duration, Size};
use zirbana::reference::LOCAL;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::objectives::AlertRule;
use zirbana_monitoring::probes::Check;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::storage::{self, QueryKind, Retention};

use super::{AlertArgument, Effect, HeaderArgument, Moment, ProbeArguments, Reply, Request, defined};
use crate::host::{Host, Run, processors};
use crate::observation::{self, Failure, availability, queries};
use crate::plan::Target;
use crate::{DeploymentError, metrics};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct History {
    #[arg(long = "history", help = "SQLite observation database. Defaults to `ZIRBANA_OBSERVATIONS`, then the engine's user store")]
    #[schemars(description = "SQLite observation database. Defaults to the engine's user store")]
    pub file: Option<PathBuf>,
    #[arg(long, help = "Keep observations received within this period")]
    #[schemars(description = "Keep observations received within this period")]
    pub retain_for: Option<Duration>,
    #[arg(long, help = "Maximum retained batches")]
    #[schemars(description = "Maximum retained batches")]
    pub retain_batches: Option<NonZero<u32>>,
    #[arg(long, help = "Maximum retained OTLP payload bytes")]
    #[schemars(description = "Maximum retained OTLP payload bytes")]
    pub retain_bytes: Option<Size>,
}

impl History {
    fn path(&self, host: &Host) -> PathBuf { observation::history_path(host, self.file.clone()) }

    fn retention(&self) -> Retention {
        let defaults = Retention::default();
        Retention { age: self.retain_for.map_or(defaults.age, Into::into), batches: self.retain_batches.unwrap_or(defaults.batches), bytes: self.retain_bytes.map_or(defaults.bytes, |size| size.0) }
    }

    pub async fn open(&self, host: &Host) -> Result<TelemetryStore, DeploymentError> { Ok(observation::open(&self.path(host), self.retention()).await?) }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Metrics {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(long, help = "Send samples to an OpenTelemetry collector using its OTLP environment settings")]
    #[schemars(description = "Send samples to an OpenTelemetry collector using its OTLP environment settings")]
    #[serde(default)]
    pub otlp: bool,
    #[arg(long, help = "Store the sample in the local observation history")]
    #[schemars(description = "Store the sample in the local observation history")]
    #[serde(default)]
    pub retain: bool,
    #[command(flatten)]
    #[serde(default)]
    pub history: History,
}

#[async_trait(?Send)]
impl Request for Metrics {
    const NAME: &'static str = "metrics";
    const ABOUT: &'static str = "Sample hosts, containers, PostgreSQL, Redis and declared Prometheus endpoints";
    const EFFECT: Effect = Effect::Change;

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let Self { environment, otlp, retain, history } = self;
        defined(lifetime, host, async |run, definition| {
            let document = definition.document();
            let sampled = metrics::collect(run, document, &environment, host).await?;
            let sent = reply.send(&sampled);
            let published = observation::publish(run, &sampled, document, &environment, retain.then(|| (history.path(host), history.retention())), otlp).await;
            DeploymentError::all([sent, published, sampled.has_failures().then_some(DeploymentError::PartialMetrics).map_or(Ok(()), Err)].into_iter().filter_map(Result::err))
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

#[async_trait(?Send)]
impl Request for Cost {
    const NAME: &'static str = "cost";
    const ABOUT: &'static str = "Report provider catalog tariffs and optional account billing evidence";
    const EFFECT: Effect = Effect::Read;

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let (target, dates) = (Target::Named(self.environment), self.billed.map(|BillingPeriod { from, until }| from..until));
        defined(lifetime, host, async |run, definition| {
            let costs = run.bounded(async || observation::cost::read(definition.document(), &target, host, processors()?, dates).await).await?;
            reply.send_partial(costs, |costs| costs.partial().then_some(DeploymentError::Unresolved("cost observations")))
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct ReleaseImport {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[command(flatten)]
    #[serde(default)]
    pub history: History,
    #[arg(long, help = "Also export release signals using OpenTelemetry collector settings")]
    #[schemars(description = "Also export release signals using OpenTelemetry collector settings")]
    #[serde(default)]
    pub otlp: bool,
}

#[async_trait(?Send)]
impl Request for ReleaseImport {
    const NAME: &'static str = "telemetry releases";
    const ABOUT: &'static str = "Import recorded release operations from a named environment into observation history";
    const EFFECT: Effect = Effect::Change;

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let store = self.history.open(host).await?;
            let imported = observation::import_releases(run, &store, self.otlp, definition.document(), &self.environment, host).await?;
            reply.send_partial(imported, |imported| imported.partial().then(|| Failure::PartialRelease.into()))
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Query {
    #[arg(default_value_t, value_parser = kinds(), help = "Kind of record")]
    #[schemars(schema_with = "kind_schema")]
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

fn kinds() -> ValueParser { ValueParser::new(PossibleValuesParser::new(QueryKind::VARIANTS.iter().copied().map(<&str>::from)).try_map(|word| word.parse::<QueryKind>())) }

fn kind_schema(_: &mut SchemaGenerator) -> Schema { json_schema!({ "type": "string", "enum": QueryKind::VARIANTS.iter().copied().map(<&str>::from).collect::<Vec<_>>() }) }

#[async_trait(?Send)]
impl Request for Query {
    const NAME: &'static str = "telemetry query";
    const ABOUT: &'static str = "Read retained OpenTelemetry evidence or project a service or error report";
    const EFFECT: Effect = Effect::ReadLocal;

    async fn answer(self, run: &mut Run, client: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let Self { kind, history, since, until, namespace, environment, service, host, deployment, trace, before, limit, baseline } = self;
        let filter = storage::Query { since: since.map(|moment| moment.0), until: until.map(|moment| moment.0), namespace, environment, service, host, deployment, trace, before, limit };
        let file = observation::history_path(client, history);
        run.bounded(async || reply.send(&queries::search(&file, kind, filter, baseline, Timestamp::now()).await?)).await
    }
}

#[serde_as]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Probe {
    #[command(flatten)]
    #[serde(default)]
    pub history: History,
    #[command(flatten)]
    pub identity: ProbeArguments,
    pub endpoint: Url,
    #[arg(long, help = "HTTP method. Defaults to GET")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[schemars(with = "Option<String>", description = "HTTP method. Defaults to GET")]
    pub method: Option<Method>,
    #[arg(long = "header", value_name = "NAME:VALUE", help = "Send an HTTP request header. Repeat for multiple headers")]
    #[serde(default)]
    pub headers: Vec<HeaderArgument>,
    #[arg(long, help = "Maximum time for one request")]
    #[schemars(description = "Maximum time for one request")]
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

#[async_trait(?Send)]
impl Request for Probe {
    const NAME: &'static str = "telemetry probe";
    const ABOUT: &'static str = "Probe an HTTP endpoint from this machine and retain the result";
    const EFFECT: Effect = Effect::Change;

    async fn answer(self, run: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let Self { history, identity, endpoint, method, headers, timeout, expect_from, expect_to, watch } = &self;
        let declared = zirbana_monitoring::Probe::new(identity.identity(), endpoint.clone(), identity.every.into());
        let expected = expect_from.unwrap_or(*declared.expected.start())..=expect_to.unwrap_or(*declared.expected.end());
        let probe = zirbana_monitoring::Probe {
            method: method.clone().unwrap_or(declared.method),
            headers: headers.iter().map(|HeaderArgument(name, value)| (name.clone(), value.clone())).collect(),
            timeout: timeout.map_or(declared.timeout, Into::into),
            expected,
            ..declared
        };
        let store = run.bounded(async || history.open(host).await).await?;
        let mut record = async |check: Check<'_>| {
            let measured = availability::record(&store, check).await?;
            reply.send(&measured)?;
            Ok::<_, DeploymentError>(measured.check.failure.is_none())
        };
        if *watch {
            let mut results = pin!(probe.checks().map_err(Failure::from)?);
            run.held(async || {
                while let Some(check) = results.next().await {
                    record(check).await?;
                }
                Ok(())
            })
            .await
        } else {
            run.bounded(async || record(probe.check().await.map_err(Failure::from)?).await?.ok_or_else(|| Failure::ProbeUnavailable.into())).await
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Objective {
    #[command(flatten)]
    #[serde(default)]
    pub history: History,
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
    #[arg(long = "alert", help = "Alert rule: budget:short-window:long-window. Repeat for multiple windows")]
    #[serde(default)]
    pub alerts: Vec<AlertArgument>,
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

#[async_trait(?Send)]
impl Request for Objective {
    const NAME: &'static str = "telemetry slo";
    const ABOUT: &'static str = "Evaluate a service level objective against stored independent probes";
    const EFFECT: Effect = Effect::Change;

    async fn answer(self, run: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let Self { history, identity, target, window, until, alerts, webhook, webhook_timeout } = self;
        let rules = alerts.into_iter().map(|AlertArgument(rule)| rule).collect::<Vec<AlertRule>>();
        let path = history.path(host);
        run.bounded(async || {
            let store = match &webhook {
                Some(_) => history.open(host).await?,
                None => observation::open_read_only(&path).await?,
            };
            let evaluated = observation::objective(&store, &identity, target, window, until.map(|moment| moment.0), &rules).await?;
            let sent = reply.send(&evaluated);
            let notified = async {
                let Some(endpoint) = webhook else { return Ok(()) };
                let notifications = MonitoringStore::open(&path).await.map_err(Failure::from)?;
                observation::notify(&notifications, endpoint, webhook_timeout.into(), rules, &evaluated).await
            };
            DeploymentError::all([sent, notified.await].into_iter().filter_map(Result::err))
        })
        .await
    }
}
