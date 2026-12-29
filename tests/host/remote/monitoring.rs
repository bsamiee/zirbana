use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use std::sync::Arc;

use axum::{Router, routing::get};
use bollard::models::ExecConfig;
use jiff::Timestamp;
use object_store::path::Path;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana::daemon::{COLLECTOR, MONITOR};
use zirbana_deployment::accounts::credentials::ROOT_KEY;
use zirbana_deployment::controller::Status;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_faults::wire::served;
use zirbana_postgres_tests::{PASSWORD, SharedServer};
use zirbana_state::{Environment, Postgres, Scope, StateKey};
use zirbana_telemetry::signals::text;
use zirbana_telemetry::storage::{Page, StoredBatch, StoredSeries};

use crate::support::machine::{Machine, WITHIN};
use crate::support::succeeded;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
struct Traffic {
    probes: u64,
    pings: u64,
}

async fn remote<'argument>(machine: &Machine, command: impl IntoIterator<Item = &'argument str>) -> Result<String, Box<dyn Error>> {
    let config = ExecConfig { cmd: Some(command.into_iter().map(str::to_owned).collect()), ..ExecConfig::default() };
    Ok(String::from_utf8(machine.docker.output(&machine.container, config).await?)?)
}

pub(super) async fn query(machine: &Machine, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
    let engine = EngineHome::System.path(Location::CurrentEngine);
    let history = EngineHome::System.path(Location::Store).join(machine.project.to_string()).join("observations.sqlite3");
    let command = [engine.to_str().ok_or("engine path is not UTF-8")?, "telemetry", "query", "--history", history.to_str().ok_or("history path is not UTF-8")?, "--json"];
    remote(machine, command.into_iter().chain(arguments.iter().copied())).await
}

