use core::assert_matches;
use core::error::Error;
use core::net::SocketAddr;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use axum::routing::{get, post};
use axum::{Json, Router};
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::sync::{mpsc::unbounded_channel, watch};
use tokio::time::{error::Elapsed, sleep, timeout};
use uuid::Uuid;
use zirbana::reference::Address;
use zirbana_deployment::controller::{MachineStatus, Status};
use zirbana_deployment::host::paths::{EngineHome, Location, RESOURCE_PREFIX};
use zirbana_docker_tests::Outage;
use zirbana_faults::wire::served;
use zirbana_telemetry::signals::text;
use zirbana_telemetry::storage::{Page, StoredBatch, StoredSeries};

use super::tasks::UNTIL_FINISHED;
use crate::support::deployment::{Deployment, WITHIN, app, eventually};
use crate::support::variant;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
struct Traffic {
    probes: u64,
    pings: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn telemetry(shop: &Deployment, operation: &str, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
    let [web] = &shop.machines;
    let (engine, histories) = (EngineHome::System.path(Location::CurrentEngine), EngineHome::System.path(Location::Store));
    let history = histories.join(shop.project.to_string()).join("observations.sqlite3");
    let command = [engine.to_str().ok_or("the path of the engine is no text")?, "telemetry", operation, "--history", history.to_str().ok_or("the path of the history is no text")?, "--json"];
    Ok(web.exec(&[command.as_slice(), arguments].concat())?)
}

pub(super) fn query<T: DeserializeOwned>(shop: &Deployment, arguments: &[&str]) -> Result<Vec<T>, Box<dyn Error>> { Ok(variant::<Page<T>>(telemetry(shop, "query", arguments)?.as_bytes())?.records) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn the_heartbeat_ends_when_no_controller_works_and_goes_on_while_one_deploys() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("heartbeat").await?.with_shared_state().await?;
    let [web] = &shop.machines;
    let (pings, traffic) = watch::channel(Traffic::default());
    let probes = pings.clone();
    let endpoint = get(async move || probes.send_modify(|seen| seen.probes += 1)).post(async move || pings.send_modify(|seen| seen.pings += 1));
    let (url, _server) = served(Router::new().route("/", endpoint)).await?;
    let published = web.publish(url.trim_start_matches("http://").parse::<SocketAddr>()?).await?;
    let url = format!("http://{}", published.address());
    let environment = json!({
        "collection": { "every": "3s" },
        "objectives": [{ "name": "uptime", "of": { "probe": { "endpoint": url, "every": "3s" } }, "target": 0.999, "window": "1m" }],
        "monitoring": { "heartbeat": { "endpoint": url, "every": "200ms" } }
    });
    let next = async |phase: &str, counter: fn(&Traffic) -> u64, count: u64| -> Result<Traffic, Box<dyn Error>> {
        let mut observed = traffic.clone();
        let start = *observed.borrow();
        let reached = timeout(WITHIN, observed.wait_for(|seen| counter(seen) >= counter(&start) + count)).await.map(|seen| seen.map(|seen| *seen));
        Ok(reached.map_err(|elapsed| {
            let journal = web.exec(&["journalctl", "--no-pager", "--lines=60", "--unit", &format!("{RESOURCE_PREFIX}*")]).unwrap_or_else(|error| error.to_string());
            format!("{phase}: {elapsed}, {start:?} to {:?}\n{journal}", *traffic.borrow())
        })??)
    };
    shop.define(&json!([]), &environment)?;
    shop.converge().await?;
    next("a heartbeat without controllers", |seen| seen.pings, 1).await?;

    let install = ["controller", "install", "production", "machine:web"];
    let remove = ["controller", "remove", "production", "machine:web"];
    let unannounced = timeout(WITHIN, shop.engine(&install).output()).await??;
    assert_eq!(ExitCode::try_from(unannounced.status), Ok(ExitCode::Unavailable), "the installation of a controller that lacks its credentials: {unannounced:?}");
    let enrolled = shop.controllers().await?;
    assert_matches!(enrolled.machines.get(web.name()), Some(MachineStatus::Enrolled { .. }), "{enrolled:?}");
    let silent = next("the first whole interval with a controller that never announced itself", |seen| seen.probes, 2).await?;
    let accepts_logins = |signal: &str| web.exec(&["systemctl", "kill", "--kill-whom=main", signal, "ssh.service"]);
    accepts_logins("--signal=STOP")?;
    let removing = shop.engine(&remove).arg("--json").spawn()?;
    shop.controllers_until(|status| status.machines.is_empty()).await?;
    let unlocked: Value = shop.answer(&["state", "unlock", "production"]).await?;
    assert_matches!(unlocked.pointer("/removed").and_then(Value::as_array).map(Vec::as_slice), Some([_, ..]), "the removal holds no claim while SSH hangs: {unlocked}");
    accepts_logins("--signal=CONT")?;
    let displaced = timeout(WITHIN, removing.wait_with_output()).await??;
    assert_eq!(ExitCode::try_from(displaced.status), Ok(ExitCode::TempFail), "a removal that lost its claim while SSH hung: {displaced:?}");
    let withdrawn: Status = zirbana::decoding::read(&displaced.stdout)?;
    assert!(withdrawn.machines.is_empty(), "{withdrawn:?}");
    let still = next("two more intervals", |seen| seen.probes, 2).await?;
    assert_eq!(still.pings, silent.pings, "the monitor reported a healthy environment without a leader");
    shop.answer::<Status>(&remove).await?;
    next("a heartbeat after the removal was repeated", |seen| seen.pings, 1).await?;

    shop.install_controller(web).await?;
    let migration = json!({ "migrate": { "entry": ["sh", "-c", UNTIL_FINISHED], "run": "release" } });
    shop.define(&json!([app("web", &json!({}), &migration)]), &environment)?;
    let run = shop.hand_off().await?;
    shop.started(web, "app:web/process:migrate", Timestamp::UNIX_EPOCH).await?;
    let restarted = Timestamp::now().to_string();
    web.exec(&["systemctl", "restart", &shop.controller_unit()])?;
    let is_leader = |series: &StoredSeries| series.attributes.get("monitoring.worker").and_then(Value::as_str).is_some_and(|worker| worker.starts_with("controller:"));
    let reported = async {
        while !query::<StoredSeries>(&shop, &["series", "--metric", "monitoring.success", "--since", &restarted])?.iter().any(is_leader) {
            sleep(Duration::from_millis(500)).await;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    let heard = timeout(WITHIN, reported).await;
    if let Err(elapsed) = &heard {
        let (status, told) = (shop.controllers().await, telemetry(&shop, "query", &["series", "--metric", "monitoring.success"]));
        return Err(format!("no leader reported since {restarted} during {run}: {elapsed}\n{status:?}\n{told:?}\n{}", shop.journals("*")).into());
    }
    heard??;
    next("a heartbeat while a new leader waits for a long release", |seen| seen.pings, 1).await?;
    assert!(web.components().await?.contains_key(&"app:web/process:migrate".parse::<Address>()?), "{run} still runs its migration");
    Ok(())
}

#[tokio::test]
async fn a_daemon_that_prints_json_keeps_its_level_trace_and_exception_in_the_history() -> Result<(), Box<dyn Error>> {
    let (shop, trace) = (Deployment::start("daemon-logs").await?, Uuid::new_v4());
    let line = json!({ "level": "warn", "msg": "retrying the charge", "trace_id": trace.simple().to_string(), "err": { "type": "TimeoutError" } });
    let command = ["sh", "-c", &format!("echo '{line}'; echo waiting for work; exec sleep infinity")];
    shop.define(&json!([]), &json!({ "collection": {}, "daemons": [{ "id": "daemon:billing", "command": command }] }))?;
    shop.converge().await?;
    let recorded = async |words: &str| loop {
        let stored = query::<StoredBatch>(&shop, &["batches", "--signal", "logs", "--service", "billing", "--contains", words]).unwrap_or_default();
        if let Some((_, log)) = stored.iter().flat_map(|stored| stored.batch.log_records()).next() {
            break (log.severity_number, log.trace_id.clone(), text(&log.attributes, "exception.type").map(str::to_owned));
        }
        sleep(Duration::from_millis(250)).await;
    };
    let printed = timeout(WITHIN, async { [recorded("retrying the charge").await, recorded("waiting for work").await] }).await?;
    assert_eq!(printed, [(13, trace.as_bytes().to_vec(), Some("TimeoutError".to_owned())), (9, Vec::new(), None)], "a line without a level takes the priority of the journal");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_second_store_tells_of_the_loss_of_the_first_and_keeps_history_commands_and_heartbeat() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::on("watched", ["east", "west"]).await?;
    let [east, west] = &shop.machines;
    let (sender, mut told) = unbounded_channel();
    let (pings, mut heard) = watch::channel(0_u64);
    let has_failed = Arc::new(AtomicBool::new(false));
    let alerts = post(async move |Json(notification): Json<Value>| {
        let is_refused = notification.pointer("/alert/rule") == Some(&json!("machine-silent")) && !has_failed.swap(true, Ordering::Relaxed);
        drop(sender.send((is_refused, notification)));
        if is_refused { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::OK }
    });
    let (url, _server) = served(Router::new().route("/alerts", alerts).route("/ping", post(async move || pings.send_modify(|count| *count += 1)))).await?;
    let listener = url.trim_start_matches("http://").parse::<SocketAddr>()?;
    let published = west.publish(listener).await?;
    let reached = format!("http://{}", published.address());
    let stores = [east, west].map(|machine| {
        let listen = SocketAddr::from((machine.address(), 4318));
        json!({ "on": format!("machine:{}", machine.name()), "listen": listen, "endpoint": format!("http://{listen}") })
    });
    let environment = json!({
        "collection": { "every": "2s", "stores": stores },
        "receivers": [{ "name": "ops", "transport": { "alertWebhook": { "endpoint": format!("{reached}/alerts") } } }],
        "monitoring": { "heartbeat": { "endpoint": format!("{reached}/ping"), "every": "1s" } }
    });
    shop.define(&json!([]), &environment)?;
    shop.converge().await?;
    let late = |phase: &str, elapsed: Elapsed| format!("{phase}: {elapsed}\n{}", shop.journals(""));
    let hosts = async || -> Result<BTreeSet<String>, Box<dyn Error>> {
        let mut asking = shop.engine(&["telemetry", "query", "series", "--shared", "production", "--metric", "collection.success", "--json"]);
        let page: Page<StoredSeries> = variant(&timeout(WITHIN, asking.output()).await.map_err(|elapsed| late("the shared history", elapsed))??.stdout)?;
        Ok(page.records.iter().filter_map(|series| Some(series.resource.get("host.name")?.as_str()?.to_owned())).collect())
    };
    let both = BTreeSet::from(["east", "west"].map(str::to_owned));
    let collected = async || Some(hosts().await?).filter(|hosts| *hosts == both).ok_or_else(|| "not every machine is in the history".into());
    eventually(collected).await?;

    let outage = east.interrupt(Outage::PowerLoss).await?;
    let mut next = async |phase: &str| -> Result<Value, Box<dyn Error>> {
        let is_east = |alert: &Value| alert.pointer("/alert/rule") == Some(&json!("machine-silent")) && alert.pointer("/alert/subject/host.name") == Some(&json!("east"));
        let of_east = async {
            loop {
                match told.recv().await.ok_or("the receiver ended")? {
                    (is_refused, alert) if is_east(&alert) => break Ok::<_, &str>((is_refused, alert)),
                    _ => (),
                }
            }
        };
        let (is_refused, alert) = timeout(WITHIN, of_east).await.map_err(|elapsed| late(phase, elapsed))??;
        Ok(json!([alert.get("firing"), is_refused, alert.get("delivery"), alert.get("occurrence")]))
    };
    let (refused, accepted) = (next("the loss of the first store").await?, next("the same alert after a refusal").await?);
    let (delivery, occurrence) = (&refused[2], &refused[3]);
    assert_eq!([&refused, &accepted], [&json!([true, true, delivery, occurrence]), &json!([true, false, delivery, occurrence])], "a receiver that fails once gets the same delivery again");
    let earlier = *heard.borrow_and_update();
    timeout(WITHIN, heard.wait_for(|count| *count > earlier)).await.map_err(|elapsed| late("a heartbeat of the second store", elapsed))??;
    assert_eq!(hosts().await?, both, "the second store has the history of both");
    let open = async || -> Result<Vec<(String, Value)>, Box<dyn Error>> {
        let listed: Value = shop.answer(&["alert", "list", "production", "--active"]).await?;
        let monitors = Vec::<(String, Value)>::deserialize(&listed["machines"])?;
        Ok(monitors
            .into_iter()
            .flat_map(|(monitor, history)| history["alerts"].as_array().cloned().unwrap_or_default().into_iter().map(move |alert| (monitor.clone(), alert["alert"]["rule"].clone())))
            .collect())
    };
    assert_eq!(open().await?, [("west".to_owned(), json!("machine-silent"))]);

    outage.end().await?;
    let _again = eventually(async || Ok(east.connect().await?.listen(published.address().clone()).await?.forward(listener.into()))).await?;
    let returned = async || {
        let open = open().await?;
        open.is_empty().ok_or_else(|| format!("open after the first store is back: {open:?}").into())
    };
    eventually(returned).await?;
    let recovered = next("the return of the first store").await?;
    assert_eq!((&recovered[0], &recovered[3]), (&json!(false), occurrence), "the receiver hears that the same alert has ended, and nothing of it twice: {recovered}");
    Ok(())
}
