use core::assert_matches;
use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use std::sync::Arc;

use axum::{Router, routing::get};
use bollard::models::ExecConfig;
use itertools::Itertools;
use jiff::{Timestamp, ToSpan, ZonedDateTime, tz::TimeZone};
use object_store::path::Path;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_deployment::accounts::credentials::ROOT_KEY;
use zirbana_deployment::controller::Status;
use zirbana_deployment::host::paths::RESOURCE_PREFIX;
use zirbana_deployment::host::progress::Phase;
use zirbana_deployment::releases::runs::{RunHandle, RunReport, RunState};
use zirbana_deployment::requests::workloads::{self, WorkloadHistory};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_faults::wire::served;
use zirbana_faults::{Fault, Line};
use zirbana_postgres_tests::{PASSWORD, SharedServer};
use zirbana_provisioning::record::Record;
use zirbana_state::{Environment, Postgres, StateKey};
use zirbana_telemetry::storage::{Page, StoredSeries};

use super::monitoring::query;
use super::tasks::register;
use crate::support::machine::{Machine, WITHIN, app, unrouted, with};
use crate::support::{succeeded, unique};

// --- [TYPES] ---------------------------------------------------------------------------

struct Fleet<'run> {
    web: &'run Machine,
    access: [(&'static str, &'run str); 4],
    url: String,
    store: ClaimStore,
    leadership: Environment,
    reports: Path,
}

impl<'run> Fleet<'run> {
    async fn new(edge: &'run Machine, web: &'run Machine, (state, database): (&SharedServer, &str), key: &'run SecretString) -> Result<Self, Box<dyn Error>> {
        edge.boot_apart()?;
        let shared = Postgres::open(state.login(database)).await?;
        let controllers = Path::from(web.backend.as_ref()).join("production").join("controllers");
        Ok(Self {
            web,
            access: [("PGPASSWORD", PASSWORD), (ROOT_KEY, key.expose_secret()), ("ZIRBANA_MACHINE_EDGE_KEY", edge.key.as_str()), ("ZIRBANA_MACHINE_WEB_KEY", web.key.as_str())],
            url: format!("postgresql://postgres@127.0.0.1:{}/{database}", state.port),
            store: ClaimStore::new(shared.clone(), &web.backend, Some(key.expose_secret().parse()?)),
            leadership: Environment { root: controllers.clone().join("leadership"), store: Arc::new(shared), .. },
            reports: controllers.join("heartbeats"),
        })
    }

    async fn run(&self, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
        succeeded(timeout(WITHIN, self.web.elsewhere(arguments).envs(self.access).output()).await.map_err(|error| format!("{arguments:?}: {error}"))??)
    }

    async fn status(&self) -> Result<Status, Box<dyn Error>> { Ok(read(self.run(&["controller", "status", "production", "--json"]).await?.as_bytes())?) }

    async fn install(&self, machine: &Machine, name: &Name) -> Result<(), Box<dyn Error>> {
        let credentials = "relay/controller.env";
        fs_err::write(machine.path(credentials), self.access.into_iter().chain([machine.stage_engine()?]).format_with("", |(name, value), out| out(&format_args!("{name}='{value}'\n"))).to_string())?;
        let installed = self.run(&["controller", "install", "production", &format!("machine:{name}"), "--credentials", &format!("/srv/{credentials}"), "--json"]).await?;
        let fleet: Status = read(installed.as_bytes())?;
        let ready = every_second(async || Ok(!self.leadership.inspect::<String, ()>().await?.claims.is_empty() && self.leadership.store.list(&self.reports).await?.len() >= fleet.machines.len()));
        match ready.await {
            Ok(()) => Ok(()),
            Err(error) => {
                let journal = self.journal(machine);
                Err(format!("waiting for {name}: {error}, {:?}\n{journal}", self.status().await).into())
            }
        }
    }

    fn journal(&self, machine: &Machine) -> String {
        let unit = format!("{RESOURCE_PREFIX}controller-{}.service", self.web.project);
        machine.exec(&["journalctl", "--no-pager", "-n", "30", "-u", &unit]).unwrap_or_else(|failure| failure.to_string())
    }

