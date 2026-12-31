use core::fmt;
use core::future::pending;
use core::net::SocketAddr;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{env, io};

use futures::StreamExt;
use futures::future::OptionFuture;
use jiff::Timestamp;
use jiff::fmt::friendly::SpanPrinter;
use reqwest::Client;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use url::Url;
use zirbana::names::Name;
use zirbana_monitoring::storage::RetentionSubject;
use zirbana_monitoring::{InvalidSetting, MonitoringStore};
use zirbana_telemetry::export::Destinations;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::{TelemetryServer, fetch};
use zirbana_telemetry::storage::{AnyFilter, AnyRecord, Forwarding, Page, Query};
use zirbana_telemetry::{OtlpExporter, TelemetryStore};

use super::collection;
use crate::definition::Definition;
use crate::host::progress::Progress;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::{DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [QUERIES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum QuerySource {
    History(Option<PathBuf>),
    #[serde(skip)]
    Followed(Option<PathBuf>),
    Shared(Name),
}

impl Default for QuerySource {
    fn default() -> Self { Self::History(None) }
}

impl Run {
    pub(crate) async fn search_history(
        &self,
        host: &Host,
        source: QuerySource,
        mut query: Query<AnyFilter>,
        reply: &mut dyn FnMut(&Page<AnyRecord>) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        match source {
            QuerySource::History(path) => {
                let store = TelemetryStore::new(&host.history(path));
                reply(&self.bounded(async || Ok::<_, DeploymentError>(store.read(&query, Timestamp::now()).await?)).await?)
            }
            QuerySource::Followed(path) => {
                let mut pages = TelemetryStore::new(&host.history(path)).follow(query).boxed();
                let following = async || {
                    while let Some(page) = pages.next().await {
                        reply(&page?)?;
                    }
                    Ok::<_, DeploymentError>(())
                };
                self.serve(following).await
            }
            QuerySource::Shared(environment) => {
                let searching = async |operator: &Operator<'_>| {
                    if !matches!(query.filter, AnyFilter::Exports(_)) {
                        query.origin.namespace.get_or_insert_with(|| operator.document.backend.to_string());
                        query.origin.environment.get_or_insert_with(|| operator.name().to_string());
                    }
                    let endpoints = collection::stores(operator.environment).map(|store| store.endpoint.as_ref());
                    let fetched = operator.run.bounded(async || Ok::<_, DeploymentError>(fetch(&Client::new(), endpoints, &query, Limits::default()).await?));
                    fetched.await.map_err(during(format_args!("query the observations of {environment}")))
                };
                reply(&Definition::load(self, host).await?.operate(self, host, &environment, searching).await?)
            }
        }
    }
}

// --- [REPORTS]

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display("telemetry at {url}\n")]
pub struct Dashboard {
    pub url: Url,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct RetentionReport(pub BTreeMap<RetentionSubject, Duration>);

impl fmt::Display for RetentionReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.iter().try_for_each(|(subject, age)| writeln!(out, "{subject} · {}", SpanPrinter::new().unsigned_duration_to_string(age))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Run {
    pub(crate) async fn retain_history(&self, history: PathBuf, ages: BTreeMap<RetentionSubject, Duration>, abandon: Option<String>) -> Result<RetentionReport, DeploymentError> {
        let (telemetry, monitoring, now) = (TelemetryStore::new(&history), MonitoringStore::new(&history), Timestamp::now());
        let retaining = async || {
            if !ages.is_empty() {
                monitoring.retain(ages, now).await?;
            }
            OptionFuture::from(abandon.as_deref().map(|destination| telemetry.abandon(destination, now))).await.transpose()?;
            let signals = telemetry.retention().await?.into_iter().map(|(signal, limits)| (RetentionSubject::Signal(signal), limits.age));
            Ok::<_, DeploymentError>(RetentionReport(signals.chain(monitoring.retention().await?).collect()))
        };
        self.bounded(retaining).await
    }

    pub(crate) async fn serve_history(
        &self,
        history: &Path,
        bind: SocketAddr,
        limits: Limits,
        otlp: Option<String>,
        ready: impl FnOnce(&Dashboard) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let exporter = otlp.map(|destination| OtlpExporter::new(&Destinations::default(), env::vars_os()).map(|exporter| (destination, exporter))).transpose()?;
        let listening = |source: io::Error| DeploymentError::from(source).during("listen for telemetry");
        let listener = TcpListener::bind(bind).await.map_err(listening)?;
        let address = listener.local_addr().map_err(listening)?;
        let url = Url::parse(&format!("http://{address}")).map_err(|error| InvalidSetting { setting: "bind", reason: format!("gives no URL. {address}: {error}") })?;
        let store = TelemetryStore::new(history);
        store.expire(Timestamp::now()).await?;
        self.progressed(Progress::Dashboard { url: url.clone() });
        ready(&Dashboard { url })?;
        let (running, stop) = (self.unlimited(), CancellationToken::new());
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
        served.map_err(during("serve the telemetry receiver"))
    }
}
