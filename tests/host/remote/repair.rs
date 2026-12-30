use core::assert_matches;
use core::error::Error;
use core::pin::pin;
use std::collections::BTreeMap;
use std::io;
use std::process::Output;

use rstest::rstest;
use rustix::process::Signal;
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_deployment::changes::comparison::{Difference, Field, Reading};
use zirbana_deployment::inspection::RepairReport;
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::plan::drift;
use zirbana_docker_tests::Outage;
use zirbana_faults::{Fault, Pause};
use zirbana_placement::catalog::Generated;
use zirbana_state::Holder;
use zirbana_valkey::ADMINISTRATOR;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, WITHIN, answering, app, eventually, unrouted};
use crate::support::machines::{creates_a_network, writes_the_routes};
use crate::support::services::secret;
use crate::support::{BUSYBOX, interrupt_worker};

// --- [VALUES] --------------------------------------------------------------------------

const APPLY: [&str; 2] = ["apply", "production"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Ending {
    Killed,
    WithoutDocker,
}

#[derive(Deserialize)]
struct Unlocked {
    removed: Vec<Holder>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn release(shop: &Deployment, word: &str) -> io::Result<()> {
    let beside = json!({ "id": "container:beside", "image": BUSYBOX, "command": ["sleep", "infinity"], "env": { "VERSION": word }, "keep": { "stop": { "signal": "KILL" } } });
    let environment = json!({ "containers": [beside], "place": [{ "workload": "app:web/process:serve", "on": "machine:web" }] });
    shop.define(&json!([app("web", &json!({}), &json!({ "serve": answering(word) }))]), &with(shop.routed("app:web/process:serve"), &environment))
}

async fn answered<T: DeserializeOwned>(mut command: Command) -> Result<(bool, T), Box<dyn Error>> {
    let Output { status, stdout, stderr } = timeout(WITHIN, command.output()).await??;
    let answer = zirbana::decoding::read(&stdout).map_err(|error| format!("{status}, {error}: {}{}", String::from_utf8_lossy(&stderr), String::from_utf8_lossy(&stdout)))?;
    Ok((status.success(), answer))
}

fn drifted(report: drift::Report) -> BTreeMap<String, [Reading; 3]> {
    let fields =
        report.differences.into_iter().flat_map(|Difference { address, fields, .. }| fields.into_iter().filter(Field::is_drifted).map(move |field| (format!("{address} {}", field.name), field)));
    fields.map(|(name, Field { declared, recorded, observed, .. })| (name, [declared, recorded, observed])).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn what_a_hand_changed_is_reported_and_put_right_and_a_power_loss_changes_nothing() -> Result<(), Box<dyn Error>> {
    const MEMORY: u64 = 512 << 20;
    const REWRITE: &str = r#"sed -i 's/^REGION=.*/REGION="west"/' "$(systemctl show --property=EnvironmentFiles --value "$1" | cut -d ' ' -f 1)""#;
    let shop = Deployment::start("drift").await?;
    let [web] = &shop.machines;
    let define = |region: &str| {
        let command = ["tail", "-f", "/dev/null"];
        let daemons = json!([{ "id": "daemon:agent", "command": command }, { "id": "daemon:relay", "command": command, "env": { "REGION": region } }]);
        let environment = json!({ "instances": [{ "id": "instance:store", "service": "kv", "serves": ["app:web"] }], "daemons": daemons });
        shop.define(&json!([app("web", &json!({ "keys": { "kv": {} } }), &json!({ "serve": unrouted("ready") }))]), &environment)
    };
    define("east")?;
    shop.converge().await?;
    let containers = web.components().await?;

    let [agent, relay] = ["agent", "relay"].map(|daemon| format!("{}{daemon}.service", service_prefix(&shop.project)));
    let store = containers.get(&"instance:store".parse::<Address>()?).ok_or("no key-value server runs")?;
    let state = shop.state().await?;
    let login = format!("REDISCLI_AUTH={}", secret(state.services.instances.get(&literal!(Name, "store")).ok_or("no key-value server is recorded")?, Generated::Password)?.expose_secret());
    let client = ["docker", "exec", "--env", login.as_str(), store.as_str(), "valkey-cli", "-e", "--raw", "--user", ADMINISTRATOR, "CONFIG"];
    let configure = |words: &[&str]| web.exec(&[&client[..], words].concat());
    let limit = configure(&["GET", "maxmemory"])?.lines().last().ok_or("the server states no limit")?.parse::<u64>()?;
    let reduced = limit / 4;
    configure(&["SET", "maxmemory", &reduced.to_string()])?;
    web.exec(&["docker", "update", "--memory", &MEMORY.to_string(), "--memory-swap", &MEMORY.to_string(), store])?;
    web.exec(&["systemctl", "stop", &agent])?;
    web.exec(&["sh", "-ec", REWRITE, "sh", &relay])?;
    define("west")?;
    let mut edited = drifted(shop.drift().await?);
    assert_matches!(edited.remove("daemon:agent process"), Some([declared, recorded, observed]) if declared == recorded && recorded != observed, "a stopped daemon beside {edited:?}");
    let [declared, recorded] = ["declared", "recorded"].map(|value| Reading::Value(value.into()));
    let expected = [
        ("daemon:relay variable REGION", [declared.clone(), recorded, declared]),
        ("instance:store/runtime HostConfig.Memory", [Reading::Absent, Reading::Absent, Reading::Value(MEMORY.into())]),
        ("instance:store/runtime maxmemory", [limit, limit, reduced].map(|bytes| Reading::Value(bytes.into()))),
    ];
    assert_eq!(edited, BTreeMap::from(expected.map(|(field, readings)| (field.to_owned(), readings))), "an edit of the definition hides no edit on the host");

    shop.converge().await?;
    web.exec(&["systemctl", "is-active", "--quiet", &agent])?;
    assert_eq!(drifted(shop.drift().await?), BTreeMap::new());

    let repaired = web.components().await?;
    web.interrupt(Outage::PowerLoss).await?.end().await?;
    eventually(async || {
        let (returned, differences) = (web.components().await?, drifted(shop.drift().await?));
        (returned == repaired && differences.is_empty()).ok_or_else(|| format!("after the power loss {returned:?} run in place of {repaired:?}, with {differences:?}").into())
    })
    .await
}

#[tokio::test]
async fn a_kernel_profile_that_a_dead_release_installed_leaves_once_nobody_declares_it() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("profile").await?;
    let [web] = &shop.machines;
    let define = |upkeep: &Value| shop.define(&json!([app("web", &json!({}), &json!({ "serve": unrouted("ready") }))]), &json!({ "machines": [with(web.declaration(), upkeep)] }));
    define(&json!({ "upkeep": { "sysctls": { "kernel.hostname": web.name() } } }))?;
    let point = Fault::CrashBefore.at(0);
    let interception = web.intercept(&point, creates_a_network)?;
    assert!(interrupt_worker(&point, &mut shop.engine(&APPLY), Signal::KILL).await?, "the run ends once the machine is prepared");
    drop(interception);
    let profile = web.exec(&["grep", "-rlFx", &format!("kernel.hostname = {}", web.name()), "/etc/sysctl.d"])?;

    define(&json!({}))?;
    shop.converge().await?;
    web.exec(&["test", "!", "-e", &profile])?;
    Ok(())
}

#[rstest]
#[case::by_a_killed_worker(Ending::Killed)]
#[case::by_docker_going_away(Ending::WithoutDocker)]
#[tokio::test]
async fn a_release_cut_off_is_named_by_a_repair_that_creates_nothing_and_finished_by_the_next_apply(#[case] ending: Ending) -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("repair").await?;
    let ([web], unfinished) = (&shop.machines, "app:web/release".parse::<Address>()?);
    release(&shop, "former")?;
    shop.converge().await?;

    release(&shop, "next")?;
    let (faults, claims) = match ending {
        Ending::Killed => {
            let point = Fault::CrashAfter.at(0);
            let interception = web.intercept(&point, writes_the_routes)?;
            assert!(interrupt_worker(&point, &mut shop.engine(&APPLY), Signal::KILL).await?, "the run ends before it reaches {point}");
            (vec![interception], vec!["apply production", "run app:web/process:serve"])
        }
        Ending::WithoutDocker => {
            let pause = Pause::after(0);
            let interception = web.intercept(&pause.point, writes_the_routes)?;
            let mut applying = pin!(shop.apply());
            let paused = timeout(WITHIN, pause.during(&mut applying)).await??;
            let outage = web.without_docker()?;
            paused.resume();
            let report = applying.await?;
            assert!(!report.failures.is_empty(), "the run ended without Docker and reports no failure: {report:?}");
            (vec![interception, outage], Vec::new())
        }
    };
    let during = web.served("example.org").await?;
    drop(faults);

    let (is_unlocked, Unlocked { removed }) = answered(shop.engine(&["state", "unlock", "--json", "production"])).await?;
    assert_eq!((is_unlocked, removed.iter().map(|holder| holder.command.as_str()).collect::<Vec<_>>()), (true, claims), "the claims that were left");
    let ((is_settled, repaired), changes) = web.changes(answered::<RepairReport>(shop.engine(&["state", "repair", "--json", "production"]))).await?;
    let unsettled = repaired.resources.iter().filter_map(|(address, settlement)| settlement.is_open().then_some(address)).collect::<Vec<_>>();
    assert_eq!((is_settled, repaired.pending.is_some(), unsettled), (false, true, vec![&unfinished]), "the release, and nothing else, is left to the next apply: {repaired:?}");
    assert!(!changes.iter().any(|event| event.starts_with("create ")), "a repair creates no container: {changes:?}");
    let pages = [during, web.served("example.org").await?];
    assert!(pages.iter().all(|page| ["former", "next"].contains(&page.as_str())), "before and after the repair the route answers {pages:?}");

    let applied = shop.apply().await?;
    assert_eq!((applied.release, applied.failures, applied.withheld), (repaired.pending, Vec::new(), BTreeMap::new()), "the next apply finishes the release the repair named");
    let running = web.running().await?;
    assert_eq!((web.served("example.org").await?.as_str(), running.len()), ("next", 3), "one copy, the container beside it and the proxy run: {running:?}");
    Ok(())
}
