use core::assert_matches;
use core::error::Error;
use core::future::ready;
use core::iter;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use bollard::models::ExecConfig;
use bollard::query_parameters::{EventsOptions, LogsOptions};
use futures::{Stream, StreamExt, TryStreamExt};
use hyper::{Method, Uri};
use jiff::Timestamp;
use rustix::process::Signal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Connection;
use sysexits::ExitCode;
use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana::reference::Address;
use zirbana_deployment::host::ownership::Component;
use zirbana_deployment::inspection::Settlement;
use zirbana_deployment::requests::workloads::{Status, WorkloadHistory, WorkloadReceipt, WorkloadRun};
use zirbana_deployment::rotation::Rotated;
use zirbana_deployment::state::work::Disclosed;
use zirbana_deployment::state::work::rotation::Phase;
use zirbana_faults::{Failpoint, Fault, Pause};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::record::Record;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, WITHIN, answering, app, internet};
use crate::support::machines::{Machine, creates_a_component, starts_a_container};
use crate::support::{Report, interrupt_worker, succeeded, variant};

// --- [VALUES] --------------------------------------------------------------------------

const EXPORT: &str = "app:web/process:export";

pub(super) const UNTIL_FINISHED: &str = "mkfifo /gate && read _ < /gate";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Inspection {
    state: Recorded,
}

#[derive(Deserialize)]
struct Recorded {
    records: BTreeMap<Address, Record<Disclosed>>,
}

