use core::assert_matches;
use core::error::Error;
use core::pin::pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::process::Stdio;
use std::sync::Arc;

use bollard::query_parameters::{EventsOptions, LogsOptions};
use futures::{StreamExt, TryStreamExt};
use hyper::Method;
use jiff::{SignedDuration, Timestamp, ToSpan, ZonedDateTime, tz::TimeZone};
use rstest::rstest;
use rustix::process::Signal;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use tokio::process::Command;
use tokio::sync::Semaphore;
use tokio::time::{interval, timeout};
use uuid::Uuid;
use zirbana::app::process::Trigger;
use zirbana::decoding::read;
use zirbana::reference::Address;
use zirbana::schedule::{Overlap, Schedule};
use zirbana::{literal, quantities};
use zirbana_deployment::accounts::credentials::ROOT_KEY;
use zirbana_deployment::requests::workloads::{Skip, Status, WorkloadHistory, WorkloadReceipt, WorkloadRun};
use zirbana_deployment::rotation::{Phase, Rotated};
use zirbana_deployment::state::ClaimStore;
use zirbana_docker::Label;
use zirbana_faults::{Fault, Line};
use zirbana_jobs::MissedTimes;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::{PASSWORD, SharedServer, login};
use zirbana_state::{Postgres, Scope, StateKey};
use zirbana_state_tests::holder;