    fn definition(&self, environment: &Value, apps: &[Value]) -> String {
        let production = with(json!({ "id": "environment:production" }), environment);
        let document = json!({
            "schema": env!("CARGO_PKG_VERSION"), "backend": self.web.backend, "apps": apps, "state": { "postgresStore": { "url": self.url } }, "environments": [production]
        });
        format!("export default {document};\n")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn every_second(holds: impl AsyncFn() -> Result<bool, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    timeout(WITHIN, async {
        let mut clock = interval(Duration::from_secs(1));
        clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
        while !holds().await? {
            clock.tick().await;
        }
        Ok::<_, Box<dyn Error>>(())
    })
    .await?
}

async fn runs(fleet: &Fleet<'_>, workload: &str) -> Result<Vec<workloads::Status>, Box<dyn Error>> {
    let WorkloadHistory { runs, .. } = read(fleet.run(&["workload", "runs", workload, "production", "--json"]).await?.as_bytes())?;
    Ok(runs.into_iter().map(|run| run.status).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_repair_after_a_failed_one_finishes_its_release_beside_a_machine_it_cannot_reach() -> Result<(), Box<dyn Error>> {
    let (edge, web) = tokio::join!(Machine::start("unreachable"), Machine::start("repaired"));
    let (edge, web, state, key) = (edge?, web?, SharedServer::of_this_run()?, StateKey::generate());
    state
        .with_database("failed-repair", async |database| {
            let (fleet, production) = (Fleet::new(&edge, &web, (&state, database), &key).await?, literal!(Name, "production"));
            let environment = json!({ "machines": [edge.named("machine:edge"), web.named("machine:web")], "place": [{ "workload": "app:web/process:serve", "on": "machine:web" }] });
            let serving = app("web", &json!({}), &json!({ "serve": unrouted("web") }));
            fs_err::write(web.runner.path().join("backend.ts"), fleet.definition(&environment, &[serving]))?;
            fleet.run(&["apply", "production"]).await?;
            let released = fleet.store.read(&production).await?;

            edge.docker.api().kill_container(&edge.container, None).await?;
            timeout(WITHIN, edge.docker.wait_exit(&edge.container, None)).await??;
            let line = Arc::new(Line::new(Fault::Unsent, 0));
            web.through(&line, |_, uri| uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".app.web.serve.1")))?;
            zirbana_docker_tests::docker(&["rm", "--force", &web.project.container_name("app.web.serve.1")], "")?;
            fleet.install(&web, &literal!(Name, "web")).await?;
            let is_over = async || -> Result<bool, Box<dyn Error>> { Ok(web.running().await?.contains_key("app.web.serve.1") && fleet.store.inspect(&production).await?.holders.is_empty()) };
            every_second(is_over).await.map_err(|error| format!("no repair followed the failed one: {error}\n{}", fleet.journal(&web)))?;

            let after = fleet.store.read(&production).await?;
            assert!(line.intercepted(), "the first repair reached Docker");
            assert_eq!((after.applied(), after.pending()), (released.applied(), None), "the release after the second repair");
            fleet.run(&["controller", "remove", "production", "machine:web"]).await?;
            Ok::<_, Box<dyn Error>>(())
        })
        .await
}

#[rstest]
#[case::of_a_release_at_rest(false)]
#[case::of_an_unfinished_release(true)]
#[tokio::test]
async fn a_repair_leaves_every_app_that_needs_an_unreachable_machine_as_it_is(#[case] unfinished: bool) -> Result<(), Box<dyn Error>> {
    let (edge, web) = tokio::join!(Machine::start("unreachable"), Machine::start("repaired"));
    let (edge, web, state, key) = (edge?, web?, SharedServer::of_this_run()?, StateKey::generate());
    state
        .with_database("partial-repair", async |database| {
            let (fleet, production) = (Fleet::new(&edge, &web, (&state, database), &key).await?, literal!(Name, "production"));
            let on = |process: &str, machine: &str| json!({ "workload": process, "on": machine });
            let place = [
                on("app:web/process:serve", "machine:web"),
                on("app:split/process:serve", "machine:web"),
                on("app:split/process:work", "machine:edge"),
                on("app:halved/process:serve", "machine:web"),
                on("app:halved/process:work", "machine:edge"),
            ];
            let environment = json!({ "machines": [edge.named("machine:edge"), web.named("machine:web")], "place": place });
            let both = json!({ "serve": unrouted("serve"), "work": unrouted("work") });
            let apps = [app("web", &json!({}), &json!({ "serve": unrouted("web") })), app("split", &json!({}), &both), app("halved", &json!({}), &both)];
            fs_err::write(web.runner.path().join("backend.ts"), fleet.definition(&environment, &apps))?;
            fleet.run(&["apply", "production"]).await?;
            let released = fleet.store.read(&production).await?;
            let remove = |unit: &str| zirbana_docker_tests::docker(&["rm", "--force", &web.project.container_name(unit)], "");
            if unfinished {
                remove("app.halved.work.1")?;
                let line = Arc::new(Line::new(Fault::Unsent, 0));
                edge.through(&line, |_, uri| uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".app.halved.work.1")))?;
                let failed = timeout(WITHIN, web.elsewhere(&["apply", "production"]).envs(fleet.access).output()).await??;
                assert!(line.intercepted() && !failed.status.success(), "the release is applied again and misses a container: {failed:?}");
            }
            let open = unfinished.then(|| released.applied().cloned()).flatten();
            let before = fleet.store.read(&production).await?;
            assert_eq!(before.pending(), open.as_ref(), "the release before the repair");

            edge.docker.api().kill_container(&edge.container, None).await?;
            timeout(WITHIN, edge.docker.wait_exit(&edge.container, None)).await??;
            ["app.web.serve.1", "app.halved.serve.1"].into_iter().try_for_each(|unit| remove(unit).map(drop))?;
            let left = web.running().await?;
            fleet.install(&web, &literal!(Name, "web")).await?;
            let is_over = async || -> Result<bool, Box<dyn Error>> { Ok(web.running().await?.contains_key("app.web.serve.1") && fleet.store.inspect(&production).await?.holders.is_empty()) };
            every_second(is_over).await.map_err(|error| format!("the repair did not end: {error}\n{}", fleet.journal(&web)))?;

            let (after, mut running) = (fleet.store.read(&production).await?, web.running().await?);
            running.remove("app.web.serve.1");
            assert_eq!(running, left, "the containers beside the repaired app");
            for release in ["app:split/release", "app:halved/release"] {
                let address = release.parse::<Address>()?;
                assert_eq!(after.record(&address), before.record(&address), "{release}");
            }
            assert_eq!((after.applied(), after.pending()), (released.applied(), open.as_ref()), "the release after the repair");
            fleet.run(&["controller", "remove", "production", "machine:web"]).await?;
            Ok::<_, Box<dyn Error>>(())
        })
        .await
}