#[derive(Deserialize)]
struct Decided {
    settlement: Settlement,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn calls_container(uri: &Uri, operation: &str) -> bool { matches!(uri.path().rsplitn(4, '/').collect::<Vec<_>>().as_slice(), [last, _, "containers", _] if *last == operation) }

pub(super) async fn finish(machine: &Machine, container: &str) -> Result<(), Box<dyn Error>> {
    const OPEN: &str = "until test -p /gate; do sleep 0.05; done; (sleep 0.2; echo > /gate) >/dev/null 2>&1 &";
    let command = ["sh", "-c", OPEN].map(str::to_owned);
    Ok(machine.docker.output(container, ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await.map(drop)?)
}

async fn printed(machine: &Machine, container: &str) -> Result<String, Box<dyn Error>> {
    let logs = machine.docker.api().logs(container, Some(LogsOptions { stdout: true, follow: true, ..LogsOptions::default() }));
    let line = timeout(WITHIN, pin!(logs).try_next()).await.map_err(|elapsed| format!("{container} printed nothing: {elapsed}"))??.ok_or("the command ended without a line")?;
    Ok(core::str::from_utf8(line.as_ref())?.trim_end().to_owned())
}

fn events(machine: &Machine, action: &str, since: Timestamp, until: Option<Timestamp>) -> impl Stream<Item = Result<String, bollard::errors::Error>> {
    let filters = HashMap::from([("type", "container"), ("event", action)].map(|(name, value)| (name.to_owned(), vec![value.to_owned()])));
    let time = |at: Timestamp| format!("{}.{:09}", at.as_second(), at.subsec_nanosecond());
    let received = machine.docker.api().events(Some(EventsOptions { since: Some(time(since)), until: until.map(time), filters: Some(filters) }));
    received.try_filter_map(|event| ready(Ok(event.actor.and_then(|actor| Component::read(actor.attributes.as_ref())).map(|component| component.to_string()))))
}

async fn started_since(machine: &Machine, since: Timestamp) -> Result<Vec<String>, Box<dyn Error>> {
    let mut components = events(machine, "start", since, Some(Timestamp::now())).try_collect::<Vec<_>>().await?;
    components.sort_unstable();
    Ok(components)
}

async fn last_run(shop: &Deployment, task: &str) -> Result<Value, Box<dyn Error>> {
    let mut command = shop.engine(&["repeat", task, "production", "--json"]);
    variant(succeeded(timeout(WITHIN, command.envs(internet()).output()).await??)?.as_bytes())
}

// --- [RUNS]

pub(super) const fn is_pending(run: &WorkloadRun) -> bool { !matches!(run.status, Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. }) }

pub(super) fn outcome(run: &WorkloadRun) -> Result<(u32, bool, &str), String> {
    match &run.status {
        Status::Exited { code: Some(code), timed_out, output: Some(output), .. } => Ok((*code, *timed_out, output.trim_end())),
        _ => Err(format!("no outcome of {run:?}")),
    }
}

pub(super) async fn history<const MACHINES: usize>(shop: &Deployment<MACHINES>, workload: &str) -> Result<Vec<WorkloadRun>, Box<dyn Error>> {
    let WorkloadHistory { runs, .. } = shop.answer(&["workload", "runs", workload, "production", "--limit", "200"]).await?;
    Ok(runs)
}

pub(super) async fn history_until<const MACHINES: usize>(shop: &Deployment<MACHINES>, workload: &str, is_reached: impl Fn(&[WorkloadRun]) -> bool) -> Result<Vec<WorkloadRun>, Box<dyn Error>> {
    let mut last = Vec::new();
    let reaching = async {
        loop {
            let runs = history(shop, workload).await?;
            if is_reached(&runs) {
                break Ok::<_, Box<dyn Error>>(runs);
            }
            last = runs;
            sleep(Duration::from_millis(500)).await;
        }
    };
    let reached = timeout(WITHIN, reaching).await;
    reached.unwrap_or_else(|elapsed| Err(format!("runs of {workload}: {elapsed}, {last:?}\n{}", shop.controller_journals()).into()))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REQUESTED_COMMANDS]

#[tokio::test]
async fn a_requested_command_runs_once_and_keeps_its_outcome_when_its_caller_and_its_container_are_gone() -> Result<(), Box<dyn Error>> {
    const SETTLE: &str = "app:web/process:settle";
    let shop = Deployment::start("requested").await?;
    let [web] = &shop.machines;
    let export = json!({ "entry": ["sh", "-c", format!("cat /proc/sys/kernel/random/uuid; {UNTIL_FINISHED}; exit 37")], "run": "manual" });
    let schedule = json!({ "schedule": { "cron": "0 2 * * * [Europe/Vienna]" } });
    let settle = json!({ "entry": ["sh", "-c", "cat /proc/sys/kernel/random/uuid; exec sleep infinity"], "run": schedule, "timeout": "5s" });
    shop.define(&json!([app("web", &json!({}), &json!({ "export": export, "settle": settle }))]), &json!({}))?;
    shop.converge().await?;

    let [exporting, settling] = [EXPORT, SETTLE].map(|workload| (workload, Uuid::new_v4().to_string()));
    let abandoned = async |(workload, id): &(&str, String)| -> Result<(String, String), Box<dyn Error>> {
        let mut caller = shop.engine(&["workload", "run", workload, "production", "--id", id]).spawn()?;
        let container = tokio::select! {
            ended = caller.wait() => return Err(format!("the caller of {workload} ended before its command started: {}", ended?).into()),
            started = shop.started(web, workload, Timestamp::UNIX_EPOCH) => started?,
        };
        let receipt = printed(web, &container).await?;
        caller.kill().await?;
        Ok((container, receipt))
    };
    let (exported, settled) = tokio::join!(abandoned(&exporting), abandoned(&settling));
    let ((export, exported), (settle, settled)) = (exported?, settled?);
    finish(web, &export).await?;
    let ended = async |container: &str| timeout(WITHIN, web.docker.wait_exit(container, None)).await.map_err(|elapsed| format!("{container} goes on: {elapsed}"));
    let (exit, killed) = (ended(&export).await??, ended(&settle).await??);
    for container in [&export, &settle] {
        web.docker.remove(container).await?;
    }

    let expected = [(37, false, exported.as_str()), (killed.status, true, settled.as_str())];
    assert_eq!(exit.status, 37);
    for ((workload, id), expected) in [&exporting, &settling].into_iter().zip(expected) {
        let runs = history_until(&shop, workload, |runs| !runs.is_empty() && !runs.iter().any(is_pending)).await?;
        assert_matches!(runs.as_slice(), [run] if run.id.to_string() == *id && run.due.is_none() && outcome(run)? == expected, "{runs:?}");
        let since = Timestamp::now();
        let WorkloadReceipt { run, .. } = shop.answer(&["workload", "run", workload, "production", "--id", id]).await?;
        assert_eq!((outcome(&run)?, started_since(web, since).await?), (expected, Vec::new()), "the same request again: {run:?}");
    }
    Ok(())
}

#[tokio::test]
async fn an_app_is_deployed_while_its_command_runs() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("running").await?;
    let [web] = &shop.machines;
    let export = json!({ "entry": ["sh", "-c", UNTIL_FINISHED], "run": "manual" });
    let define = |processes: &Value| shop.define(&json!([app("web", &json!({}), processes)]), &json!({}));
    define(&json!({ "export": export }))?;
    shop.converge().await?;
    let mut caller = shop.engine(&["workload", "run", EXPORT, "production"]).spawn()?;
    let command = shop.started(web, EXPORT, Timestamp::UNIX_EPOCH).await?;