use crate::support::machine::{Machine, WITHIN, answering, app, internet};
use crate::support::services::{recorded_port, secret};
use crate::support::{Report, interrupt_worker, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const EXPORT: &str = "app:web/process:export";
const HISTORY: [&str; 5] = ["workload", "runs", EXPORT, "production", "--json"];

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn last_run(machine: &Machine, task: &str) -> Result<Value, Box<dyn Error>> { Ok(read(succeeded(machine.engine(&["repeat", task, "production", "--json"]).output().await?)?.as_bytes())?) }

fn until_started(machine: &Machine) -> Result<Arc<Line>, Box<dyn Error>> {
    let line = Arc::new(Line::new(Fault::Dropped, 0));
    machine.through(&line, |method, uri| matches!((method, uri.path().rsplitn(4, '/').collect::<Vec<_>>().as_slice()), (&Method::POST, ["start", _, "containers", _])))?;
    Ok(line)
}

fn until_awaited(machine: &Machine) -> Result<Arc<Line>, Box<dyn Error>> {
    let line = Arc::new(Line::new(Fault::Dropped, 0));
    machine.through(&line, |_, uri| uri.path().ends_with("/wait"))?;
    Ok(line)
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn exports(run: &Trigger, limit: Option<quantities::Duration>, code: u32) -> Value {
    let script = format!(
        r#"psql "$ZIRBANA_DB_URL" -XqAt -v ON_ERROR_STOP=1 -c 'set client_min_messages=warning' \
    -c 'create table if not exists exports (position bigint generated always as identity, receipt uuid default gen_random_uuid())' \
    -c 'insert into exports default values returning receipt' &&
psql "$ZIRBANA_DB_URL" -XqAt -c 'select pg_advisory_lock(1)' >/dev/null && exit {code}"#
    );
    let export = json!({ "run": run, "timeout": limit, "entry": ["sh", "-c", script] });
    let source = json!({ "image": { "reference": ServiceEngine::Postgres.image().to_string() } });
    json!([{ "id": "app:web", "source": source, "resources": { "db": { "postgres": {} } }, "processes": { "export": export } }])
}

fn invocations(machine: &Machine, action: &str, since: Timestamp) -> EventsOptions {
    let project = &machine.project;
    let filters = HashMap::from([
        ("type".to_owned(), vec!["container".to_owned()]),
        ("event".to_owned(), vec![action.to_owned()]),
        ("label".to_owned(), vec![format!("{}={project}", project.namespace.key(Label::Project)), project.namespace.key(Label::Invocation)]),
    ]);
    EventsOptions { since: Some(since.as_second().to_string()), until: None, filters: Some(filters) }
}

async fn exported(machine: &Machine, since: Timestamp) -> Result<(String, Uuid), Box<dyn Error>> {
    let events = machine.docker.api().events(Some(invocations(machine, "start", since)));
    let event = timeout(WITHIN, pin!(events).try_next()).await.map_err(|_| format!("no export started for {} since {since}", machine.project))??;
    let container = event.and_then(|event| event.actor?.id).ok_or("missing export container")?;
    let logs = machine.docker.api().logs(&container, Some(LogsOptions { stdout: true, follow: true, ..LogsOptions::default() }));
    let printed = timeout(WITHIN, pin!(logs).try_next()).await.map_err(|_| format!("{container} did not print its export receipt"))??.ok_or("missing export receipt")?;
    Ok((container, receipt(core::str::from_utf8(printed.as_ref())?)?))
}

fn receipt(line: &str) -> Result<Uuid, Box<dyn Error>> { Ok(line.strip_suffix('\n').ok_or_else(|| format!("lost the line ending of {line:?}"))?.parse()?) }

async fn history(command: &mut Command) -> Result<Vec<WorkloadRun>, Box<dyn Error>> {
    let WorkloadHistory { runs, .. } = read(succeeded(command.output().await?)?.as_bytes())?;
    Ok(runs)
}

async fn exports_until(command: &mut Command, reached: impl Fn(&[WorkloadRun]) -> bool) -> Result<Vec<WorkloadRun>, Box<dyn Error>> {
    let mut runs = Vec::new();
    let waiting = async {
        let mut reads = interval(Duration::from_secs(1));
        while runs.is_empty() || !reached(&runs) {
            reads.tick().await;
            runs = history(command).await?;
            reads.reset();
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(WITHIN, waiting).await.map_err(|_| format!("export history after {WITHIN:?}: {runs:?}"))??;
    Ok(runs)
}

const fn pending(run: &WorkloadRun) -> bool { matches!(run.status, Status::Queued | Status::Starting { .. } | Status::Running { .. }) }

fn outcome(run: &WorkloadRun) -> Result<(u32, bool, Uuid), Box<dyn Error>> {
    match &run.status {
        Status::Exited { code: Some(code), timed_out, output: Some(line), .. } => Ok((*code, *timed_out, receipt(line)?)),
        _ => Err(format!("missing export outcome for {run:?}").into()),
    }
}

pub(super) async fn register(store: &ClaimStore, at: Timestamp) -> Result<(), Box<dyn Error>> {
    let release = "app:web/release".parse::<Address>()?;
    let claim = store.open(&literal!(Name, "production"), Scope::write([&release]), &holder("scheduler")).await?;
    let changed = claim
        .update(|state| {
            let stored = state.records.get_mut(&release).and_then(|record| record.outputs_mut()?.secrets.get_mut("workloads")).ok_or("no registered app workloads")?;
            let mut registrations: Value = read(stored.expose_secret().as_bytes())?;
            registrations.as_object_mut().into_iter().flat_map(|processes| processes.values_mut()).for_each(|process| process["registered"] = json!(at));
            *stored = registrations.to_string().into();
            Ok::<_, Box<dyn Error>>(())
        })
        .await;
    changed.and(claim.release().await.map_err(Into::into))
}

struct Calendar<'host> {
    machine: &'host Machine,
    container: String,
    first: Timestamp,
    printed: Uuid,
    gate: PgConnection,
    all: Command,
    latest: Command,
}

impl Calendar<'_> {
    async fn reboot(&mut self, runs: &[WorkloadRun]) -> Result<(Vec<WorkloadRun>, Vec<Uuid>), Box<dyn Error>> {
        let count = runs.iter().filter(|run| pending(run)).count();
        let events = self.machine.docker.api().events(Some(invocations(self.machine, "destroy", Timestamp::now())));
        let retired = events.try_filter_map(async |event| Ok(event.actor.and_then(|actor| actor.id))).take(count).try_collect::<BTreeSet<_>>();
        let resume = async {
            self.machine.docker.restart(&self.machine.container).await?;
            sqlx::query("select pg_advisory_unlock(1)").execute(&mut self.gate).await?;
            Ok::<_, Box<dyn Error>>(())
        };
        let within = WITHIN * 2;
        let (removed, resumed) = tokio::join!(biased; timeout(within, retired), timeout(within, resume));
        resumed.map_err(|_| format!("restarting the export host for {}", self.first))??;
        let removed = removed.map_err(|_| format!("waiting for cleanup of {count} exports from {}", self.first))??;
        assert_eq!((removed.len(), removed.contains(&self.container)), (count, true), "recovered export containers: {removed:?}");
        let committed = sqlx::query_scalar::<_, Uuid>("select receipt from exports order by position").fetch_all(&mut self.gate).await?;
        Ok((history(&mut self.all).await?, committed))
    }
}

async fn missed_exports(pattern: &str, slots: i64, overlap: Overlap, resume: impl AsyncFnOnce(Calendar<'_>) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("calendar").await?;
    let month = TimeZone::UTC.to_datetime(Timestamp::now()).date().checked_sub(1.months())?;
    let zone = "Europe/Vienna";
    let first = format!("{}-{:02}-01T02:00[{zone}]", month.year(), month.month()).parse::<ZonedDateTime>()?.timestamp();
    let cron = format!("{pattern} {} * [{zone}]", month.month()).parse()?;
    let schedule = Schedule { cron, missed: MissedTimes::All, overlap };
    let apps = exports(&Trigger::Schedule(schedule), None, 0);
    let state = SharedServer::of_this_run()?;
    state
        .with_database("calendar", async |database| {
            let key = StateKey::generate();
            let credentials = "relay/controller.env";
            let variables = format!("PGPASSWORD={PASSWORD}\n{ROOT_KEY}={}\nZIRBANA_MACHINE_WEB_KEY='{}'\n", key.expose_secret(), machine.key);
            fs_err::write(machine.path(credentials), variables)?;
            let document = json!({
                "schema": env!("CARGO_PKG_VERSION"), "backend": machine.backend, "apps": apps,
                "state": { "postgresStore": { "url": format!("postgresql://postgres@127.0.0.1:{}/{database}", state.port) } },
                "environments": [{ "id": "environment:production", "machines": [machine.named("machine:web")] }]
            });
            fs_err::write(machine.author.path().join("backend.ts"), format!("export default {document};\n"))?;
            let command = |arguments: &[&str]| {
                let mut command = machine.engine(arguments);
                command.env("PGPASSWORD", PASSWORD).env(ROOT_KEY, key.expose_secret());
                command
            };
            succeeded(command(&["apply", "production"]).envs(internet()).output().await?)?;
            succeeded(command(&["controller", "install", "production", "machine:web", "--credentials", &format!("/srv/{credentials}")]).output().await?)?;
            machine.docker.stop(&machine.container).await?;
            let store = ClaimStore::new(Postgres::open(state.login(database)).await?, &machine.backend, Some(key.expose_secret().parse()?));
            register(&store, first - SignedDuration::from_mins(1)).await?;
            let snapshot = store.read(&literal!(Name, "production")).await?;
            let server = snapshot.services.instances.values().find(|held| held.ports.contains_key(&PORT)).ok_or("no PostgreSQL server for the export")?;
            let mut gate = login(recorded_port(server, PORT)?, "postgres", secret(server, Generated::Password)?, "web_db").await?;
            sqlx::query("select pg_advisory_lock(1)").execute(&mut gate).await?;

            let since = Timestamp::now();
            machine.docker.launch(&machine.container).await?;
            let (container, printed) = exported(&machine, since).await?;
            let mut all = command(&HISTORY);
            all.arg("--limit").arg((slots + 1).to_string());
            resume(Calendar { machine: &machine, container, first, printed, gate, all, latest: command(&HISTORY) }).await?;
            succeeded(command(&["controller", "remove", "production", "machine:web"]).output().await?)?;
            Ok::<_, Box<dyn Error>>(())
        })
        .await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rotation_waits_for_a_run_with_a_former_login_and_holds_no_claim_meanwhile() -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("rotate-run").await?;
    machine.define(&exports(&Trigger::Manual, None, 0), &json!({}))?;
    machine.converge().await?;
    let mut gate = machine.postgres("web_db").await?;
    sqlx::query("select pg_advisory_lock(1)").execute(&mut gate).await?;
    let since = Timestamp::now();
    let mut export = machine.engine(&["workload", "run", EXPORT, "production"]).spawn()?;
    let (_, receipt) = exported(&machine, since).await?;

    let rotation = machine.engine(&["rotate", "production", "app:web/database:db", "--apply", "--json"]).envs(internet()).stdout(Stdio::piped()).spawn()?;
    let waiting = async {
        let mut reads = interval(Duration::from_millis(500));
        loop {
            reads.tick().await;
            let state: Value = read(succeeded(machine.engine(&["state", "inspect", "production", "--json"]).output().await?)?.as_bytes())?;
            if (state.pointer("/state/rotation/phase"), state.get("holders")) == (Some(&json!("moving")), Some(&json!([]))) {
                return Ok::<_, Box<dyn Error>>(());
            }
        }
    };
    timeout(WITHIN, waiting).await??;
    gate.close().await?;
    let finished: Rotated = read(succeeded(timeout(WITHIN, rotation.wait_with_output()).await??)?.as_bytes())?;
    timeout(WITHIN, export.wait()).await??;
    let runs = history(&mut machine.engine(&HISTORY)).await?;
    let outcomes = runs.iter().map(outcome).collect::<Result<Vec<_>, _>>()?;
    assert_eq!((finished.phase, outcomes), (Phase::Complete, vec![(0, false, receipt)]), "the run ends with the login it started with");
    Ok(())
}

#[rstest]
#[case::manual(None, None)]
#[case::scheduled(Some("0 2 * * * [Europe/Vienna]"), Some(Duration::from_secs(10)))]
#[tokio::test]
async fn retry_after_client_loss_and_container_removal_recovers_the_original_export(#[case] cron: Option<&str>, #[case] limit: Option<Duration>) -> Result<(), Box<dyn Error>> {
    let trigger = cron.map(str::parse).transpose()?.map_or(Trigger::Manual, |cron| Trigger::Schedule(Schedule { cron, .. }));
    let machine = Machine::with_engine("export").await?;
    let code = 37;
    machine.define(&exports(&trigger, limit.map(quantities::Duration::try_from).transpose()?, code), &json!({}))?;
    machine.converge().await?;
    let mut gate = machine.postgres("web_db").await?;
    sqlx::query("select pg_advisory_lock(1)").execute(&mut gate).await?;
    let id = Uuid::new_v4();
    let arguments = ["workload", "run", EXPORT, "production", "--id", &id.to_string(), "--json"];
    let since = Timestamp::now();
    let mut client = machine.engine(&arguments).spawn()?;
    let (container, receipt) = tokio::select! {
        status = client.wait() => return Err(format!("workload client exited before the export committed: {}", status?).into()),
        result = exported(&machine, since) => result?,
    };
    client.kill().await?;
    let held = limit.map(|_| gate);
    let exit = timeout(WITHIN, machine.docker.wait_exit(&container, None)).await.map_err(|_| format!("the export worker did not stop {container} for {id}"))??;
    machine.docker.remove(&container).await?;
    drop(held);

    let runs = exports_until(&mut machine.elsewhere(&HISTORY), |runs| !runs.iter().any(pending)).await?;
    let [saved] = runs.as_array().ok_or_else(|| format!("expected one export before retry, found {runs:?}"))?;
    let expected = (id, None, (limit.map_or(code, |_| exit.status), limit.is_some(), receipt));
    assert_eq!((saved.id, saved.due, outcome(saved)?), expected, "read-only history for {id}");
    let retry = timeout(WITHIN, machine.elsewhere(&arguments).output()).await.map_err(|_| format!("retry of {id} did not finish"))??;
    let WorkloadReceipt { run, .. } = read(succeeded(retry)?.as_bytes())?;
    assert_eq!((run.id, run.due, outcome(&run)?), expected, "retry of {id}");
    let receipts = sqlx::query_scalar::<_, Uuid>("select receipt from exports").fetch_all(&mut machine.postgres("web_db").await?).await?;
    assert_eq!(receipts, [receipt], "committed exports for {id}");
    Ok(())
}

#[tokio::test]
async fn a_removal_waits_for_a_command_that_docker_has_yet_to_start() -> Result<(), Box<dyn Error>> {
    const LOOKS: u32 = 10;
    let machine = Machine::with_engine("starting").await?;
    let export = json!({ "entry": ["sleep", "infinity"], "run": "manual", "keep": { "stop": { "signal": "KILL" } } });
    machine.define(&json!([app("web", &json!({}), &json!({ "export": export }))]), &json!({}))?;
    machine.converge().await?;
    let (line, looks) = (Arc::new(Line::new(Fault::Held, 0)), Arc::new(Semaphore::new(0)));
    let inspections = Arc::clone(&looks);
    machine.through(&line, move |method, uri| match (method, uri.path().rsplitn(4, '/').collect::<Vec<_>>().as_slice()) {
        (&Method::GET, ["json", _, "containers", _]) => {
            inspections.add_permits(1);
            false
        }
        (&Method::POST, ["start", _, "containers", _]) => true,
        _ => false,
    })?;
    let mut client = machine.engine(&["workload", "run", EXPORT, "production"]).spawn()?;
    tokio::select! {
        status = client.wait() => return Err(format!("workload client exited before Docker was asked to start its command: {}", status?).into()),
        () = line.intercepted_request() => (),
    }
    client.kill().await?;
    looks.forget_permits(Semaphore::MAX_PERMITS);

    let mut removal = machine.engine(&["destroy", "production", "--workloads", "--apply"]);
    let mut removing = pin!(removal.envs(internet()).output());
    tokio::select! {
        ended = &mut removing => return Err(format!("the removal ended before Docker started the command: {:?}", ended?).into()),
        reached = timeout(WITHIN, looks.acquire_many(LOOKS)) => reached.map_err(|_| format!("the removal looked at the command fewer than {LOOKS} times"))??.forget(),
    }
    line.release();
    succeeded(timeout(WITHIN, removing).await??)?;
    let runs = history(&mut machine.engine(&HISTORY)).await?;
    assert_matches!(runs.as_slice(), [WorkloadRun { status: Status::Exited { .. }, .. }], "the command that the removal stopped");
    Ok(())
}

#[tokio::test]
async fn a_reboot_during_the_first_missed_vienna_export_preserves_the_queue_and_the_last_ten_outputs() -> Result<(), Box<dyn Error>> {
    let days = 11;
    missed_exports(&format!("0 2 1-{days}"), days, Overlap::Queue, async |mut calendar| {
        let first = calendar.first;
        let due = (0..days).rev().map(|day| Some(first + SignedDuration::from_hours(24 * day))).collect::<Vec<_>>();
        let queued = history(&mut calendar.all).await?;
        assert_eq!(queued.iter().map(|run| run.due).collect::<Vec<_>>(), due, "daily exports from {first} after the controller caught up");

        let (running, waiting) = queued.split_last().ok_or("missing queued exports")?;
        assert_matches!(running.status, Status::Starting { .. } | Status::Running { .. }, "first export at {first}");
        assert_matches!(waiting.iter().find(|run| !matches!(run.status, Status::Queued)), None, "only the first export may start before reboot");
        let (completed, committed) = calendar.reboot(&queued).await?;
        assert_eq!((committed.len(), committed.first()), (due.len(), Some(&calendar.printed)), "committed exports after reboot from {first}");
        let outcomes = |runs: &[WorkloadRun]| runs.iter().map(|run| Ok((run.due, run.id, outcome(run)?))).collect::<Result<Vec<_>, Box<dyn Error>>>();
        let expected = queued.iter().zip(committed.into_iter().rev()).map(|(run, receipt)| (run.due, run.id, (0, false, receipt))).collect::<Vec<_>>();
        assert_eq!(outcomes(&completed)?, expected, "each queued invocation from {first} resumes once in due order");
        let latest = history(&mut calendar.latest).await?;
        assert_eq!(outcomes(&latest)?, *expected.first_chunk::<10>().ok_or("fewer than ten exports")?, "default history from {first}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_long_export_keeps_its_receipt_after_later_overlaps_fill_history() -> Result<(), Box<dyn Error>> {
    let minutes = 3 * 60;
    missed_exports("* 2-4 1", minutes, Overlap::Skip, async |mut calendar| {
        let due = |minute| Some(calendar.first + SignedDuration::from_mins(minute));
        let last = due(minutes - 1);
        let active = exports_until(&mut calendar.all, |runs| runs.first().and_then(|run| run.due) == last).await?;
        let (running, overlaps) = active.split_last().ok_or("missing active export")?;
        assert_matches!(running.status, Status::Starting { .. } | Status::Running { .. }, "first export at {:?}", running.due);
        assert_eq!(running.due, Some(calendar.first), "oldest active export");
        let skipped = |runs: &[WorkloadRun]| {
            runs.iter()
                .map(|run| match run.status {
                    Status::Skipped { reason: Skip::Overlap } => Ok((run.due, run.id)),
                    _ => Err(format!("expected an overlapping export, found {run:?}")),
                })
                .collect::<Result<Vec<_>, _>>()
        };
        let retained = skipped(overlaps)?;
        let expected = (1..minutes).rev().take(128).map(due).collect::<Vec<_>>();
        assert_eq!(retained.iter().map(|&(at, _)| at).collect::<Vec<_>>(), expected, "most recent overlaps through {last:?}");

        let (saved, committed) = calendar.reboot(&active).await?;
        assert_eq!(committed, [calendar.printed], "the missed slots overlap the first export");
        let (completed, recent) = saved.split_last().ok_or("missing export history after cleanup")?;
        assert_eq!((completed.due, completed.id, outcome(completed)?), (running.due, running.id, (0, false, calendar.printed)), "delayed outcome after cleanup");
        assert_eq!(skipped(recent)?, retained, "completion preserves the most recent overlapping slots");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_app_can_be_deployed_while_its_command_runs() -> Result<(), Box<dyn Error>> {
    const LOOK: usize = 6;
    let machine = Machine::with_engine("running").await?;
    let export = json!({ "entry": ["sleep", "infinity"], "run": "manual", "keep": { "stop": { "signal": "KILL" } } });
    machine.define(&json!([app("web", &json!({}), &json!({ "export": export }))]), &json!({}))?;
    machine.converge().await?;
    let (line, started) = (Arc::new(Line::new(Fault::Held, LOOK)), Arc::new(AtomicBool::new(false)));
    machine.through(&line, move |method, uri| match (method, uri.path().rsplitn(4, '/').collect::<Vec<_>>().as_slice()) {
        (&Method::GET, ["json", _, "containers", _]) => started.load(Ordering::Relaxed),
        (&Method::POST, ["start", _, "containers", _]) => {
            started.store(true, Ordering::Relaxed);
            false
        }
        _ => false,
    })?;
    let mut client = machine.engine(&["workload", "run", EXPORT, "production"]).spawn()?;
    tokio::select! {
        status = client.wait() => return Err(format!("workload client exited while its command ran: {}", status?).into()),
        looked = timeout(WITHIN, line.intercepted_request()) => looked.map_err(|_| format!("the client looked at its running command fewer than {LOOK} times"))?,
    }
    machine.converge().await?;
    line.release();
    client.kill().await?;
    Ok(())
}

#[tokio::test]
async fn a_migration_runs_once_for_its_release_and_a_seed_once_for_its_database_also_when_the_controller_is_killed() -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("tasks").await?;
    let release = |version: &str| {
        let inserting = |word: &str| {
            let statements = ["create table if not exists ran (word text)", &format!("insert into ran values ('{word}')"), "select pg_advisory_lock(1)"];
            json!(["sh", "-c", format!(r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "{}""#, statements.join(r#"" -c ""#))])
        };
        let processes = json!({
            "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } },
            "migrate": { "entry": inserting(version), "run": "release" },
            "fill": { "entry": inserting("seed"), "run": { "seed": "db" } }
        });
        let image = ServiceEngine::Postgres.image().to_string();
        machine.define(&json!([{ "id": "app:web", "source": { "image": { "reference": image } }, "resources": { "db": { "postgres": {} } }, "processes": processes }]), &json!({}))
    };
    release("first")?;
    machine.converge().await?;

    let mut gate = machine.postgres("web_db").await?;
    for (killed, next, expected) in [("second", "second", &["die"][..]), ("third", "fourth", &["die", "start", "die"][..])] {
        sqlx::query("select pg_advisory_lock(1)").execute(&mut gate).await?;
        release(killed)?;
        assert!(interrupt_worker(until_started(&machine)?.as_ref(), &mut machine.engine(&["apply", "production"]), Signal::KILL).await?, "the worker is killed during migration of {killed}");

        release(next)?;
        let line = until_awaited(&machine)?;
        let resumed = async {
            let mut applying = pin!(machine.converge());
            let early = line.until_killed(&mut applying).await;
            assert!(early.is_none(), "the apply of {next} waits for the migration of {killed}: {early:?}");
            sqlx::query("select pg_advisory_unlock(1)").execute(&mut gate).await?;
            applying.await
        };
        let ((), changes) = machine.changes(resumed).await?;
        let ran = changes.iter().filter(|change| change.contains(".app.web.migrate.")).filter_map(|change| change.split(' ').next()).filter(|action| ["start", "die"].contains(action));
        assert_eq!(ran.collect::<Vec<_>>(), expected, "{killed} ends before {next} migrates");
    }
    let ran: Vec<String> = sqlx::query_scalar("select word from ran order by ctid").fetch_all(&mut gate).await?;
    assert_eq!(ran, ["seed", "first", "second", "third", "fourth"]);
    Ok(())
}

#[tokio::test]
async fn a_migration_that_failed_or_is_lost_is_not_run_again_and_the_released_version_keeps_serving() -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("refused").await?;
    let release = |word: &str, migration: &str, limit: &str| {
        let processes = json!({ "serve": answering(word), "migrate": { "entry": ["sh", "-c", migration], "run": "release", "timeout": limit } });
        machine.define(&json!([app("web", &json!({}), &processes)]), &machine.routed("app:web/process:serve"))
    };
    release("released", "true", "5m")?;
    machine.converge().await?;
    let released = machine.running().await?;
    let repeats = async |case: &str| -> Result<Vec<String>, Box<dyn Error>> {
        let [first, next] = [machine.apply().await?, machine.apply().await?];
        assert!(first.failures.iter().any(|failure| failure.contains("app:web/process:migrate")), "{case}: {first:?}");
        assert_eq!((&next.failures, next.withheld), (&first.failures, first.withheld), "{case}: the next apply repeats the result");
        assert_eq!((machine.served("example.org").await?.as_str(), machine.running().await?), ("released", released.clone()), "{case}");
        Ok(next.failures)
    };

    release("failed", "cat /proc/sys/kernel/random/uuid; exit 3", "5m")?;
    repeats("a migration that exits 3").await?;

    release("hanging", "sleep 600", "2s")?;
    let overdue = repeats("a migration that takes longer than it may").await?;
    assert!(overdue.iter().any(|failure| failure.contains("it passed its `timeout`")), "{overdue:?}");

    release("lost", "mkfifo /gate && read _ < /gate", "5m")?;
    assert!(interrupt_worker(until_started(&machine)?.as_ref(), &mut machine.engine(&["apply", "production"]), Signal::KILL).await?, "the worker is killed during migration");
    let migration = machine.running().await?.into_values().find(|id| released.values().all(|held| held != id)).ok_or("no migration runs")?;
    let task = "app:web/process:migrate".parse::<Address>()?;
    let open = async || Ok::<_, Box<dyn Error>>(machine.state().await?.record(&task).and_then(|record| record.open()).map(|request| request.id));
    let request = open().await?.ok_or("the migration has no open request")?;
    let giving_up = async || machine.engine(&["state", "settle", "production", &request.to_string(), "--absent"]).output().await;
    let early = giving_up().await?;
    assert_eq!((early.status.success(), open().await?), (false, Some(request)), "a migration that still runs is not given up: {early:?}");
    machine.docker.remove(&migration).await?;
    repeats("a migration whose container was removed before its exit was read").await?;
    let lost = last_run(&machine, "app:web/process:migrate").await?;
    assert_eq!((lost.pointer("/last/container"), lost.pointer("/last/exit"), lost.get("output")), (Some(&json!(migration)), Some(&Value::Null), None), "{lost}");
    succeeded(giving_up().await?)?;
    assert_eq!(open().await?, None, "a lost migration can be given up");
    Ok(())
}

#[rstest]
#[case::seed(json!({ "seed": "db" }))]
#[case::release(json!("release"))]
#[tokio::test]
async fn a_failed_task_holds_its_app_back_until_it_is_repeated(#[case] run: Value) -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("repeated").await?;
    let define = |script: &str| machine.define(&json!([app("web", &json!({ "db": { "postgres": {} } }), &json!({ "work": { "entry": ["sh", "-c", script], "run": run } }))]), &json!({}));
    let ran = async |arguments: &[&str], expected: (bool, usize, bool), case: &str| -> Result<(), Box<dyn Error>> {
        let (report, changes) = machine.changes(async { Report::read(&machine.engine(arguments).arg("--json").envs(internet()).output().await?) }).await?;
        let started = changes.iter().filter(|change| change.starts_with("start ") && change.contains(".app.web.work.")).count();
        let found = (report.released.contains("web"), started, report.failures.iter().any(|failure| failure.contains("refused")));
        assert_eq!(found, expected, "{case}: {report:?}");
        Ok(())
    };
    let work = "app:web/process:work";
    let (apply, repeat) = (["apply", "production"], ["repeat", work, "production"]);
    let again = [repeat.as_slice(), &["--apply"]].concat();
    let plan = machine.path("plan.json").display().to_string();
    define("echo refused; exit 3")?;
    ran(&apply, (false, 1, true), "the task fails").await?;
    ran(&apply, (false, 0, true), "its failure is reported again, and it does not run again").await?;
    let failed = last_run(&machine, work).await?;
    assert_eq!((failed.pointer("/last/exit"), failed.get("output")), (Some(&json!(3)), Some(&json!("refused"))), "{failed}");
    ran(&again, (false, 1, true), "once repeated, it runs from its beginning").await?;
    define("true")?;
    machine.saved(&repeat).await?;
    assert!(!fs_err::read_to_string(&plan)?.contains("refused"), "the saved file holds nothing the task printed");
    ran(&["apply", "--plan", plan.as_str()], (true, 1, false), "the corrected task runs, and its app is released").await?;
    ran(&apply, (false, 0, false), "nothing is left to do, and it does not run again").await?;
    let finished = machine.engine(&again).output().await?;
    assert_eq!(finished.status.code(), Some(65), "a task that ended with success is not repeated: {finished:?}");
    Ok(())
}

#[rstest]
#[case::failed("exit 3")]
#[case::running("sleep 8")]
#[tokio::test]
async fn a_task_of_an_app_that_moved_ends_where_it_started_before_the_next_release_runs_its_own(#[case] script: &str) -> Result<(), Box<dyn Error>> {
    let (web, edge) = tokio::join!(Machine::with_engine("leaving"), Machine::with_engine("entering"));
    let (web, edge) = (web?, edge?);
    edge.boot_apart()?;
    let define = |command: &str, on: &str| {
        let environment = json!({ "machines": [web.named("machine:web"), edge.named("machine:edge")], "place": [{ "workload": "app:web/process:work", "on": on }] });
        web.define(&json!([app("web", &json!({}), &json!({ "work": { "entry": ["sh", "-c", command], "run": "release" } }))]), &environment)
    };
    let applying = || {
        let mut command = web.engine(&["apply", "--json", "production"]);
        command.env("ZIRBANA_MACHINE_EDGE_KEY", &edge.key);
        command
    };
    define(script, "machine:web")?;
    assert!(interrupt_worker(until_started(&web)?.as_ref(), &mut applying(), Signal::KILL).await?, "the worker is killed during the task");
    web.reconnect()?;

    let entered = Arc::new(Line::intact());
    edge.through(&entered, |method, uri| {
        let is_removal = uri.query().is_some_and(|query| query.contains("condition=removed"));
        *method == Method::POST && !is_removal && ["/containers/create", "/wait"].iter().any(|call| uri.path().ends_with(call))
    })?;
    define("true", "machine:edge")?;
    let (report, changes) = web.changes(async { Report::read(&applying().output().await?) }).await?;
    assert_eq!((report.released.contains("web"), report.failures), (true, Vec::new()));
    assert_eq!(entered.met(), 2, "the machine it moved to creates and awaits its own task alone: {changes:?}");
    let left = web.docker.project_containers(&web.project).await?.into_iter().filter_map(|held| held.names).collect::<Vec<_>>();
    assert_eq!(left, Vec::<Vec<String>>::new(), "nothing of either task is left");
    Ok(())
}
