use core::assert_matches;
use core::error::Error;
use core::pin::pin;
use std::collections::BTreeMap;
use std::io;
use std::process::Output;
use std::sync::Arc;

use bollard::models::{ContainerUpdateBody, ExecConfig};
use hyper::Method;
use rstest::rstest;
use rustix::process::Signal;
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::process::Command;
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::inspection::RepairReport;
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_faults::{Fault, Line};
use zirbana_placement::catalog::Generated;
use zirbana_state::Holder;
use zirbana_valkey::ADMINISTRATOR;
use zirbana_valkey::container::{Container, Engine};

use crate::support::machine::{Machine, WITHIN, answering, app, field, unrouted, with};
use crate::support::services::secret;
use crate::support::{BUSYBOX, interrupt_worker};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Unlocked {
    removed: Vec<Holder>,
}

#[derive(Debug, Clone, Copy)]
enum Ending {
    Killed,
    WithoutDocker,
}

impl Ending {
    const fn fault(self) -> Fault {
        match self {
            Self::Killed => Fault::KilledAfter,
            Self::WithoutDocker => Fault::Dropped,
        }
    }

    const fn claims(self) -> &'static [&'static str] {
        match self {
            Self::Killed => &["apply production"],
            Self::WithoutDocker => &[],
        }
    }

    async fn leaves_open(self, machine: &Machine, line: &Line) -> Result<bool, Box<dyn Error>> {
        match self {
            Self::Killed => Ok(interrupt_worker(line, &mut machine.engine(&["apply", "production"]), Signal::KILL).await?),
            Self::WithoutDocker => {
                let mut applying = pin!(machine.apply());
                match line.until_killed(&mut applying).await {
                    Some(_) => Ok(false),
                    None => {
                        machine.disconnect()?;
                        let report = applying.await?;
                        assert!(!report.failures.is_empty(), "the run ended without Docker and reports no failure: {report:?}");
                        Ok(true)
                    }
                }
            }
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn answered<T: DeserializeOwned>(mut command: Command) -> Result<(bool, T), Box<dyn Error>> {
    let Output { status, stdout, stderr } = timeout(WITHIN, command.output()).await??;
    let answer = zirbana::decoding::read(&stdout).map_err(|error| format!("{status}, {error}: {}{}", String::from_utf8_lossy(&stderr), String::from_utf8_lossy(&stdout)))?;
    Ok((status.success(), answer))
}

fn release(machine: &Machine, word: &str) -> io::Result<()> {
    let beside = json!({ "id": "container:beside", "image": BUSYBOX, "command": ["sleep", "infinity"], "env": { "VERSION": word }, "keep": { "stop": { "signal": "KILL" } } });
    let environment = with(machine.routed("app:web/process:serve"), &json!({ "containers": [beside], "place": [{ "workload": "app:web/process:serve", "on": "machine:web" }] }));
    machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering(word) }))]), &environment)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn drift_reports_a_limit_added_to_an_unlimited_service() -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("limits").await?;
    let instance = json!({ "id": "instance:store", "service": "kv", "serves": ["app:web"] });
    let web = app("web", &json!({ "keys": { "kv": {} } }), &json!({ "serve": unrouted("ready") }));
    machine.define(&json!([web]), &json!({ "instances": [instance] }))?;
    machine.converge().await?;
    let server = machine.project.container_name("store");
    let held = machine.state().await?;
    let store = held.services.instances.get("store").ok_or("missing service record")?;
    let engine = Engine::Valkey;
    let statistics = Container { docker: &machine.docker, namespace: &machine.project.namespace, name: &server, engine }.statistics().await?;
    let original = statistics.max_memory().ok_or("missing server limit")?;
    let reduced = original / 4;
    let env = vec![format!("{}={}", Engine::PASSWORD_VARIABLE, secret(store, Generated::Password)?.expose_secret())];
    let command = [format!("{engine}-cli"), "-e".into(), "--user".into(), ADMINISTRATOR.into(), "CONFIG".into(), "SET".into(), "maxmemory".into(), reduced.to_string()];
    machine.docker.output(&server, ExecConfig { env: Some(env), cmd: Some(command.into()), ..ExecConfig::default() }).await?;
    let memory = 512_i64 << 20;
    machine.docker.api().update_container(&server, ContainerUpdateBody { memory: Some(memory), memory_swap: Some(memory), ..ContainerUpdateBody::default() }).await?;

    let report = machine.drift().await?;
    let runtime = "instance:store/runtime".parse::<Address>()?;
    let changes = report.differences.into_iter().filter(|change| change.address == runtime).flat_map(|change| change.fields).filter(Field::is_drifted);
    let limits = changes.map(|field| (field.name, (field.declared, field.recorded, field.observed))).collect::<BTreeMap<_, _>>();
    let before = Reading::Value(original.into());
    let expected = BTreeMap::from([
        ("HostConfig.Memory".to_owned(), (Reading::Absent, Reading::Absent, Reading::Value(memory.into()))),
        ("maxmemory".to_owned(), (before.clone(), before, Reading::Value(reduced.into()))),
    ]);
    assert_eq!(limits, expected, "{:?}", report.unread);
    Ok(())
}

