use core::assert_matches;
use core::net::SocketAddr;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::BTreeSet;
use std::sync::Arc;

use axum::routing::{get, post};
use axum::{Json, Router};
use http::StatusCode;
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::sync::{mpsc::unbounded_channel, watch};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::names::Name;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Heartbeat, ProcessRun, alert_receiver, alert_webhook, app, collection, daemon, image, monitoring, objective, observation_store, probe};
use zirbana_deployment::controller::{ControllerReport, Status};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::observation::alerts::AlertListReport;
use zirbana_docker_tests::Outage;
use zirbana_faults::wire::served;
use zirbana_monitoring::alerts::Notification;
use zirbana_telemetry::signals::text;
use zirbana_telemetry::storage::{Page, StoredBatch, StoredSeries};

use super::tasks::gated;
use crate::support::deployment::Deployment;
use crate::support::fixtures::{eventually, settles};
use crate::support::{BUSYBOX, Invocation, WITHIN};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
struct Traffic {
    probes: u64,
    pings: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn telemetry(shop: &Deployment, operation: &str, arguments: &[&str]) -> Outcome<String> {
    let [web] = &shop.machines;
    let (engine, histories) = (EngineHome::System.path(Location::CurrentEngine), EngineHome::System.path(Location::Store));
    let history = histories.join(shop.project.to_string()).join("observations.sqlite3");
    let command = [engine.to_str().ok_or("the path of the engine is no text")?, "telemetry", operation, "--history", history.to_str().ok_or("the path of the history is no text")?, "--json"];
    Ok(web.exec(&[command.as_slice(), arguments].concat())?)
}

pub(super) fn query<T: DeserializeOwned>(shop: &Deployment, arguments: &[&str]) -> Outcome<Vec<T>> { Ok(read::<Page<T>>(telemetry(shop, "query", arguments)?.as_bytes())?.records) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn the_heartbeat_ends_when_no_controller_works_and_goes_on_while_one_deploys_beside_a_daemon_whose_log_lines_keep_their_fields() -> Outcome {
    const INSTALL: &[&str] = &["controller", "install", "production", "machine:web"];
    const REMOVE: &[&str] = &["controller", "remove", "production", "machine:web"];
    const MIGRATE: &str = "app:web/process:migrate";
    let shop = Deployment::start("heartbeat").await?.with_shared_state().await?;
    let [web] = &shop.machines;
    let (pings, traffic) = watch::channel(Traffic::default());
    let probes = pings.clone();
    let endpoint = get(async move || probes.send_modify(|seen| seen.probes += 1)).post(async move || pings.send_modify(|seen| seen.pings += 1));
    let (url, _server) = served(Router::new().route("/", endpoint)).await?;
    let published = web.publish(url.trim_start_matches("http://").parse::<SocketAddr>()?).await?;
    let url = format!("http://{}", published.address);
    let next = async |phase: &str, counter: fn(&Traffic) -> u64, count: u64| -> Outcome<Traffic> {
        let mut observed = traffic.clone();
        let start = *observed.borrow();
        let reached = timeout(WITHIN, observed.wait_for(|seen| counter(seen) >= counter(&start) + count)).await.map(|seen| seen.map(|seen| *seen));
        Ok(reached.map_err(|elapsed| format!("{phase}: {elapsed}, {start:?} to {:?}\n{}", *traffic.borrow(), shop.journals("*")))??)
    };

    let trace = Uuid::new_v4();
    let line = json!({ "level": "warn", "msg": "retrying the charge", "trace_id": trace.simple().to_string(), "err": { "type": "TimeoutError" } });
    let billing = daemon("billing", ["sh", "-c", &format!("echo '{line}'; echo waiting for work; exec sleep infinity")]);
    let uptime = objective("uptime", probe(&url, "3s"), 0.999, "1m");
    let production = shop.production().daemons(billing).collection(collection().every("3s")).objectives(uptime).monitoring(monitoring().heartbeat(Heartbeat::new(&url, "200ms")));
    shop.deploy(&shop.backend().environments(&production)).await?;
    next("a heartbeat without controllers", |seen| seen.pings, 1).await?;
    let recorded = |words: &str| {
        let stored = query::<StoredBatch>(&shop, &["batches", "--signal", "logs", "--service", "billing", "--contains", words]).unwrap_or_default();
        let (_, log) = stored.iter().flat_map(|stored| stored.batch.log_records()).next()?;
        Some((log.severity_number, log.trace_id.clone(), text(&log.attributes, "exception.type").map(str::to_owned)))
    };
    let expected = [Some((13, trace.as_bytes().to_vec(), Some("TimeoutError".to_owned()))), Some((9, Vec::new(), None))];
    settles(async || Ok(["retrying the charge", "waiting for work"].map(recorded)), expected, "level, trace and exception of a line in JSON and of one that takes the priority of the journal").await?;

    shop.engine(INSTALL).refused(ExitCode::Unavailable).await?;
    let enrolled = shop.controllers().await?;
    assert_matches!(enrolled.machines.get(web.name()).map(|status| &status.report), Some(ControllerReport::Enrolled), "{enrolled:?}");
    let silent = next("the first whole interval with a controller that never announced itself", |seen| seen.probes, 2).await?;
    let accepts_logins = |signal: &str| web.exec(&["systemctl", "kill", "--kill-whom=main", signal, "ssh.service"]);
    accepts_logins("--signal=STOP")?;
    let removing = shop.engine(REMOVE).arg("--json").start()?;
    shop.controllers_until(|status| status.machines.is_empty()).await?;
    assert_ne!(shop.unlock().await?, Vec::<String>::new(), "the removal holds no claim while SSH hangs");
    accepts_logins("--signal=CONT")?;
    let (exit, withdrawn) = removing.answered::<Status>().await?;
    assert_eq!((exit, withdrawn.machines.len()), (ExitCode::TempFail, 0), "a removal that lost its claim while SSH hung: {withdrawn:?}");
    let still = next("two more intervals", |seen| seen.probes, 2).await?;
    assert_eq!(still.pings, silent.pings, "the monitor reported a healthy environment without a leader");
    shop.answer::<Status>(REMOVE).await?;
    next("a heartbeat after the removal was repeated", |seen| seen.pings, 1).await?;

    shop.install_controller(web).await?;
    let migrating = app("web", image(BUSYBOX)).processes("migrate", gated().run(ProcessRun::release()));
    shop.declare(&shop.backend().apps(migrating).environments(production))?;
    let run = shop.hand_off().await?;
    shop.started(web, MIGRATE, Timestamp::UNIX_EPOCH).await?;
    let restarted = Timestamp::now().to_string();
    web.exec(&["systemctl", "restart", &shop.controller_unit()])?;
    let reports = async || query::<StoredSeries>(&shop, &["series", "--metric", "monitoring.success", "--since", &restarted]);
    let is_leader = |series: &StoredSeries| series.attributes.get("monitoring.worker").and_then(Value::as_str).is_some_and(|worker| worker.starts_with("controller:"));
    shop.until(WITHIN, reports, |reports| reports.iter().any(is_leader)).await?;
    next("a heartbeat while a new leader waits for a long release", |seen| seen.pings, 1).await?;
    web.copy(MIGRATE).await.map_err(|error| format!("{run} no longer runs its migration: {error}"))?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_second_store_tells_of_the_loss_of_the_first_and_keeps_history_commands_and_heartbeat() -> Outcome {
    const SILENT: &str = "machine-silent";
    let shop = Deployment::on("watched", ["east", "west"]).await?;
    let [east, west] = &shop.machines;
    let (sender, mut told) = unbounded_channel();
    let (pings, mut heard) = watch::channel(0_u64);
    let has_failed = Arc::new(AtomicBool::new(false));
    let alerts = post(async move |Json(notification): Json<Notification>| {
        let is_refused = notification.alert.rule == SILENT && !has_failed.swap(true, Ordering::Relaxed);
        drop(sender.send((is_refused, notification)));
        if is_refused { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::OK }
    });
    let (url, _server) = served(Router::new().route("/alerts", alerts).route("/ping", post(async move || pings.send_modify(|count| *count += 1)))).await?;
    let listener = url.trim_start_matches("http://").parse::<SocketAddr>()?;
    let published = west.publish(listener).await?;
    let reached = format!("http://{}", published.address);
    let stores = [east, west].map(|machine| {
        let listen = SocketAddr::from((machine.address(), 4318)).to_string();
        observation_store(machine, listen.as_str(), format!("http://{listen}"))
    });
    let watched = monitoring().heartbeat(Heartbeat::new(format!("{reached}/ping"), "1s"));
    let receiver = alert_receiver("ops", alert_webhook(format!("{reached}/alerts")));
    shop.deploy(&shop.backend().environments(shop.production().collection(collection().every("2s").stores(stores)).receivers(receiver).monitoring(watched))).await?;
    let hosts = async || -> Outcome<BTreeSet<String>> {
        let (_, page) = shop.engine(&["telemetry", "query", "series", "--shared", "production", "--metric", "collection.success"]).answered::<Page<StoredSeries>>().await?;
        Ok(page.records.iter().filter_map(|series| Some(series.resource.get("host.name")?.as_str()?.to_owned())).collect())
    };
    let both = BTreeSet::from(["east", "west"].map(str::to_owned));
    eventually(async || Some(hosts().await?).filter(|hosts| *hosts == both).ok_or_else(|| "not every machine is in the history".into())).await?;

    let outage = east.interrupt(Outage::PowerLoss).await?;
    let mut next = async |phase: &str| -> Outcome<(bool, bool, [Uuid; 2])> {
        let of_east = async {
            loop {
                let (is_refused, Notification { alert, firing, delivery, occurrence, .. }) = told.recv().await.ok_or("the receiver ended")?;
                if alert.rule == SILENT && alert.subject.get("host.name").is_some_and(|host| host == "east") {
                    break Ok::<_, &str>((firing, is_refused, [occurrence, delivery]));
                }
            }
        };
        Ok(timeout(WITHIN, of_east).await.map_err(|elapsed| format!("{phase}: {elapsed}\n{}", shop.journals("")))??)
    };
    let (refused, accepted) = (next("the loss of the first store").await?, next("the same alert after a refusal").await?);
    let (_, _, alert @ [occurrence, _]) = refused;
    assert_eq!([refused, accepted], [(true, true, alert), (true, false, alert)], "a receiver that fails once gets the same delivery again");
    let earlier = *heard.borrow_and_update();
    timeout(WITHIN, heard.wait_for(|count| *count > earlier)).await.map_err(|elapsed| format!("a heartbeat of the second store: {elapsed}\n{}", shop.journals("")))??;
    assert_eq!(hosts().await?, both, "the second store has the history of both");
    let open = async || -> Outcome<Vec<(Name, String)>> {
        let AlertListReport { machines } = shop.answer(&["alert", "list", "production", "--active"]).await?;
        Ok(machines.into_iter().flat_map(|(monitor, history)| history.alerts.into_iter().map(move |open| (monitor.clone(), open.alert.rule))).collect())
    };
    assert_eq!(open().await?, [(literal!(Name, "west"), SILENT.to_owned())]);

    outage.end().await?;
    let _again = eventually(async || Ok(east.connect().await?.listen(published.address.into()).await?.forward(listener.into()))).await?;
    let returned = async || {
        let open = open().await?;
        open.is_empty().ok_or_else(|| format!("open after the first store is back: {open:?}").into())
    };
    eventually(returned).await?;
    let (is_firing, _, [recovered, _]) = next("the return of the first store").await?;
    assert_eq!((is_firing, recovered), (false, occurrence), "the receiver hears that the same alert has ended, and nothing of it twice");
    Ok(())
}
