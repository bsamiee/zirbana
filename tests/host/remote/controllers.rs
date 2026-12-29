use core::assert_matches;
use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use std::sync::Arc;

use bollard::models::ExecConfig;
use itertools::Itertools;
use object_store::path::Path;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tokio::time::{MissedTickBehavior, interval, timeout};
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_deployment::accounts::credentials::ROOT_KEY;
use zirbana_deployment::controller::Status;
use zirbana_deployment::host::paths::RESOURCE_PREFIX;
use zirbana_deployment::requests::Phase;
use zirbana_deployment::runs::{RunHandle, RunReport, RunState};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_faults::{Fault, Line};
use zirbana_provisioning::record::Record;
use zirbana_state::{Environment, Postgres, StateKey};

use crate::support::machine::{Machine, WITHIN, app, unrouted};
use crate::support::shared::{PASSWORD, postgres};
use crate::support::{succeeded, unique};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_standby_finishes_the_handed_off_release_after_leader_loss() -> Result<(), Box<dyn Error>> {
    let (edge, web, state) = tokio::join!(Machine::start("leader"), Machine::start("standby"), postgres());
    let (edge, web, state) = (edge?, web?, state?);
    state
        .with_database("handoff", async |database| {
            let key = StateKey::generate();
            let shared = Postgres::open(state.login(database)).await?;
            let store = ClaimStore::new(shared.clone(), &web.backend, Some(key.expose_secret().parse()?));
            let controllers = Path::from(web.backend.as_ref()).join("production").join("controllers");
            let leadership = Environment { root: controllers.clone().join("leadership"), store: Arc::new(shared), .. };
            let reports = controllers.join("heartbeats");
            let access = [("PGPASSWORD", PASSWORD), (ROOT_KEY, key.expose_secret()), ("ZIRBANA_MACHINE_EDGE_KEY", edge.key.as_str()), ("ZIRBANA_MACHINE_WEB_KEY", web.key.as_str())];
            let variables = access.into_iter().format_with("", |(name, value), out| out(&format_args!("{name}='{value}'\n"))).to_string();
            let credentials = "relay/controller.env";
            let run = async |arguments: &[&str]| succeeded(timeout(WITHIN, web.elsewhere(arguments).envs(access).output()).await??);
            let status = async || -> Result<Status, Box<dyn Error>> { Ok(read(run(&["controller", "status", "production", "--json"]).await?.as_bytes())?) };
            let (leader, standby) = (literal!(Name, "edge"), literal!(Name, "web"));
            let install = async |machine: &Machine, name: &Name| -> Result<(), Box<dyn Error>> {
                fs_err::write(machine.path(credentials), &variables)?;
                let installed = run(&["controller", "install", "production", &format!("machine:{name}"), "--credentials", &format!("/srv/{credentials}"), "--json"]).await?;
                let fleet: Status = read(installed.as_bytes())?;
                let ready = timeout(WITHIN, async {
                    let mut clock = interval(Duration::from_secs(1));
                    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    clock.reset();
                    while leadership.inspect::<String, ()>().await?.claims.is_empty() || leadership.store.list(&reports).await?.len() < fleet.machines.len() {
                        clock.tick().await;
                    }
                    Ok::<_, Box<dyn Error>>(())
                })
                .await;
                match ready {
                    Ok(result) => result,
                    Err(error) => {
                        let unit = format!("{RESOURCE_PREFIX}controller-{}.service", web.project);
                        let journal = machine.exec(&["journalctl", "--no-pager", "-n", "30", "-u", &unit]).unwrap_or_else(|failure| failure.to_string());
                        let live = status().await;
                        Err(format!("waiting for {name}: {error}, {live:?}\n{journal}").into())
                    }
                }
            };
            let definition = |machines: &[Value], apps: &[Value]| {
                let document = json!({
                    "schema": env!("CARGO_PKG_VERSION"), "backend": web.backend, "apps": apps,
                    "state": { "postgresStore": { "url": format!("postgresql://postgres@127.0.0.1:{}/{database}", state.port) } },
                    "environments": [{ "id": "environment:production", "machines": machines }]
                });
                format!("export default {document};\n")
            };
            let runner = web.runner.path().join("backend.ts");
            fs_err::write(&runner, definition(&[edge.named("machine:edge"), web.named("machine:web")], &[]))?;
            install(&edge, &leader).await?;
            install(&web, &standby).await?;

            let release = |word: &str| {
                let processes = json!({ "migrate": { "entry": ["true"], "run": "release" }, "serve": unrouted(word) });
                definition(&[web.named("machine:web")], &[app("web", &json!({}), &processes)])
            };
            let checkout = web.author.path().join("backend.ts");
            let submitted = unique("submitted");
            fs_err::write(&checkout, release(&submitted))?;
            let waiting = Arc::new(Line::new(Fault::Held, 0));
            web.through(&waiting, |_, uri| uri.path().ends_with("/wait"))?;
            let mut handoff = web.engine(&["apply", "production", "--handoff", "--json"]);
            let receipt: RunHandle = read(succeeded(timeout(WITHIN, handoff.envs(access).output()).await??)?.as_bytes())?;
            fs_err::remove_file(checkout)?;
            fs_err::write(runner, release(&unique("edited")))?;
            let mut observer = web.elsewhere(&["run", "follow", &receipt.id.to_string(), receipt.environment.as_ref(), "--json"]);
            let mut following = pin!(observer.envs(access).output());
            let mut held_by = async |line: &Line, machine: &Machine, name: &Name| -> Result<Snapshot, Box<dyn Error>> {
                let early = timeout(WITHIN, line.until_killed(&mut following)).await?;
                assert_matches!(early, None, "{receipt} ended before {name} reached Docker");
                let fleet = status().await?;
                assert_eq!(fleet.leader.as_ref(), Some(name), "{fleet:?}");
                let (held, elected, host) = tokio::join!(store.inspect(&receipt.environment), leadership.inspect::<String, ()>(), machine.docker.container(&machine.container));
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
            let completed = store.read(&receipt.environment).await?;
            assert_eq!((completed.applied(), completed.pending()), (Some(pending), None), "{receipt}");
            let command = ExecConfig { cmd: Some(["cat", "/www/index.html"].map(str::to_owned).into()), ..ExecConfig::default() };
            let page = web.docker.output(&web.project.container_name(replica), command).await?;
            assert_eq!(page, submitted.as_bytes(), "{receipt}");
            run(&["controller", "remove", "production", "machine:web"]).await?;
            Ok::<_, Box<dyn Error>>(())
        })
        .await
}