#[tokio::test]
async fn a_repair_moves_no_app_from_a_machine_it_cannot_reach() -> Result<(), Box<dyn Error>> {
    let (edge, web) = tokio::join!(Machine::start("one"), Machine::start("other"));
    let (edge, web, state, key) = (edge?, web?, SharedServer::of_this_run()?, StateKey::generate());
    state
        .with_database("unmoved-repair", async |database| {
            let (fleet, production) = (Fleet::new(&edge, &web, (&state, database), &key).await?, literal!(Name, "production"));
            let machines = [("edge", &edge), ("web", &web)];
            let define = |place: &Value, names: &[&str]| {
                let environment = json!({ "machines": machines.map(|(name, machine)| machine.named(&format!("machine:{name}"))), "place": place });
                let apps = names.iter().map(|name| app(name, &json!({}), &json!({ "serve": unrouted(name) }))).collect::<Vec<_>>();
                fs_err::write(web.runner.path().join("backend.ts"), fleet.definition(&environment, &apps))
            };
            define(&json!([]), &["unplaced"])?;
            fleet.run(&["apply", "production"]).await?;
            let process = "app:unplaced/process:serve".parse::<Address>()?;
            let released = fleet.store.read(&production).await?;
            let on = released.record(&process).into_iter().flat_map(Record::requests).filter_map(|request| request.work.get("on")).collect::<Vec<_>>();
            let (away, near): (Vec<_>, Vec<_>) = machines.into_iter().partition(|(name, _)| on.iter().any(|on| on.get(format!("machine:{name}")).is_some()));
            let ([(_, away)], [(name, near)]) = (&*away, &*near) else { return Err(format!("one of two machines runs {process}: {on:?}").into()) };
            define(&json!([{ "workload": "app:beside/process:serve", "on": format!("machine:{name}") }]), &["unplaced", "beside"])?;
            fleet.run(&["apply", "production", "app:beside"]).await?;
            let before = fleet.store.read(&production).await?;

            away.docker.api().kill_container(&away.container, None).await?;
            timeout(WITHIN, away.docker.wait_exit(&away.container, None)).await??;
            zirbana_docker_tests::docker(&["rm", "--force", &web.project.container_name("app.beside.serve.1")], "")?;
            fleet.install(near, &name.parse()?).await?;
            let is_over = async || -> Result<bool, Box<dyn Error>> { Ok(web.running().await?.contains_key("app.beside.serve.1") && fleet.store.inspect(&production).await?.holders.is_empty()) };
            every_second(is_over).await.map_err(|error| format!("the repair did not end: {error}\n{}", fleet.journal(near)))?;

            let after = fleet.store.read(&production).await?;
            for address in [process, "app:unplaced/release".parse()?] {
                assert_eq!(after.record(&address), before.record(&address), "{address} after the repair on {name}");
            }
            fleet.run(&["controller", "remove", "production", &format!("machine:{name}")]).await?;
            Ok::<_, Box<dyn Error>>(())
        })
        .await
}

