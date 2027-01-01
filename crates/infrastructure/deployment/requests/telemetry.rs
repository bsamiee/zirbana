use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::str::FromStr;
use std::path::PathBuf;

use bytesize::ByteSize;
use clap::builder::{PossibleValuesParser, TypedValueParser, ValueParser};
use http::{Method, StatusCode};
use jiff::Timestamp;
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{As, DeserializeFromStr, DisplayFromStr, serde_as, skip_serializing_none};
use strum::VariantArray;
use url::Url;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::quantities::{Duration, Size};
use zirbana_monitoring::alerts::{self, Rule, Silence};
use zirbana_monitoring::objectives::{BurnRate, ObjectiveReport};
use zirbana_monitoring::probes::{Check, HttpRequest, ProbeIdentity, Target};
use zirbana_monitoring::storage::RetentionSubject;
use zirbana_monitoring::{InvalidSetting, MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::TelemetryServer;
use zirbana_telemetry::signals::Severity;
use zirbana_telemetry::storage::{AnyRecord, Page, QueryKind};
use zirbana_telemetry::{Signal, TelemetryStore};

use super::{Assignment, Moment, Project, choice, describe, operations};
use crate::DeploymentError;
use crate::observation::alerts::{AlertAcknowledgeReport, AlertListReport, AlertSilenceReport, Dispatch, ThresholdReport};
use crate::observation::{metrics, release};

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
    #[arg(long, default_value = "1m", help = "Interval that holds one check")]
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

#[serde_as]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase")]
pub struct Receiver {
    #[arg(long, help = "POST live firing and recovery transitions to this URL. Overrides declared receivers on telemetry alert")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[schemars(with = "Option<Url>")]
    pub webhook: Option<Url>,
    #[arg(long, default_value = "10s", help = "Maximum time for one request to the webhook")]
    pub webhook_timeout: Duration,
}

impl Receiver {
    fn webhook(self) -> Result<Option<alerts::Receiver>, InvalidSetting> {
        self.webhook.map(|endpoint| alerts::Receiver::webhook("webhook", endpoint, http::HeaderMap::new(), self.webhook_timeout.into())).transpose()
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
    #[serde(serialize_with = "attribute_map", skip_serializing_if = "Vec::is_empty")]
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
    #[arg(long, requires = "deployment", help = "Compare timings and errors with this deployment ID")]
    pub baseline: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = describe::<Self>)]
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

// --- [OPERATIONS] ----------------------------------------------------------------------

choice! {
    QuerySource {
        Environment { #[arg(long, help = "Read the shared observation store of this named environment")] shared: Name } => Self::Shared(shared),
        Recorded {
            #[command(flatten)]
            stored: History,
            #[arg(long, help = "Keep reporting what arrives, also from other processes")]
            follow: bool,
        } => if follow { Self::Followed(stored.history) } else { Self::History(stored.history) },
    }
}

fn words<Word: VariantArray + Copy + Send + Sync + Into<&'static str> + FromStr<Err = strum::ParseError>>() -> ValueParser {
    ValueParser::new(PossibleValuesParser::new(Word::VARIANTS.iter().map(|&word| word.into())).try_map(|word| word.parse::<Word>()))
}

fn attribute_map<S: Serializer>(attributes: &[Assignment<String, String>], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_map(attributes.iter().map(|Assignment(name, value)| (name, value)))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    metrics: Create Metrics(target)[history: History] {
        #[arg(long, help = "Send this sample, after any a collector has yet to accept, using its OTLP environment settings")]
        otlp: bool,
        #[arg(long, help = "Store the sample in the local observation history")]
        retain: bool,
    } = |context| async {
        let sampled = context.sample().await?;
        let store = TelemetryStore::new(&context.host.history(history.history));
        let unpublished = if retain || otlp { context.publish(&sampled, &store, otlp).await.err() } else { None };
        let unresolved = sampled.has_failures().then_some(DeploymentError::unresolved("metric samples"));
        Ok::<_, DeploymentError>((sampled, unpublished.into_iter().chain(unresolved)))
    } => metrics::Collection, "Sample hosts, containers, daemons, databases, queues, routes, certificates and declared Prometheus endpoints";

    telemetry query: Read Query(Project, |request| if matches!(request.source, QuerySource::Shared(_)) { Project::Required } else { Project::Directory })[filters: QueryFilters] {
        #[arg(value_parser = words::<QueryKind>(), help = "Kind of record. Defaults to batches, or to services with a baseline")]
        kind: Option<QueryKind>,
        #[command(flatten)]
        #[schemars(description = "The observation database to read, as a file for `history` or that of a named environment for `shared`. Defaults to the one of the user")]
        #[serde(default)]
        source: QuerySource,
    } = |folder, reply| async {
        let kind = kind.unwrap_or_else(|| filters.baseline.as_ref().map_or_default(|_| QueryKind::Services));
        let filters = QueryFilters { limit: filters.limit.or(NonZero::new(100)), ..filters };
        folder.run.search_history(folder.host, source, kind.query(serde_json::to_value(&filters)?)?, &mut |page| reply.send(page)).await
    } => Page<AnyRecord> as Single, "Read retained OpenTelemetry evidence or project a service or error report";

    telemetry probe: Create Probe(Project::Directory)[history: History, identity: ProbeArguments] {
        #[arg(help = "Address to probe, as http://, https://, tcp://host:port, tls://host:port, or grpc://host:port/service and grpcs:// for the gRPC health protocol")]
        #[serde(deserialize_with = "As::<DisplayFromStr>::deserialize")]
        #[schemars(with = "Url")]
        endpoint: Url,
        #[command(flatten)]
        #[schemars(description = "What is asked of an HTTP or HTTPS address, and which statuses are accepted")]
        http: Option<HttpArguments>,
        #[arg(long = "check-timeout", help = "Maximum time for one check. Defaults to the cadence")]
        timeout: Option<Duration>,
        #[arg(long, help = "Continue probing on the stated cadence")]
        #[serde(skip)]
        watch: bool,
    } = |folder, reply| async {
        let target = match http {
            Some(http) => Target::Http(http.request(endpoint)),
            None => Target::try_from(endpoint)?,
        };
        let probe = zirbana_monitoring::Probe::new(identity.identity(), target, &[], identity.every.into())?.timeout(timeout.unwrap_or(identity.every).into());
        folder.run.probe(&MonitoringStore::new(&folder.host.history(history.history)), probe, watch, &mut |check| reply.send(check)).await
    } => Check<'answer> as Single, "Probe an HTTP, gRPC, TCP or TLS endpoint from this machine and retain the result";

    telemetry serve: Change Serve(Project::Directory)[history: History] {
        #[arg(long, default_value_t = (Ipv4Addr::LOCALHOST, TelemetryServer::PORT.get()).into(), help = "Address to listen at")]
        bind: SocketAddr,
        #[arg(long, help = format!("Maximum encoded and decoded OTLP body size. Defaults to {}", ByteSize(Limits::default().body_bytes.get())))]
        request_bytes: Option<Size>,
        #[arg(long, help = format!("Maximum concurrent exports and, separately, maximum concurrent queries. Defaults to {}", Limits::default().requests))]
        in_flight: Option<NonZero<u16>>,
        #[arg(long, help = "Time one export or query may take, its wait included")]
        request_timeout: Option<Duration>,
        #[arg(long, value_name = "DESTINATION")]
        #[arg(help = "Forward received telemetry to the collector configured by OTEL_EXPORTER_OTLP_* and retry pending exports for this destination")]
        otlp: Option<String>,
    } = |folder, reply| async {
        let defaults = Limits::default();
        let limits = Limits {
            body_bytes: request_bytes.map_or(defaults.body_bytes, |Size(bytes)| bytes),
            requests: in_flight.unwrap_or(defaults.requests),
            timeout: request_timeout.map_or(defaults.timeout, Into::into),
        };
        let ready = |dashboard: &Dashboard| reply.send(dashboard).map(|()| reply.settled());
        folder.run.serve_history(&folder.host.history(history.history), bind, limits, otlp, ready).await
    } => Dashboard as Watch { overlaps: false }, "Serve the dashboard, Prometheus metrics and OpenTelemetry receiver";

    telemetry slo: Change Evaluation(Project::Directory)[history: History, identity: ProbeArguments, receiver: Receiver] {
        #[arg(help = "Name of the objective, such as pages. It tells its alerts from those of other objectives for the same probe")]
        objective: Name,
        #[arg(long, help = "Target availability as a fraction between zero and one")]
        #[schemars(with = "f64")]
        target: Decimal,
        #[arg(long, default_value = "7d", help = "Period the objective covers")]
        window: Duration,
        #[arg(long, help = "Report on a period ending at this RFC 3339 or Unix timestamp. Omit to evaluate live and send alerts")]
        until: Option<Moment>,
        #[arg(long = "alert", help = "Alert rule as name=budget:short-window:long-window. Both names identify the alert when its settings change")]
        #[serde(deserialize_with = "As::<Vec<DisplayFromStr>>::deserialize")]
        #[schemars(with = "Vec<String>")]
        alerts: Vec<Rule<BurnRate>>,
    } = |folder, reply| async {
        let objective = ServiceLevelObjective::new(objective.to_string(), target, window.into(), identity.every.into(), alerts)?;
        let receiver = if until.is_none() { receiver.webhook()? } else { None };
        let store = MonitoringStore::new(&folder.host.history(history.history));
        folder.run.judge_objective(&store, identity.identity(), &objective, until.map(|Moment(at)| at), receiver, &mut |report| reply.send(report)).await
    } => ObjectiveReport<'answer> as Single, "Evaluate a service level objective against stored independent probes";

    telemetry alert: Change Thresholds(environment, "The named environment, whose `alert` rules are judged")[history: History, receiver: Receiver] {
        #[arg(long, allow_negative_numbers = true, help = "Report at this RFC 3339 or Unix timestamp. Omit to evaluate live and send alerts")]
        until: Option<Moment>,
        #[arg(long, value_name = "NAME=VALUE")]
        #[arg(help = "End the alerts of every series with this attribute, such as host.name of a removed machine. Repeat it to name one subject by more attributes")]
        end: Vec<Assignment<String, String>>,
    } = |operator| async {
        let dispatch = match until {
            Some(_) => None,
            None => {
                let timeout = receiver.webhook_timeout.into();
                Some(Dispatch { ended: end.into_iter().map(Assignment::into_pair).collect(), receiver: receiver.webhook()?, timeout })
            }
        };
        operator.judge_alerts(&operator.host.history(history.history), until.map_or_else(Timestamp::now, |Moment(at)| at), dispatch).await
    } => ThresholdReport, "Judge the declared limits of an environment on its stored metrics, and end the alerts of a subject that is gone";

    telemetry releases: Change ReleaseImport(environment)[history: History] {
        #[arg(long, help = "Also export release signals using OpenTelemetry collector settings")]
        otlp: bool,
    } = |operator| operator.import_releases(&TelemetryStore::new(&operator.host.history(history.history)), otlp) => release::Import,
        "Import recorded release operations from a named environment into observation history";

    telemetry retention: Replace Retention(Project::Directory)[history: History] {
        #[arg(
            long,
            value_name = "SUBJECT=AGE",
            help = "Keep a signal, `checks` or `alerts` this long, such as logs=30d. Repeat it for each. Batches that wait for export expire too, and the age of checks bounds the \
                window of an objective"
        )]
        keep: Vec<Assignment<RetentionSubject, Duration>>,
        #[arg(long, value_name = "DESTINATION", help = "Stop owing the batches that wait for this destination, such as backend/environment of a collector that is gone")]
        abandon: Option<String>,
    } = |folder| {
        let ages = keep.into_iter().map(|Assignment(subject, age)| (subject, age.into())).collect();
        folder.run.retain_history(folder.host.history(history.history), ages, abandon)
    } => RetentionReport, "Show or change how long the observation history keeps each signal and probe checks";

    alert list: Read Alerts(environment) {
        #[arg(long, help = "Read the alert history of this machine in place of the first shared store that answers")]
        machine: Option<Name>,
        #[arg(long, help = "List firing alerts")]
        active: bool,
        #[arg(long, help = "Read alerts evaluated at or after this time")]
        since: Option<Moment>,
        #[arg(long, help = "Maximum number of alerts per machine. Defaults to 100")]
        limit: Option<NonZero<u32>>,
    } = |operator| operator.alerts(machine.as_ref(), active, since.map(|Moment(at)| at), limit) => AlertListReport, "List firing and recovered alerts and active silences";

    alert silence: Change SilenceAlerts(environment) {
        #[arg(long, help = "Silence alerts on this machine alone")]
        machine: Option<Name>,
        #[arg(long = "for", help = "Time the silence lasts")]
        duration: Duration,
        #[arg(long, value_name = "PATH", help = "Silence what lies within this path, such as shop/production/web/routes. Reports of alerts have it as `definition`")]
        scope: Option<String>,
        #[arg(long, help = "Match only this alert rule")]
        rule: Option<String>,
        #[arg(long, value_name = "NAME=VALUE", help = "Require this attribute on the alert subject")]
        subject: Vec<Assignment<String, String>>,
        #[arg(long, help = "Reason for the silence")]
        reason: Option<String>,
    } = |operator| {
        let created = Timestamp::now();
        let until = created.saturating_add(core::time::Duration::from(duration)).unwrap_or(Timestamp::MAX);
        let subject = subject.into_iter().map(Assignment::into_pair).collect();
        operator.silence_alerts(machine.as_ref(), Silence { definition: scope.unwrap_or_default(), rule, subject, until, created, reason })
    } => AlertSilenceReport, "Silence notifications for matching alerts until a stated time";

    alert acknowledge: Change AcknowledgeAlert(environment) {
        #[arg(help = "The occurrence ID shown by alert list")]
        occurrence: Uuid,
        #[arg(long, help = "Machine that holds the occurrence. Defaults to the first that answers and knows it")]
        machine: Option<Name>,
    } = |operator| operator.acknowledge_alert(machine.as_ref(), occurrence) => AlertAcknowledgeReport, "Acknowledge a firing alert occurrence";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::observation::history::{Dashboard, QuerySource, RetentionReport};