    define(&json!({ "export": export, "serve": answering("web") }))?;
    shop.converge().await?;
    finish(web, &command).await?;
    timeout(WITHIN, caller.wait()).await??;
    let runs = history(&shop, EXPORT).await?;
    let outcomes = runs.iter().map(outcome).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(outcomes, [(0, false, "")], "the command goes on through the release and ends by itself");
    Ok(())
}

#[tokio::test]
async fn a_removal_waits_for_a_command_that_docker_has_yet_to_start_and_stops_it() -> Result<(), Box<dyn Error>> {
    const LOOKS: u32 = 3;
    let shop = Deployment::start("starting").await?;
    let [web] = &shop.machines;
    let export = json!({ "entry": ["sleep", "infinity"], "run": "manual", "keep": { "stop": { "signal": "KILL" } } });
    shop.define(&json!([app("web", &json!({}), &json!({ "export": export }))]), &json!({}))?;
    shop.converge().await?;
    let (starting, looks) = (Pause::before(0), Arc::new(Semaphore::new(0)));
    let inspections = Arc::clone(&looks);
    let _wire = web.intercept(&starting.point, move |method, uri| {
        inspections.add_permits(usize::from(*method == Method::GET && calls_container(uri, "json")));
        starts_a_container(method, uri)
    })?;
    let mut caller = shop.engine(&["workload", "run", EXPORT, "production"]).spawn()?;
    let starting = timeout(WITHIN, starting.during(caller.wait())).await??;
    caller.kill().await?;
    looks.forget_permits(Semaphore::MAX_PERMITS);

    let mut removal = shop.engine(&["destroy", "production", "--workloads", "--apply"]);
    let mut removing = pin!(removal.envs(internet()).output());
    tokio::select! {
        ended = &mut removing => return Err(format!("the removal ended before Docker started the command: {:?}", ended?).into()),
        looked = timeout(WITHIN, looks.acquire_many(LOOKS)) => looked.map_err(|elapsed| format!("the removal looked at the command fewer than {LOOKS} times: {elapsed}"))??.forget(),
    }
    starting.resume();
    succeeded(timeout(WITHIN, removing).await??)?;
    let runs = history(&shop, EXPORT).await?;
    let outcomes = runs.iter().map(outcome).collect::<Result<Vec<_>, _>>()?;
    assert_matches!(outcomes.as_slice(), [(1.., false, "")], "the removal stopped the command: {runs:?}");
    Ok(())
}

#[tokio::test]
async fn a_removal_stops_every_started_command_without_waiting_for_another() -> Result<(), Box<dyn Error>> {
    const COMMANDS: usize = 2;
    let shop = Deployment::start("together").await?;
    let [web] = &shop.machines;
    let export = json!({ "entry": ["sleep", "infinity"], "run": "manual", "keep": { "stop": { "signal": "KILL" } } });
    shop.define(&json!([app("web", &json!({}), &json!({ "export": export }))]), &json!({}))?;
    shop.converge().await?;
    let mut callers = iter::repeat_with(|| shop.engine(&["workload", "run", EXPORT, "production"]).spawn()).take(COMMANDS).collect::<Result<Vec<_>, _>>()?;
    let commands = timeout(WITHIN, events(web, "start", Timestamp::UNIX_EPOCH, None).try_filter(|component| ready(component == EXPORT)).take(COMMANDS).try_collect::<Vec<_>>()).await;
    commands.map_err(|elapsed| format!("the commands did not start: {elapsed}"))??;
    for caller in &mut callers {
        caller.kill().await?;
    }

    let (stopping, since) = (Pause::before(0), Timestamp::now());
    let _wire = web.intercept(&stopping.point, |method, uri| *method == Method::POST && calls_container(uri, "stop"))?;
    let mut removal = shop.engine(&["destroy", "production", "--workloads", "--apply"]);
    let mut removing = pin!(removal.envs(internet()).output());
    let stopping = timeout(WITHIN, stopping.during(&mut removing)).await??;
    let ended = timeout(WITHIN, pin!(events(web, "die", since, None)).try_next()).await;
    assert_eq!(ended.map_err(|elapsed| format!("no command ended while the stop of another one was held: {elapsed}"))??.as_deref(), Some(EXPORT));
    stopping.resume();
    succeeded(timeout(WITHIN, removing).await??)?;
    let runs = history(&shop, EXPORT).await?;
    let outcomes = runs.iter().map(outcome).collect::<Result<Vec<_>, _>>()?;
    assert_matches!(outcomes.as_slice(), [(1.., false, ""), (1.., false, "")], "the removal stopped both commands: {runs:?}");
    Ok(())
}