async fn evidence(machine: &Machine, monitor: &str) -> String {
    let collector = format!("{}{COLLECTOR}.service", service_prefix(&machine.project));
    let journal = remote(machine, ["journalctl", "--no-pager", "-n", "20", "-u", monitor, "-u", &collector]).await;
    let errors = query(machine, &["errors", "--limit", "5"]).await;
    [journal, errors].map(|result| result.unwrap_or_else(|error| error.to_string())).join("\n")
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn the_running_monitor_requires_a_leader_only_while_a_controller_is_enrolled() -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("heartbeat").await?;
    let (pings, traffic) = watch::channel(Traffic::default());
    let probes = pings.clone();
    let endpoint = get(async move || probes.send_modify(|seen| seen.probes += 1)).post(async move || pings.send_modify(|seen| seen.pings += 1));
    let (url, _server) = served(Router::new().route("/", endpoint)).await?;
    let monitor = format!("{}{MONITOR}.service", service_prefix(&machine.project));
    let next = async |phase: &str, counter: fn(Traffic) -> u64, count: u64| -> Result<u64, Box<dyn Error>> {
        let mut observed = traffic.clone();
        let start = *observed.borrow();
        let target = counter(start) + count;
        match timeout(WITHIN, observed.wait_for(|seen| counter(*seen) >= target)).await {
            Ok(seen) => Ok(seen?.pings),
            Err(error) => {
                let end = *traffic.borrow();
                let detail = evidence(&machine, &monitor).await;
                Err(format!("{phase}: {error}, {start:?} to {end:?}\n{detail}").into())
            }
        }
    };
    let ping = |seen: Traffic| seen.pings;
    let probe = |seen: Traffic| seen.probes;
    let invocation = async || -> Result<Uuid, Box<dyn Error>> { Ok(remote(&machine, ["systemctl", "show", "--property=InvocationID", "--value", &monitor]).await?.trim().parse()?) };
    let period = "3s";
    let define = |state: Option<&Value>| {
        let document = json!({
            "schema": env!("CARGO_PKG_VERSION"), "backend": machine.backend, "state": state,
            "environments": [{
                "id": "environment:production", "machines": [machine.named("machine:web")],
                "collection": { "every": period },
                "objectives": [{ "name": "uptime", "endpoint": url, "target": 0.999, "window": "1m", "every": period }],
                "monitoring": { "heartbeat": { "endpoint": url, "every": "200ms" } }
            }]
        });
        fs_err::write(machine.author.path().join("backend.ts"), format!("export default {document};\n"))
    };
    define(None)?;
    machine.converge().await?;
    next("heartbeat with local state", ping, 1).await?;
    let original = invocation().await?;

    let key = StateKey::generate();
    let command = |arguments: &[&str]| {
        let mut command = machine.engine(arguments);
        command.env("PGPASSWORD", PASSWORD).env(ROOT_KEY, key.expose_secret());
        command
    };
    let run = async |arguments: &[&str]| succeeded(timeout(WITHIN, command(arguments).output()).await.map_err(|error| format!("{arguments:?}: {error}"))??).map(drop);
    let state = SharedServer::of_this_run()?;
    let (before, after, since, until) = state
        .with_database("heartbeat", async |database| {
            let store = json!({ "postgresStore": { "url": format!("postgresql://postgres@127.0.0.1:{}/{database}", state.port) } });
            run(&["state", "move", "--to", &store.to_string()]).await?;
            define(Some(&store))?;
            next("heartbeat after moving to PostgreSQL", ping, 1).await?;

            let install = ["controller", "install", "production", "machine:web"];
            let withdraw = ["controller", "remove", "production", "machine:web", "--json"];
            run(&install).await?;
            let before = next("first complete probe interval after enrollment", probe, 2).await?;
            let interrupted = timeout(WITHIN, command(&withdraw).env_remove("ZIRBANA_MACHINE_WEB_KEY").output()).await??;
            let withdrawn: Status = zirbana::decoding::read(&interrupted.stdout)?;
            assert_eq!((ExitCode::try_from(interrupted.status), withdrawn.leader, withdrawn.machines.len()), (Ok(ExitCode::DataErr), None, 0), "withdrawal without SSH access: {interrupted:?}");

            run(&install).await?;
            let root = Path::from(machine.backend.as_ref()).join("production").join("controllers");
            let enrollment = Environment { root, store: Arc::new(Postgres::open(state.login(database)).await?), key: Some(Arc::new(key.expose_secret().parse()?)), .. };
            let roster = async || -> Result<_, Box<dyn Error>> { Ok(enrollment.inspect::<String, Value>().await?.state.basis()?) };
            let installed = roster().await?;
            let signal = async |signal: &str| remote(&machine, ["systemctl", "kill", "--kill-whom=main", signal, "ssh.service"]).await;
            let mut withdrawal = command(&withdraw);
            signal("--signal=STOP").await?;
            let mut pending = pin!(withdrawal.output());
            let displace = async {
                while roster().await? == installed {
                    next("probe while withdrawal waits for SSH", probe, 1).await?;
                }
                Ok::<_, Box<dyn Error>>(enrollment.take_over(&Scope::everything()).await?)
            };
            let displaced = timeout(WITHIN, async {
                tokio::select! {
                    result = &mut pending => Err(format!("withdrawal ended before displacement: {result:?}").into()),
                    result = displace => result,
                }
            })
            .await;
            signal("--signal=CONT").await?;
            let displaced = displaced??;
            let output = timeout(WITHIN, pending).await??;
            let partial: Status = zirbana::decoding::read(&output.stdout)?;
            assert_eq!((displaced.len(), ExitCode::try_from(output.status), partial.leader, partial.machines.len()), (1, Ok(ExitCode::TempFail), None, 0), "displaced withdrawal: {output:?}");
            let since = Timestamp::now();
            let after = next("two complete probe intervals after a displaced withdrawal", probe, 2).await?;
            let until = Timestamp::now();

            run(&withdraw).await?;
            next("probe after withdrawal", probe, 1).await?;
            next("heartbeat after withdrawal", ping, 1).await?;
            Ok::<_, Box<dyn Error>>((before, after, since, until))
        })
        .await?;
    assert_eq!(after, before, "a monitor still probing without a leader reported healthy");
    assert_eq!(invocation().await?, original, "the monitor restarted during membership changes");
    let readings = query(&machine, &["series", "--metric", "monitoring.success", "--since", &since.to_string(), "--until", &until.to_string()]).await?;
    let workers: Page<StoredSeries> = zirbana::decoding::read(readings.as_bytes())?;
    let healthy = workers.records.iter().map(|worker| worker.samples.last().and_then(|sample| sample.value)).collect::<Vec<_>>();
    assert_eq!(healthy, [Some(1.0); 2], "monitor and objective health during enrollment: {workers:?}");
    Ok(())
}

#[tokio::test]
async fn a_daemon_that_prints_json_keeps_its_level_trace_and_exception_in_the_history() -> Result<(), Box<dyn Error>> {
    let (machine, trace) = (Machine::with_engine("daemon-logs").await?, Uuid::new_v4());
    let line = json!({ "level": "warn", "msg": "retrying the charge", "trace_id": trace.simple().to_string(), "err": { "type": "TimeoutError" } });
    let command = ["sh", "-c", &format!("echo '{line}'; echo waiting for work; exec sleep infinity")];
    machine.define(&json!([]), &json!({ "collection": {}, "daemons": [{ "id": "daemon:billing", "command": command }] }))?;
    machine.converge().await?;
    let recorded = async |words: &str| loop {
        let answer = query(&machine, &["batches", "--signal", "logs", "--service", "billing", "--contains", words]).await.unwrap_or_default();
        let stored = zirbana::decoding::read::<Page<StoredBatch>>(answer.as_bytes()).map_or_default(|page| page.records);
        if let Some((_, log)) = stored.iter().flat_map(|stored| stored.batch.log_records()).next() {
            break (log.severity_number, log.trace_id.clone(), text(&log.attributes, "exception.type").map(str::to_owned));
        }
        sleep(Duration::from_millis(250)).await;
    };
    let printed = timeout(WITHIN, async { [recorded("retrying the charge").await, recorded("waiting for work").await] }).await?;
    assert_eq!(printed, [(13, trace.as_bytes().to_vec(), Some("TimeoutError".to_owned())), (9, Vec::new(), None)], "a line without a level takes the priority of the journal");
    Ok(())
}
