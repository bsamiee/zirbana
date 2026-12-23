use core::pin::pin;
use std::io::{self, Write};
use std::path::PathBuf;

use futures::{FutureExt, StreamExt};
use jiff::Timestamp;
use tokio::net::TcpListener;
use tokio::signal::unix::SignalKind;
use zirbana::app::process::Stop;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::Host;
use zirbana_deployment::observation::{self, Failure, availability, queries};
use zirbana_deployment::requests::ProbeRequest;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::objectives::AlertRule;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::storage::{Query, Retention};
use zirbana_telemetry::{OtlpReceiver, TelemetryStore};
use zirbana_terminal::process::wait_for_signal;
use zirbana_terminal::program::Runtime;

use super::blocked;
use crate::arguments::{Alert, History, NamedReport, Project, Search, Telemetry};
use crate::errors::{Action, CliError};
use crate::output::{print, report, show};

// --- [TYPES] ---------------------------------------------------------------------------

impl History {
    pub(super) fn path(&self, host: &Host) -> PathBuf { observation::history_path(host, self.file.clone()) }

    pub(super) fn retention(&self) -> Retention {
        let defaults = observation::retention();
        Retention { age: self.retain_for.map_or(defaults.age, Into::into), batches: self.retain_batches.unwrap_or(defaults.batches), bytes: self.retain_bytes.map_or(defaults.bytes, |size| size.0) }
    }

    async fn open(&self, host: &Host) -> Result<TelemetryStore, DeploymentError> { Ok(observation::open(&self.path(host), self.retention()).await?) }

    async fn open_checks(&self, host: &Host) -> Result<MonitoringStore, DeploymentError> {
        self.open(host).await?;
        Ok(observation::open_checks(&self.path(host)).await?)
    }
}

impl Alert {
    fn rules(&self) -> Vec<AlertRule> {
        let single = self.budget.zip(self.short_window).zip(self.long_window).map(|((budget, short), long)| AlertRule { budget, short: short.into(), long: long.into() });
        self.rules.iter().map(|rule| rule.0).chain(single).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn execute(project: Project, command: Telemetry) -> Result<(), CliError> {
    match command {
        Telemetry::Releases { report: NamedReport { environment, json }, history, otlp } => project.run("telemetry releases", async |run, document, host| {
            let store = history.open(host).await?;
            let imported = observation::import_releases(run, &store, otlp, document, &environment, host).await?;
            report(&imported, json, imported.partial().then(|| Failure::PartialRelease.into()))
        }),
        Telemetry::Query { kind, search, baseline } => {
            let host = project.host()?;
            let Search { history, since, until, namespace, environment, service, host: machine, deployment, trace, before, limit, json } = search;
            let filter = Query { since: since.map(|moment| moment.0), until: until.map(|moment| moment.0), namespace, environment, service, host: machine, deployment, trace, before, limit };
            blocked(async { Ok(show(&queries::search(&observation::history_path(&host, history), kind, filter, baseline, Timestamp::now()).await?, json)?) })
        }
        Telemetry::Probe { history, identity, endpoint, method, headers, timeout, expect_from, expect_to, watch, json } => {
            let host = project.host()?;
            let request = ProbeRequest { identity, endpoint, method, headers, timeout, expect_from, expect_to };
            blocked(async { Ok(probe(&host, &history, &request, watch, json).await?) })
        }
        Telemetry::Slo { history, identity, target, window, until, alert, json } => {
            let host = project.host()?;
            blocked(async {
                let rules = alert.rules();
                let checks = match &alert.webhook {
                    Some(_) => history.open_checks(&host).await?,
                    None => observation::open_checks_read_only(&history.path(&host)).await.map_err(DeploymentError::from)?,
                };
                let evaluated = observation::objective(&checks, &identity, target, window, until.map(|moment| moment.0), &rules).await.map_err(DeploymentError::from)?;
                let printed = show(&evaluated, json);
                let notified = match alert.webhook {
                    Some(endpoint) => observation::notify(&checks, endpoint, alert.webhook_timeout.into(), rules, &evaluated).await,
                    None => Ok(()),
                };
                Ok(DeploymentError::all([printed, notified].into_iter().filter_map(Result::err))?)
            })
        }
        Telemetry::Serve { history, bind, request_bytes, in_flight, request_timeout, json } => {
            let host = project.host()?;
            let serving = async {
                let stopped = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
                let store = history.open(&host).await?;
                let listening = |source| CliError::Io { action: Action::Listen, source };
                let listener = TcpListener::bind(bind).await.map_err(listening)?;
                let address = listener.local_addr().map_err(listening)?;
                if json {
                    print(format!("{}\n", serde_json::json!({ "http": address })).as_bytes())?
                } else {
                    writeln!(io::stderr(), "Observation dashboard at http://{address}").map_err(listening)?
                }
                let limits = Limits { body_bytes: request_bytes, requests: in_flight, body_timeout: request_timeout.into() };
                OtlpReceiver::new(store, limits).serve(listener, stopped.map(|_| ())).await.map_err(|source| CliError::Io { action: Action::Serve, source })
            };
            Runtime::Pool { shutdown: Stop::within().into() }.block_on(serving).map_err(|source| CliError::Io { action: Action::Runtime, source })?
        }
    }
}

async fn probe(host: &Host, history: &History, request: &ProbeRequest, watch: bool, json: bool) -> Result<(), DeploymentError> {
    let checks = history.open_checks(host).await?;
    let store = history.open(host).await?;
    let probe = request.probe();
    let record = async |check| {
        let measured = availability::record(&store, &checks, check, history.retention().age).await?;
        show(&measured, json)?;
        Ok::<_, DeploymentError>(measured.check.failure.is_none())
    };
    if watch {
        let stopped = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
        let mut results = pin!(probe.checks().map_err(Failure::from)?.take_until(stopped));
        while let Some(check) = results.next().await {
            record(check).await?;
        }
        Ok(())
    } else {
        record(probe.check().await.map_err(Failure::from)?).await?.ok_or_else(|| Failure::ProbeUnavailable.into())
    }
}