#[tokio::test]
async fn a_rotation_leaves_a_running_command_its_former_login_and_holds_no_claim_while_it_waits() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("rotation").await?;
    let [web] = &shop.machines;
    let export = json!({ "entry": ["sh", "-c", format!(r#"{UNTIL_FINISHED} && psql "$ZIRBANA_DB_URL" -XqAt -c 'select 1'"#)], "run": "manual" });
    let source = json!({ "image": { "reference": ServiceEngine::Postgres.image().to_string() } });
    shop.define(&json!([{ "id": "app:web", "source": source, "resources": { "db": { "postgres": {} } }, "processes": { "export": export } }]), &json!({}))?;
    shop.converge().await?;
    let mut caller = shop.engine(&["workload", "run", EXPORT, "production"]).spawn()?;
    let command = shop.started(web, EXPORT, Timestamp::UNIX_EPOCH).await?;

    let mut rotation = shop.engine(&["rotate", "production", "app:web/database:db", "--apply", "--json"]);
    let mut rotating = pin!(rotation.envs(internet()).output());
    let waiting = async {
        loop {
            let inspection: Value = shop.answer(&["state", "inspect", "production"]).await?;
            if (inspection.pointer("/state/rotation/phase"), inspection.get("holders")) == (Some(&json!("moving")), Some(&json!([]))) {
                break Ok::<_, Box<dyn Error>>(());
            }
            sleep(Duration::from_millis(250)).await;
        }
    };
    tokio::select! {
        ended = &mut rotating => return Err(format!("the rotation ended while a command had its former login: {:?}", ended?).into()),
        waited = timeout(WITHIN, waiting) => waited.map_err(|elapsed| format!("the rotation holds a claim while it waits: {elapsed}"))??,
    }
    finish(web, &command).await?;
    timeout(WITHIN, caller.wait()).await??;
    let rotated: Rotated = variant(succeeded(timeout(WITHIN, rotating).await??)?.as_bytes())?;
    let runs = history(&shop, EXPORT).await?;
    let outcomes = runs.iter().map(outcome).collect::<Result<Vec<_>, _>>()?;
    assert_eq!((rotated.phase, outcomes), (Phase::Complete, vec![(0, false, "1")]), "the command still connects with the login it started with");
    Ok(())
}

// --- [RELEASE_TASKS]

#[tokio::test]
async fn a_migration_runs_once_for_its_release_and_a_seed_once_for_its_database_whenever_the_worker_is_killed() -> Result<(), Box<dyn Error>> {
    const SEED: &str = "app:web/process:fill";
    const MIGRATE: &str = "app:web/process:migrate";
    const SERVER_CONTAINERS: usize = 2;
    let shop = Deployment::start("migration").await?;
    let [web] = &shop.machines;
    let release = |version: &str| {
        let inserting = |word: &str| {
            let statements = ["create table if not exists ran (word text)", &format!("insert into ran values ('{word}')"), "select pg_advisory_lock(1)"];
            json!(["sh", "-c", format!(r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "{}""#, statements.join(r#"" -c ""#))])
        };
        let processes = json!({
            "fill": { "entry": inserting("seed"), "run": { "seed": "db" } },
            "migrate": { "entry": inserting(version), "run": "release" },
            "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } }
        });
        let source = json!({ "image": { "reference": ServiceEngine::Postgres.image().to_string() } });
        shop.define(&json!([{ "id": "app:web", "source": source, "resources": { "db": { "postgres": {} } }, "processes": processes }]), &json!({}))
    };
    let killed = async |version: &str, point: Arc<Failpoint>, is_moment: fn(&Method, &Uri) -> bool| -> Result<(), Box<dyn Error>> {
        release(version)?;
        let _wire = web.intercept(&point, is_moment)?;
        let is_killed = interrupt_worker(&point, &mut shop.engine(&["apply", "production"]), Signal::KILL).await?;
        is_killed.ok_or_else(|| format!("the release of {version} ended before {point}").into())
    };

    killed("first", Fault::CrashBefore.at(SERVER_CONTAINERS), creates_a_component).await?;
    let mut gate = shop.postgres(web, "web_db").await?;
    let mut cut_off = async |version: &str, (task, word): (&str, &str), next: &str| -> Result<(), Box<dyn Error>> {
        sqlx::query("select pg_advisory_lock(1)").execute(&mut gate).await?;
        killed(version, Fault::Cancellation.at(0), starts_a_container).await?;
        let running = web.components().await?;
        assert!(running.contains_key(&task.parse::<Address>()?), "{task} of {version} goes on without its worker: {running:?}");

        release(next)?;
        let waiting = Pause::before(0);
        let _wire = web.intercept(&waiting.point, |_, uri| calls_container(uri, "wait"))?;
        let mut applying = pin!(shop.converge());
        let waiting = timeout(WITHIN, waiting.during(&mut applying)).await??;
        let last: Option<String> = sqlx::query_scalar("select word from ran order by ctid desc limit 1").fetch_optional(&mut gate).await?;
        assert_eq!(last.as_deref(), Some(word), "the release of {next} waits for {task} of {version}");
        sqlx::query("select pg_advisory_unlock(1)").execute(&mut gate).await?;
        waiting.resume();
        applying.await
    };
    cut_off("first", (SEED, "seed"), "first").await?;
    killed("second", Fault::CrashBefore.at(0), starts_a_container).await?;
    cut_off("third", (MIGRATE, "third"), "third").await?;
    cut_off("fourth", (MIGRATE, "fourth"), "fifth").await?;

    let ran: Vec<String> = sqlx::query_scalar("select word from ran order by ctid").fetch_all(&mut gate).await?;
    assert_eq!(ran, ["seed", "first", "third", "fourth", "fifth"], "a task that started ends once, and one that never did leaves with its release");
    let containers = web.docker.project_containers(&shop.project).await?;
    let is_task = |component: &Component| [SEED, MIGRATE].contains(&component.to_string().as_str());
    let left = containers.iter().filter(|container| Component::read(container.labels.as_ref()).as_ref().is_some_and(is_task)).collect::<Vec<_>>();
    assert!(left.is_empty(), "a container of a task stays behind: {left:?}");
    Ok(gate.close().await?)
}

#[tokio::test]
async fn a_lost_migration_holds_back_its_version_until_it_is_given_up_and_never_runs_again_by_itself() -> Result<(), Box<dyn Error>> {
    const MIGRATE: &str = "app:web/process:migrate";
    let shop = Deployment::start("lost").await?;
    let [web] = &shop.machines;
    let migrate = MIGRATE.parse::<Address>()?;
    let release = |word: &str, migration: &str| {
        let processes = json!({ "serve": answering(word), "migrate": { "entry": ["sh", "-c", migration], "run": "release" } });
        shop.define(&json!([app("web", &json!({}), &processes)]), &shop.routed("app:web/process:serve"))
    };
    release("released", "true")?;
    shop.converge().await?;
    let released = web.components().await?;

    release("lost", UNTIL_FINISHED)?;
    let started = Fault::Cancellation.at(0);
    let wire = web.intercept(&started, starts_a_container)?;
    assert!(interrupt_worker(&started, &mut shop.engine(&["apply", "production"]), Signal::KILL).await?, "the worker is killed during the migration");
    drop(wire);
    let migration = web.components().await?.remove(&migrate).ok_or("no migration runs")?;
    let open = async || -> Result<Option<Uuid>, Box<dyn Error>> {
        let Inspection { state: Recorded { records } } = shop.answer(&["state", "inspect", "production"]).await?;
        Ok(records.get(&migrate).and_then(Record::open).map(|request| request.id))
    };
    let request = open().await?.ok_or("the migration has no open request")?;
    let give_up = async || -> Result<(Option<ExitCode>, Settlement), Box<dyn Error>> {
        let output = timeout(WITHIN, shop.engine(&["state", "settle", "production", &request.to_string(), "--absent", "--json"]).output()).await??;
        let Decided { settlement } = zirbana::decoding::read(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?;
        Ok((ExitCode::try_from(output.status).ok(), settlement))
    };
    assert_matches!(give_up().await?, (Some(ExitCode::Unavailable), Settlement::Open { .. }), "a migration that still runs is not given up");
    assert_eq!(open().await?, Some(request));

    web.docker.remove(&migration).await?;
    let since = Timestamp::now();
    let refused = shop.apply().await?;
    assert!(refused.released.is_empty() && refused.failures.iter().any(|failure| failure.contains(MIGRATE)), "{refused:?}");
    assert_eq!(started_since(web, since).await?, Vec::<String>::new(), "nobody knows what the lost migration did, so it is not run again");
    assert_eq!((web.served("example.org").await?.as_str(), web.components().await?), ("released", released), "the released version goes on: {refused:?}");
    let lost = last_run(&shop, MIGRATE).await?;
    assert_eq!((lost.pointer("/last/id"), lost.pointer("/last/exit"), lost.get("output")), (Some(&json!(migration)), Some(&Value::Null), None), "{lost}");

    assert_matches!(give_up().await?, (Some(ExitCode::Ok), Settlement::Closed { .. }), "nothing shows that it goes on");
    release("next", "true")?;
    shop.converge().await?;
    assert_eq!((open().await?, web.served("example.org").await?.as_str()), (None, "next"), "the release after a migration that was given up");
    Ok(())
}

#[tokio::test]
async fn a_task_that_fails_or_hangs_holds_back_its_app_alone_until_it_is_corrected() -> Result<(), Box<dyn Error>> {
    const SEED: &str = "app:seeded/process:fill";
    const INDEX: &str = "app:migrated/process:index";
    const MIGRATE: &str = "app:migrated/process:migrate";
    const HANG: &str = "app:hanging/process:migrate";
    let shop = Deployment::start("repeated").await?;
    let [web] = &shop.machines;
    let define = |script: &str, (hanging, limit): (&str, &str), needed: &Value| {
        let task = |script: &str, run: Value| json!({ "entry": ["sh", "-c", script], "run": run });
        let apps = [
            app("seeded", &json!({ "db": { "postgres": {} } }), &json!({ "fill": task(script, json!({ "seed": "db" })) })),
            app("migrated", &json!({}), &json!({ "index": task("true", json!("release")), "migrate": task(script, json!("release")) })),
            app("hanging", needed, &json!({ "migrate": with(task(hanging, json!("release")), &json!({ "timeout": limit })) })),
        ];
        shop.define(&json!(apps), &json!({}))
    };
    let ran = async |arguments: &[&str]| -> Result<[Vec<String>; 3], Box<dyn Error>> {
        let since = Timestamp::now();
        let Report { released, failures, .. } = Report::read(&timeout(WITHIN, shop.engine(arguments).arg("--json").envs(internet()).output()).await??)?;
        let tasks = [HANG, INDEX, MIGRATE, SEED];
        let started = started_since(web, since).await?.into_iter().filter(|component| tasks.contains(&component.as_str())).collect();
        let failing = tasks.into_iter().filter(|task| failures.iter().any(|failure| failure.contains(task))).map(str::to_owned).collect();
        Ok([released.into_iter().collect(), started, failing])
    };
    let expected = |released: &[&str], started: &[&str], failing: &[&str]| [released, started, failing].map(|names| names.iter().map(|&name| name.to_owned()).collect::<Vec<_>>());
    let (apply, repeat) = (["apply", "production"], ["repeat", SEED, "production"]);
    let [again, migrating] = [SEED, MIGRATE].map(|task| ["repeat", task, "production", "--apply"]);

    define("printf 're%s\\n' fused; exit 3", ("sleep 600", "3s"), &json!({}))?;
    assert_eq!(ran(&apply).await?, expected(&[], &[HANG, INDEX, MIGRATE, SEED], &[HANG, MIGRATE, SEED]), "an app needs all of its tasks");
    assert_eq!(ran(&apply).await?, expected(&[], &[], &[HANG, MIGRATE, SEED]), "none runs again by itself, and each is still reported");
    let failed = last_run(&shop, SEED).await?;
    assert_eq!((failed.pointer("/last/exit/status"), failed.get("output")), (Some(&json!(3)), Some(&json!("refused"))), "{failed}");
    assert_eq!(ran(&again).await?, expected(&[], &[SEED], &[SEED]), "the seed runs again on request, and fails again");
    assert_eq!(ran(&migrating).await?, expected(&[], &[MIGRATE], &[MIGRATE]), "so does a migration, without the one of its app that ended");

    define("true", ("true", "5m"), &json!({ "db": { "postgres": {} } }))?;
    assert_eq!(ran(&migrating).await?, expected(&["migrated"], &[INDEX, MIGRATE], &[]), "a corrected migration releases its app once it is repeated");
    let planned = shop.plan().await?;
    let changes = planned.pointer("/changes").and_then(Value::as_array).into_iter().flatten().filter(|change| change.get("action") != Some(&json!("check")));
    let repeated = changes.filter(|change| change.get("address") == Some(&json!("app:migrated/release"))).collect::<Vec<_>>();
    assert_eq!(repeated, Vec::<&Value>::new(), "nothing about the app that was released a moment ago has changed");
    assert_eq!(ran(&apply).await?, expected(&["hanging"], &[HANG], &[SEED]), "the next release runs its own migration, also with a database the failed one had not, and the seed waits to be repeated");
    shop.saved(&repeat).await?;
    let plan = shop.path("plan.json");
    assert!(!fs_err::read_to_string(&plan)?.contains("refused"), "the saved file holds nothing the task printed");
    assert_eq!(ran(&["apply", "--plan", plan.to_str().ok_or("the path of the plan is no text")?]).await?, expected(&["seeded"], &[SEED], &[]), "the corrected seed releases its app");
    assert_eq!(ran(&apply).await?, expected(&[], &[], &[]), "nothing is left to do");
    let finished = shop.engine(&again).output().await?;
    assert_eq!(ExitCode::try_from(finished.status), Ok(ExitCode::DataErr), "a task that succeeded is not repeated: {finished:?}");
    Ok(())
}

#[tokio::test]
async fn tasks_of_an_app_that_moved_end_where_they_started_before_the_next_release_runs_its_own() -> Result<(), Box<dyn Error>> {
    const APPS: [&str; 2] = ["failing", "running"];
    let shop = Deployment::on("moving", ["edge", "web"]).await?;
    let [entering, leaving] = &shop.machines;
    let tasks = APPS.map(|name| format!("app:{name}/process:migrate"));
    let define = |scripts: [&str; 2], machine: &str| {
        let apps = APPS.into_iter().zip(scripts).map(|(name, script)| app(name, &json!({}), &json!({ "migrate": { "entry": ["sh", "-c", script], "run": "release" } }))).collect::<Vec<_>>();
        let place = tasks.each_ref().map(|task| json!({ "workload": task, "on": machine }));
        shop.define(&json!(apps), &json!({ "place": place }))
    };
    define(["exit 3", UNTIL_FINISHED], "machine:web")?;
    let started = Fault::Cancellation.at(1);
    let wire = leaving.intercept(&started, starts_a_container)?;
    assert!(interrupt_worker(&started, &mut shop.engine(&["apply", "production"]), Signal::KILL).await?, "the worker is killed once both tasks have started");
    drop(wire);

    define(["true"; 2], "machine:edge")?;
    let command = leaving.components().await?.remove(&tasks[1].parse::<Address>()?).ok_or("the task does not run")?;
    let waiting = Pause::before(0);
    let _wire = leaving.intercept(&waiting.point, move |_, uri| calls_container(uri, "wait") && uri.path().contains(&command))?;
    let mut applying = pin!(shop.apply());
    let waiting = timeout(WITHIN, waiting.during(&mut applying)).await??;
    let early = started_since(entering, Timestamp::UNIX_EPOCH).await?;
    assert!(!early.contains(&tasks[1]), "the task runs on both machines at once: {early:?}");
    finish(leaving, &shop.started(leaving, &tasks[1], Timestamp::UNIX_EPOCH).await?).await?;
    waiting.resume();
    let report = applying.await?;
    assert_eq!((report.released.into_iter().collect::<Vec<_>>(), report.failures), (APPS.map(str::to_owned).to_vec(), Vec::new()));
    assert_eq!(started_since(entering, Timestamp::UNIX_EPOCH).await?, tasks, "each task runs once where its app moved");
    let left = leaving.docker.project_containers(&shop.project).await?.into_iter().filter_map(|container| container.names).collect::<Vec<_>>();
    assert_eq!(left, Vec::<Vec<String>>::new(), "nothing of either task is left");
    Ok(())
}
