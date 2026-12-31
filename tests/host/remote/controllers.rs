use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;

use hyper::{Method, Uri};
use jiff::{SignedDuration, Timestamp, ToSpan, tz::TimeZone};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::time::{sleep, timeout};
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_deployment::FailureClass;
use zirbana_deployment::controller::{self, ControllerReport};
use zirbana_deployment::host::progress::{Phase, Progress};
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::requests::workloads::{Skip, Status};
use zirbana_deployment::state::work::Secrets;
use zirbana_deployment::state::{ClaimStore, DeploymentIdentity};
use zirbana_docker_tests::Outage;
use zirbana_faults::Fault;
use zirbana_provisioning::record::Record;
use zirbana_state::Scope;
use zirbana_state_tests::holder;

use super::lost_machines::copies;
use super::tasks::{UNTIL_FINISHED, finish, history, history_until, is_pending, outcome};
use crate::support::checkout::with;
use crate::support::deployment::{APPLY, Deployment, app, eventually, unrouted};
use crate::support::machines::Machine;
use crate::support::{Invocation, WITHIN, succeeded};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Releases {
    applied: Option<DeploymentIdentity>,
    pending: Option<DeploymentIdentity>,
}

#[derive(Debug, Deserialize)]
struct Inspection {
    holders: Vec<Value>,
    state: Releases,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn creates_container(_: &Method, uri: &Uri) -> bool { uri.path().ends_with("/containers/create") }

async fn settled<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Result<Releases, Box<dyn Error>> {
    let settling = async {
        loop {
            match shop.answer(&["state", "inspect", "production"]).await? {
                Inspection { holders, state } if holders.is_empty() => break Ok::<_, Box<dyn Error>>(state),
                Inspection { .. } => sleep(Duration::from_millis(250)).await,
            }
        }
    };
    timeout(WITHIN, settling).await.map_err(|elapsed| format!("a claim on the release stays: {elapsed}\n{}", shop.controller_journals()))?
}

async fn reported<const MACHINES: usize>(shop: &Deployment<MACHINES>, machine: &Machine, since: Timestamp) -> Result<(controller::Status, Timestamp), Box<dyn Error>> {
    let last_seen = |status: &controller::Status| match status.machines.get(machine.name())?.report {
        ControllerReport::Reported { last_seen, .. } => Some(last_seen).filter(|at| *at > since),
        _ => None,
    };
    let status = shop.controllers_until(|status| last_seen(status).is_some()).await?;
    let at = last_seen(&status).ok_or("the controller stopped reporting")?;
    Ok((status, at))
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn impatient(machine: &Machine) -> Value { with(machine.declaration(), &json!({ "connection": { "host": { "hostKey": machine.host_key }, "timeout": "3s" } })) }

fn on(machine: &str, processes: &[&str]) -> Vec<Value> { processes.iter().map(|process| json!({ "workload": process, "on": machine })).collect() }

async fn register(store: &ClaimStore, releases: &[&str], at: Timestamp) -> Result<(), Box<dyn Error>> {
    let releases = releases.iter().map(|release| release.parse::<Address>()).collect::<Result<Vec<_>, _>>()?;
    let claim = store.open(&literal!(Name, "production"), Scope::write(&releases), &holder("scheduler")).await?;
    let changed = claim
        .update(|state| {
            releases.iter().try_for_each(|release| {
                let released = state.records.get_mut(release).and_then(Record::outputs_mut).ok_or("no release of the app")?;
                let Secrets::Release(registrations) = &mut released.secrets else { return Err("no registered commands".into()) };
                registrations.values_mut().for_each(|registration| registration.registered = at);
                Ok::<_, Box<dyn Error>>(())
            })
        })
        .await;
    changed.and(claim.release().await.map_err(Into::into))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_leader_cut_off_from_its_store_for_less_than_its_lease_reports_again_and_was_never_replaced() -> Result<(), Box<dyn Error>> {
    const SILENCE: Duration = Duration::from_secs(15);
    let shop = Deployment::start("cut-off").await?.with_shared_state().await?;
    let [web] = &shop.machines;
    shop.define(&json!([]), &json!({}))?;
    shop.install_controller(web).await?;
    let elected = shop.leadership().await?;
    assert_matches!(elected.as_slice(), [_], "one controller leads");

    let silence = shop.cut_off(web).await?;
    sleep(SILENCE).await;
    silence.end().await?;
    let (status, _) = reported(&shop, web, Timestamp::now()).await?;
    assert_eq!(status.leader.as_ref().map(Name::as_ref), Some(web.name()), "{status:?}");
    assert_eq!(shop.leadership().await?, elected, "the leadership ended with a silence shorter than its lease\n{}", shop.controller_journals());
    Ok(())
}

#[tokio::test]
async fn whoever_follows_a_run_that_waits_for_a_silent_controller_hears_so_and_stays_until_the_run_ends() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("handover").await?.with_shared_state().await?;
    let [web] = &shop.machines;
    shop.define(&json!([]), &json!({}))?;
    shop.install_controller(web).await?;
    shop.define(&json!([app("web", &json!({}), &json!({ "serve": unrouted("page") }))]), &json!({}))?;
    let outage = web.interrupt(Outage::Freeze).await?;
    let run = shop.hand_off().await?;
    let mut following = shop.elsewhere(&["run", "follow", &run.id.to_string(), "production", "--progress", "json", "--json"]).spawn()?;
    let mut progress = BufReader::new(following.stderr.take().ok_or("the follower has no progress stream")?).lines();
    let hearing = async {
        while let Some(event) = progress.next_line().await? {
            if matches!(read::<Progress>(event.as_bytes())?, Progress::Takeover { id, .. } if id == run.id) {
                return Ok::<_, Box<dyn Error>>(());
            }
        }
        Err("the follower ended without a word about a controller".into())
    };
    timeout(WITHIN, hearing).await??;
    outage.end().await?;
    let report: RunReport = read(succeeded(timeout(WITHIN, following.wait_with_output()).await??)?.as_bytes())?;
    assert_matches!(report.status, RunState::Succeeded { .. }, "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_standby_finishes_the_release_of_a_frozen_leader_that_changes_nothing_once_it_wakes() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = "app:web/process:serve/replica:1";
    const MIGRATE: &str = "app:web/process:migrate";
    let shop = Deployment::on("takeover", ["edge", "web"]).await?.with_shared_state().await?;
    let [leader, standby] = &shop.machines;
    shop.define(&json!([]), &json!({}))?;
    shop.install_controller(leader).await?;
    shop.install_controller(standby).await?;

    let migration = json!({ "entry": ["sh", "-c", UNTIL_FINISHED], "run": "release" });
    let place = on("machine:web", &[MIGRATE, "app:web/process:serve"]);
    let define = |word: &str| shop.define(&json!([app("web", &json!({}), &json!({ "migrate": migration, "serve": unrouted(word) }))]), &json!({ "place": place }));
    define("submitted")?;
    let run = shop.hand_off().await?;
    define("edited")?;
    let migrating = shop.started(standby, MIGRATE, Timestamp::UNIX_EPOCH).await?;
    let outage = leader.interrupt(Outage::Freeze).await?;
    shop.expire_claims().await?;
    shop.until_led_by(standby).await?;

    let finished = Timestamp::now();
    finish(standby, &migrating).await?;
    shop.started(standby, SERVE, finished).await?;
    let report: RunReport = shop.answer(&["run", "follow", &run.id.to_string(), "production"]).await?;
    assert_matches!(&report.status, RunState::Failed { failure } if failure.class == FailureClass::Unavailable && failure.message.contains("machine:edge"), "only the frozen machine is left: {report:?}");
    let task = MIGRATE.parse::<Address>()?;
    let starts = report.events.iter().filter(|event| event.address == task).filter_map(|event| if let Phase::Started { request, resumed } = event.phase { Some((request, resumed)) } else { None });
    let starts = starts.collect::<Vec<_>>();
    assert_matches!(starts.as_slice(), [(begun, false), .., (last, true)] if starts.iter().all(|(request, _)| request == begun) && begun == last, "the standby goes on with the migration that the leader began: {report:?}");
    let copy = standby.components().await?.remove(&SERVE.parse::<Address>()?).ok_or_else(|| format!("the app does not run: {report:?}"))?;
    assert_eq!(standby.read(&copy, "/www/index.html").await?, "submitted", "what was handed off runs, whatever the checkout says by now");

    let ((status, _), changes) = standby
        .changes(async {
            let woken = Timestamp::now();
            outage.end().await?;
            let (_, first) = reported(&shop, leader, woken).await?;
            reported(&shop, leader, first).await
        })
        .await?;
    assert_eq!(status.leader.as_ref().map(Name::as_ref), Some(standby.name()), "{status:?}");
    assert_eq!(changes, Vec::<String>::new(), "the former leader went on with its release: {status:?}");
    Ok(())
}

#[tokio::test]
async fn a_repair_beside_a_machine_that_hangs_restores_the_rest_and_leaves_the_release_as_it_was() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = "app:web/process:serve";
    let shop = Deployment::on("repair", ["edge", "web"]).await?.with_shared_state().await?;
    let [edge, web] = &shop.machines;
    let everywhere = json!({ "workload": "app:spread/process:serve", "replicas": 2 });
    let place = [on("machine:web", &[SERVE, "app:split/process:serve"]), on("machine:edge", &["app:split/process:work"]), vec![everywhere]];
    let split = json!({ "serve": unrouted("split"), "work": unrouted("work") });
    let apps = json!([app("web", &json!({}), &json!({ "serve": unrouted("web") })), app("split", &json!({}), &split), app("spread", &json!({}), &json!({ "serve": unrouted("spread") }))]);
    shop.define(&apps, &json!({ "machines": shop.machines.each_ref().map(impatient), "place": place.concat() }))?;
    shop.converge().await?;
    let released = settled(&shop).await?;
    assert_matches!(released, Releases { applied: Some(_), pending: None });
    let distant = edge.components().await?;
    let spread = "app:spread".parse::<Address>()?;
    assert!(distant.keys().any(|component| spread.contains(component)), "a copy runs on the machine that hangs: {distant:?}");

    let served = SERVE.parse::<Address>()?;
    let beside = async || -> Result<BTreeMap<_, _>, Box<dyn Error>> { Ok(web.components().await?.into_iter().filter(|(component, _)| !served.contains(component)).collect()) };
    let (others, removed) = (beside().await?, web.copy(SERVE).await?);
    let next_repair = async || -> Result<Releases, Box<dyn Error>> {
        web.exec(&["systemctl", "restart", &shop.controller_unit()])?;
        eventually(async || web.copy(SERVE).await).await.map_err(|error| format!("{error}\n{}", shop.controller_journals()))?;
        settled(&shop).await
    };

    let failing = Fault::LostRequest.at(0);
    let _wire = web.intercept(&failing, creates_container)?;
    let hang = edge.interrupt(Outage::Freeze).await?;
    web.docker.remove(&removed).await?;
    shop.install_controller(web).await?;
    timeout(WITHIN, failing.reached()).await.map_err(|elapsed| format!("no repair began: {elapsed}\n{}", shop.controller_journals()))?;
    let repairs = [settled(&shop).await?, next_repair().await?];
    assert_eq!((repairs, beside().await?), ([released.clone(), released.clone()], others.clone()), "after a failed repair and the one that follows it");
    hang.end().await?;
    assert_eq!(edge.components().await?, distant, "the machine that woke up runs what it ran before");

    let work = distant.get(&"app:split/process:work/replica:1".parse::<Address>()?).ok_or("the app misses its worker")?;
    let lasting = Fault::Unreachable.at(0);
    let _other_wire = edge.intercept(&lasting, creates_container)?;
    web.exec(&["systemctl", "stop", &shop.controller_unit()])?;
    edge.docker.remove(work).await?;
    let expired = shop.engine(&[APPLY, &["--timeout", "30s"]].concat()).within(WITHIN).await?;
    let unfinished = Releases { pending: released.applied.clone(), ..released };
    assert_eq!((lasting.is_reached(), expired.status.success(), settled(&shop).await?), (true, false, unfinished.clone()), "the release is applied again and not finished: {expired:?}");
    let _hang = edge.interrupt(Outage::Freeze).await?;
    web.docker.remove(&web.copy(SERVE).await?).await?;
    assert_eq!((next_repair().await?, beside().await?), (unfinished, others), "a repair beside an unfinished release");
    Ok(())
}

#[tokio::test]
async fn a_missing_copy_starts_elsewhere_while_the_docker_of_one_machine_hangs() -> Result<(), Box<dyn Error>> {
    const POST: &str = "app:shop/process:post";
    let shop = Deployment::on("silent", ["edge", "web"]).await?.with_shared_state().await?;
    let [edge, web] = &shop.machines;
    let resources = json!({ "db": { "postgres": {} }, "letters": { "receive": { "queue": { "name": "letters", "keep": "3d" } } } });
    let apps = json!([app("shop", &resources, &json!({ "post": unrouted("post") })), app("beside", &json!({}), &json!({ "serve": unrouted("beside") }))]);
    let range = json!({ "workload": POST, "replicas": { "autoscale": { "min": 0, "max": 1, "targets": [{ "queueAge": "1s" }], "stabilization": "3s" } } });
    let place = [on("machine:web", &["instance:shop"]), on("machine:edge", &["app:beside/process:serve"]), vec![range]].concat();
    let instances = json!([{ "id": "instance:shop", "service": "postgres", "serves": ["app:shop"] }]);
    shop.define(&apps, &json!({ "networks": shop.networks(), "instances": instances, "place": place }))?;
    shop.converge().await?;
    shop.install_controller(web).await?;
    let rests = async || {
        let running = copies(&[edge, web], POST).await?;
        Ok((running == [0, 0]).ok_or_else(|| format!("{running:?} copies of the worker run without a job"))?)
    };
    eventually(rests).await?;

    let signal_docker = |signal: &str| edge.exec(&["systemctl", "kill", "--kill-whom=main", signal, "docker.service"]);
    signal_docker("--signal=STOP")?;
    web.query("shop_db", "SELECT jobs.send('letters', '1')").await?;
    let wakes = async || {
        let running = copies(&[web], POST).await?;
        Ok((running == [1]).ok_or_else(|| format!("{running:?} copies of the worker run on the machine whose Docker answers, in place of 1"))?)
    };
    let (woken, status) = (eventually(wakes).await, shop.controllers().await?);
    signal_docker("--signal=CONT")?;
    woken.map_err(|error| format!("{error}\n{status:?}\n{}", shop.controller_journals()))?;
    assert_eq!(copies(&[edge, web], POST).await?, [0, 1], "the machine whose Docker was silent got a copy too: {status:?}");
    Ok(())
}

#[tokio::test]
async fn missed_runs_happen_once_and_in_order_across_a_power_loss_while_another_machine_hangs() -> Result<(), Box<dyn Error>> {
    const EXPORT: &str = "app:web/process:export";
    const POLL: &str = "app:web/process:poll";
    const SETTLE: &str = "app:distant/process:settle";
    const MINUTES: i64 = 3 * 60;
    const RETAINED: i64 = 128;
    let shop = Deployment::on("calendar", ["edge", "web"]).await?.with_shared_state().await?;
    let [edge, web] = &shop.machines;
    let month = TimeZone::UTC.to_datetime(Timestamp::now()).date().checked_sub(1.months())?;
    let first = TimeZone::UTC.to_timestamp(month.first_of_month().at(2, 0, 0, 0))?;
    let scheduled = |script: &str, times: &str, overlap: &str| json!({ "entry": ["sh", "-c", script], "run": { "schedule": { "cron": format!("{times} {} *", month.month()), "missed": "all", "overlap": overlap } } });
    let export = scheduled("echo run >> /data/runs; wc -l < /data/runs; [ $(wc -l < /data/runs) -gt 1 ] || exec sleep infinity", "0 2 1-3", "queue");
    let export = with(export, &json!({ "mounts": { "/data": "volume:runs" } }));
    let poll = scheduled("echo polling; exec sleep infinity", "* 2-4 1", "skip");
    let apps = json!([app("web", &json!({}), &json!({ "export": export, "poll": poll })), app("distant", &json!({}), &json!({ "settle": scheduled("true", "0 2 1", "skip") }))]);
    let place = [on("machine:web", &[EXPORT, POLL]), on("machine:edge", &[SETTLE])].concat();
    shop.define(&apps, &json!({ "machines": shop.machines.each_ref().map(impatient), "volumes": [{ "id": "volume:runs" }], "place": place }))?;
    shop.converge().await?;
    register(&shop.store, &["app:web/release", "app:distant/release"], first - SignedDuration::from_mins(1)).await?;

    let hang = edge.interrupt(Outage::Freeze).await?;
    shop.install_controller(web).await?;
    shop.started(web, EXPORT, Timestamp::UNIX_EPOCH).await?;
    let minute = |index: i64| Some(first + SignedDuration::from_mins(index));
    history_until(&shop, POLL, |runs| runs.first().is_some_and(|run| run.due == minute(MINUTES - 1))).await?;
    let outage = web.interrupt(Outage::PowerLoss).await?;
    shop.expire_claims().await?;
    outage.end().await?;

    let ended = async |workload| history_until(&shop, workload, |runs| !runs.is_empty() && !runs.iter().any(is_pending)).await;
    let exports = ended(EXPORT).await?;
    let outcomes = exports.iter().rev().map(|run| Ok((run.due, outcome(run)?))).collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let days = [0, 1, 2].map(|day| minute(day * 24 * 60));
    assert_matches!(outcomes.as_slice(), [(one, (1.., false, "1")), (two, (0, false, "2")), (three, (0, false, "3"))] if [*one, *two, *three] == days, "{exports:?}");

    let polls = ended(POLL).await?;
    let (long, skipped) = polls.split_last().ok_or("no run is recorded")?;
    assert_matches!((long.due, outcome(long)?), (due, (1.., false, "polling")) if due == minute(0), "the run that lasted keeps its outcome behind those it displaced: {long:?}");
    let overlaps = skipped.iter().map(|run| (run.due, matches!(run.status, Status::Skipped { reason: Skip::Overlap }))).collect::<Vec<_>>();
    assert_eq!(overlaps, (MINUTES - RETAINED..MINUTES).rev().map(|index| (minute(index), true)).collect::<Vec<_>>());

    let waiting = history(&shop, SETTLE).await?;
    assert!(waiting.iter().all(is_pending), "nothing ran on the machine that hangs: {waiting:?}");
    hang.end().await?;
    let late = ended(SETTLE).await?;
    assert_matches!(late.as_slice(), [run] if run.due == minute(0) && outcome(run)? == (0, false, ""), "{late:?}");
    Ok(())
}