#[tokio::test]
async fn a_scheduled_command_that_cannot_start_delays_no_other() -> Result<(), Box<dyn Error>> {
    let (web, state, key) = (Machine::with_engine("calendar").await?, SharedServer::of_this_run()?, StateKey::generate());
    state
        .with_database("calendars", async |database| {
            let fleet = Fleet::new(&web, &web, (&state, database), &key).await?;
            let days = 3;
            let month = TimeZone::UTC.to_datetime(Timestamp::now()).date().checked_sub(1.months())?;
            let first = format!("{}-{:02}-01T00:00[UTC]", month.year(), month.month()).parse::<ZonedDateTime>()?.timestamp();
            let schedule = json!({ "cron": format!("0 2 1-{days} {} *", month.month()), "missed": "all", "overlap": "queue" });
            let command = json!({ "entry": ["true"], "run": { "schedule": schedule } });
            let apps = [app("web", &json!({}), &json!({ "export": command, "settle": command }))];
            fs_err::write(web.runner.path().join("backend.ts"), fleet.definition(&json!({ "machines": [web.named("machine:web")] }), &apps))?;
            fleet.run(&["apply", "production"]).await?;
            register(&fleet.store, first).await?;
            let creating = Arc::new(Line::new(Fault::Held, 0));
            web.through(&creating, |_, uri| uri.path().ends_with("/containers/create"))?;
            fleet.install(&web, &literal!(Name, "web")).await?;
            timeout(WITHIN, creating.intercepted_request()).await?;
            let is_finished = async |process: &str| -> Result<bool, Box<dyn Error>> {
                let runs = runs(&fleet, &format!("app:web/process:{process}")).await?;
                Ok(runs.len() == days && runs.iter().all(|status| matches!(status, workloads::Status::Exited { code: Some(0), .. })))
            };
            let finished = every_second(async || Ok(is_finished("export").await? || is_finished("settle").await?)).await;
            creating.release();
            finished.map_err(|error| format!("neither command ran {days} times while Docker kept the other from starting: {error}\n{}", fleet.journal(&web)))?;
            fleet.run(&["controller", "remove", "production", "machine:web"]).await?;
            Ok::<_, Box<dyn Error>>(())
        })
        .await
}