#[tokio::test]
async fn a_withdrawn_kernel_profile_is_removed_after_preparation_loses_its_worker() -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("interrupted-upkeep").await?;
    let hostname = machine.exec(&["cat", "/proc/sys/kernel/hostname"])?;
    let upkeep = json!({ "upkeep": { "sysctls": { "kernel.hostname": hostname } } });
    let apps = json!([app("web", &json!({}), &json!({ "serve": unrouted("ready") }))]);
    machine.define(&apps, &json!({ "machines": [with(machine.named("machine:web"), &upkeep)] }))?;
    let line = Arc::new(Line::new(Fault::KilledBefore, 0));
    machine.through(&line, |method, uri| *method == Method::POST && uri.path().ends_with("/networks/create"))?;
    assert!(interrupt_worker(&line, &mut machine.engine(&["apply", "production"]), Signal::KILL).await?);
    let profile = machine.exec(&["grep", "-rlFx", &format!("kernel.hostname = {hostname}"), "/etc/sysctl.d"])?;
    machine.reconnect()?;
    machine.define(&apps, &json!({}))?;
    let report = machine.drift().await?;
    let installed = field(&report, &"machine:web/runtime".parse()?, "upkeep.sysctlProfile");
    assert_matches!(installed, Some(Field { declared: Reading::Absent, recorded: Reading::Unknown, observed: Reading::Value(_), .. }));
    machine.converge().await?;
    machine.exec(&["test", "!", "-e", &profile])?;
    Ok(())
}

#[rstest]
#[case::by_a_killed_controller(Ending::Killed)]
#[case::by_docker_going_away(Ending::WithoutDocker)]
#[tokio::test]
async fn a_release_left_open_is_named_by_a_repair_that_creates_nothing_and_finished_by_the_next_apply(#[case] ending: Ending) -> Result<(), Box<dyn Error>> {
    let (machine, line) = (Machine::with_engine("repair").await?, Arc::new(Line::new(ending.fault(), 0)));
    release(&machine, "former")?;
    machine.converge().await?;

    release(&machine, "next")?;
    machine.through(&line, |method, uri| *method == Method::PUT && uri.path().ends_with("/archive"))?;
    assert!(ending.leaves_open(&machine, &line).await?, "the run ends before it switches the route");
    let during = machine.served("example.org").await?;
    machine.reconnect()?;

    let interrupted = machine.state().await?;
    let pending = interrupted.pending().ok_or("the interrupted release has no pending revision")?;
    let release = "app:web/release".parse::<Address>()?;
    let open = interrupted.record(&release).and_then(|record| record.open()).map(|_| &release);
    let (unlocked, Unlocked { removed }) = answered(machine.engine(&["state", "unlock", "--json", "production"])).await?;
    assert_eq!((unlocked, removed.iter().map(|holder| holder.command.as_str()).collect::<Vec<_>>().as_slice()), (true, ending.claims()), "the claims that were left");
    let ((is_settled, repaired), changed) = machine.changes(answered::<RepairReport>(machine.engine(&["state", "repair", "--json", "production"]))).await?;
    let unsettled = repaired.resources.iter().filter_map(|(address, outcome)| outcome.is_err().then_some(address)).collect::<Vec<_>>();
    assert_eq!((is_settled, repaired.pending.as_ref(), unsettled.as_slice()), (false, Some(pending), open.as_slice()), "the release alone is left to the next apply: {repaired:?}");
    assert!(!changed.iter().any(|event| event.starts_with("create ")), "a repair creates no container: {changed:?}");
    let served = [during, machine.served("example.org").await?];
    assert!(served.iter().all(|word| ["former", "next"].contains(&word.as_str())), "the route answers {served:?} before and after the repair");

    let applied = machine.apply().await?;
    assert_eq!((applied.release, applied.failures, applied.withheld), (repaired.pending, Vec::new(), BTreeMap::new()), "the next apply finishes the release the repair named");
    let running = machine.running().await?;
    assert_eq!((machine.served("example.org").await?.as_str(), running.keys().map(String::as_str).collect::<Vec<_>>()), ("next", vec!["app.web.serve.1", "beside", "ingress.proxy"]));
    Ok(())
}

#[tokio::test]
async fn a_release_that_meets_a_full_disk_names_it_keeps_what_ran_and_finishes_once_there_is_room() -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("full").await?;
    let define = |seconds: &str| machine.define(&json!([]), &json!({ "daemons": [{ "id": "daemon:agent", "command": ["sleep", seconds] }] }));
    let folder = EngineHome::System.path(Location::Data).display().to_string();
    let running = || machine.exec(&["sh", "-c", &format!(r"tr '\0' '\n' < /proc/$(systemctl show --property=MainPID --value {}agent.service)/cmdline | tail -n 1", service_prefix(&machine.project))]);
    machine.exec(&["sh", "-c", &format!("mkdir -p {folder} && mount -t tmpfs -o size=256k tmpfs {folder}")])?;
    define("3601")?;
    machine.converge().await?;
    assert_eq!(running()?, "3601");

    machine.exec(&["sh", "-c", &format!("! dd if=/dev/zero of={folder}/filler bs=4k count=128 2>/dev/null")])?;
    define("3602")?;
    let report = machine.apply().await?;
    assert!(report.failures.iter().any(|failure| failure.to_ascii_lowercase().contains("no space left on device")), "no failure names the full disk: {report:?}");
    assert_eq!(running()?, "3601");

    machine.exec(&["rm", &format!("{folder}/filler")])?;
    machine.converge().await?;
    assert_eq!(running()?, "3602");
    Ok(())
}