#[tokio::test]
async fn a_standby_finishes_the_handed_off_release_after_leader_loss() -> Result<(), Box<dyn Error>> {
    let (edge, web) = tokio::join!(Machine::start("leader"), Machine::start("standby"));
    let (edge, web, state, key) = (edge?, web?, SharedServer::of_this_run()?, StateKey::generate());
    state
        .with_database("handoff", async |database| {
            let fleet = Fleet::new(&edge, &web, (&state, database), &key).await?;
            let (leader, standby) = (literal!(Name, "edge"), literal!(Name, "web"));
            let runner = web.runner.path().join("backend.ts");
            fs_err::write(&runner, fleet.definition(&json!({ "machines": [edge.named("machine:edge"), web.named("machine:web")] }), &[]))?;
            fleet.install(&edge, &leader).await?;
            fleet.install(&web, &standby).await?;

            let release = |word: &str| {
                let processes = json!({ "migrate": { "entry": ["true"], "run": "release" }, "serve": unrouted(word) });
                fleet.definition(&json!({ "machines": [web.named("machine:web")] }), &[app("web", &json!({}), &processes)])
            };
            let checkout = web.author.path().join("backend.ts");
            let submitted = unique("submitted");
            fs_err::write(&checkout, release(&submitted))?;
            let waiting = Arc::new(Line::new(Fault::Held, 0));
            web.through(&waiting, |_, uri| uri.path().ends_with("/wait"))?;
            let mut handoff = web.engine(&["apply", "production", "--handoff", "--json"]);
            let receipt: RunHandle = read(succeeded(timeout(WITHIN, handoff.envs(fleet.access).output()).await??)?.as_bytes())?;
            fs_err::remove_file(checkout)?;
            fs_err::write(runner, release(&unique("edited")))?;
            let mut observer = web.elsewhere(&["run", "follow", &receipt.id.to_string(), receipt.environment.as_ref(), "--json"]);
            let mut following = pin!(observer.envs(fleet.access).output());
            let mut held_by = async |line: &Line, machine: &Machine, name: &Name| -> Result<Snapshot, Box<dyn Error>> {
                let early = timeout(WITHIN, line.until_killed(&mut following)).await?;
                assert_matches!(early, None, "{receipt} ended before {name} reached Docker");
                let status = fleet.status().await?;
                assert_eq!(status.leader.as_ref(), Some(name), "{status:?}");
                let (held, elected, host) = tokio::join!(fleet.store.inspect(&receipt.environment), fleet.leadership.inspect::<String, ()>(), machine.docker.container(&machine.container));
                let hostname = host?.and_then(|host| host.config?.hostname).ok_or("missing controller hostname")?;
                assert_matches!(elected?.claims.as_slice(), [(owner, _)] if owner.host == hostname && owner.command == name.as_ref(), "{receipt} on {name} ({hostname})");
                let held = held?;
                assert_matches!(held.holders.as_slice(), [owner] if owner.host == hostname, "{receipt} on {name} ({hostname})");
                held.snapshot.ok_or_else(|| format!("{receipt} has no deployment on {name}").into())
            };
            let interrupted = held_by(&waiting, &edge, &leader).await?;
            let pending = interrupted.pending().ok_or("no pending release during migration")?;
            let task = "app:web/process:migrate".parse::<Address>()?;
            let migration = interrupted.record(&task).and_then(Record::open).ok_or("no migration request during the Docker wait")?;
            edge.docker.api().kill_container(&edge.container, None).await?;
            let exit = timeout(WITHIN, edge.docker.wait_exit(&edge.container, None)).await??;
            assert_ne!(exit.status, 0, "{leader} exited cleanly during {receipt}");
            waiting.release();

            let serving = Arc::new(Line::new(Fault::Held, 0));
            let replica = "app.web.serve.1";
            web.through(&serving, move |_, uri| uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(replica)))?;
            let takeover = held_by(&serving, &web, &standby).await?;
            serving.release();
            let settled = takeover.record(&task).and_then(Record::basis);
            assert_eq!((takeover.pending(), settled), (Some(pending), Some(migration.id)), "{receipt}");

            let report: RunReport = read(succeeded(timeout(WITHIN, following).await??)?.as_bytes())?;
            assert_eq!((report.run.id, &report.run.environment), (receipt.id, &receipt.environment));
            assert_matches!(&report.status, RunState::Succeeded { .. }, "{report:?}");
            let resumed = report.events.iter().filter(|event| event.address == task && event.attempt > 1).find_map(|event| match event.phase {
                Phase::Started { request, resumed: true } => Some(request),
                _ => None,
            });
            assert_eq!(resumed, Some(migration.id), "{report:?}");
            let completed = fleet.store.read(&receipt.environment).await?;
            assert_eq!((completed.applied(), completed.pending()), (Some(pending), None), "{receipt}");
            let command = ExecConfig { cmd: Some(["cat", "/www/index.html"].map(str::to_owned).into()), ..ExecConfig::default() };
            let page = web.docker.output(&web.project.container_name(replica), command).await?;
            assert_eq!(page, submitted.as_bytes(), "{receipt}");
            fleet.run(&["controller", "remove", "production", "machine:web"]).await?;
            Ok::<_, Box<dyn Error>>(())
        })
        .await
}

#[tokio::test]
async fn a_leader_keeps_its_claim_while_the_store_does_not_answer_for_half_a_minute() -> Result<(), Box<dyn Error>> {
    const OUTAGE: Duration = Duration::from_secs(32);
    const RENEWAL: &str = "SELECT count(*) = 1 FROM state_records WHERE key LIKE '%/leadership/claims/%/held' AND modified > clock_timestamp() - interval '2 seconds'";
    let (web, state, key) = (Machine::start("outage").await?, SharedServer::of_this_run()?, StateKey::generate());
    state
        .with_database("outage", async |database| {
            let (fleet, records) = (Fleet::new(&web, &web, (&state, database), &key).await?, state.login(database));
            fs_err::write(web.runner.path().join("backend.ts"), fleet.definition(&json!({ "machines": [web.named("machine:web")] }), &[]))?;
            fleet.install(&web, &literal!(Name, "web")).await?;
            let leaders = async || Ok::<_, Box<dyn Error>>(fleet.leadership.inspect::<String, ()>().await?.claims);
            let is_renewed = async || -> Result<bool, Box<dyn Error>> { Ok(sqlx::query_scalar(RENEWAL).fetch_one(&mut PgConnection::connect_with(&records).await?).await?) };
            let elected = leaders().await?;
            every_second(&is_renewed).await?;

            let mut connection = PgConnection::connect_with(&records).await?;
            let mut outage = connection.begin().await?;
            sqlx::query("LOCK TABLE state_records").execute(&mut *outage).await?;
            sleep(OUTAGE).await;
            outage.rollback().await?;

            every_second(&is_renewed).await?;
            assert_eq!(leaders().await?, elected, "{}", fleet.journal(&web));
            fleet.run(&["controller", "remove", "production", "machine:web"]).await?;
            Ok::<_, Box<dyn Error>>(())
        })
        .await
}

#[tokio::test]
async fn a_leader_that_deploys_keeps_the_heartbeat_of_its_environment() -> Result<(), Box<dyn Error>> {
    let (web, state, key) = (Machine::with_engine("busy").await?, SharedServer::of_this_run()?, StateKey::generate());
    let (pings, mut heartbeat) = watch::channel(());
    let endpoint = get(async || ()).post(async move || pings.send_replace(()));
    let (url, _receiver) = served(Router::new().route("/", endpoint)).await?;
    let environment = json!({
        "machines": [web.named("machine:web")], "collection": { "every": "3s" }, "monitoring": { "heartbeat": { "endpoint": url, "every": "200ms" } }
    });
    state
        .with_database("busy", async |database| {
            let (fleet, checkout) = (Fleet::new(&web, &web, (&state, database), &key).await?, web.runner.path().join("backend.ts"));
            fs_err::write(&checkout, fleet.definition(&environment, &[]))?;
            fleet.run(&["apply", "production"]).await?;
            fleet.install(&web, &literal!(Name, "web")).await?;

            let migration = json!({ "migrate": { "entry": ["sleep", "infinity"], "run": "release" } });
            fs_err::write(&checkout, fleet.definition(&environment, &[app("web", &json!({}), &migration)]))?;
            let receipt: RunHandle = read(fleet.run(&["apply", "production", "--handoff", "--json"]).await?.as_bytes())?;
            let is_migrating = async || -> Result<bool, Box<dyn Error>> { Ok(web.running().await?.keys().any(|unit| unit.starts_with("app.web.migrate"))) };
            let failed = |phase: &str, error: Box<dyn Error>| format!("{phase}: {error}\n{}", fleet.journal(&web));
            every_second(&is_migrating).await.map_err(|error| failed("the migration of the handed-off release", error))?;
            web.exec(&["systemctl", "restart", &format!("{RESOURCE_PREFIX}controller-{}.service", web.project)])?;
            every_second(async || Ok(fleet.status().await?.leader.is_some())).await.map_err(|error| failed("the leader after a restart", error))?;
            let resumed = Timestamp::now().to_string();
            let has_reported = async || -> Result<bool, Box<dyn Error>> {
                let workers: Page<StoredSeries> = read(query(&web, &["series", "--metric", "monitoring.success", "--since", &resumed]).await?.as_bytes())?;
                Ok(workers.records.iter().filter_map(|series| series.attributes.get("monitoring.worker")?.as_str()).any(|worker| worker.starts_with("controller:")))
            };
            every_second(has_reported).await.map_err(|error| failed("the first report of the leader", error))?;

            heartbeat.mark_unchanged();
            timeout(WITHIN, heartbeat.changed()).await.map_err(|error| format!("no heartbeat during {receipt}: {error}\n{}", fleet.journal(&web)))??;
            assert!(is_migrating().await?, "{receipt} still runs its migration");
            for action in ["cancel", "follow"] {
                fleet.run(&["run", action, &receipt.id.to_string(), "production"]).await?;
            }
            fleet.run(&["controller", "remove", "production", "machine:web"]).await?;
            Ok::<_, Box<dyn Error>>(())
        })
        .await
}
