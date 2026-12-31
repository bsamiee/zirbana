use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};

use secrecy::ExposeSecret;
use sysexits::ExitCode;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{ResourceKind, Visibility, instance, kv, route};
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::inspection::Recovery;
use zirbana_deployment::plan::drift;
use zirbana_docker_tests::{Call, Outage};
use zirbana_faults::{Fault, Pause};
use zirbana_valkey::ADMINISTRATOR;

use crate::support::Invocation;
use crate::support::deployment::{APPLY, Deployment, HOST};
use crate::support::fixtures::eventually;
use crate::support::programs::{idle_container, idle_daemon, site, unrouted};
use crate::support::services::administrator;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn drifted(report: drift::Report) -> BTreeMap<String, [Reading; 3]> {
    let differences = report.differences.into_iter().flat_map(|(address, fields)| fields.into_iter().filter(Field::is_drifted).map(move |field| (format!("{address} {}", field.name), field)));
    differences.map(|(name, field)| (name, [field.declared, field.recorded, field.observed])).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn what_a_hand_changed_is_reported_and_put_right_and_a_power_loss_changes_nothing() -> Outcome {
    const MEMORY: u64 = 512 << 20;
    const REWRITE: &str = r#"sed -i 's/^REGION=.*/REGION="west"/' "$(systemctl show --property=EnvironmentFiles --value "$1" | cut -d ' ' -f 1)""#;
    let shop = Deployment::start("drift").await?;
    let [web] = &shop.machines;
    let within = |region: &str| {
        let app = unrouted("web", "ready").resources("keys", kv());
        let production = shop.production().instances(instance(ResourceKind::Kv, "store").serves(&app)).daemons([idle_daemon("agent"), idle_daemon("relay").env("REGION", region)]);
        shop.backend().apps(&app).environments(production)
    };
    shop.deploy(&within("east")).await?;

    let (state, store, agent) = (shop.state().await?, web.copy("instance:store").await?, shop.unit("agent"));
    let login = format!("REDISCLI_AUTH={}", administrator(state.services.instances.get(&literal!(Name, "store")).ok_or("no key-value server is recorded")?)?.expose_secret());
    let client = ["docker", "exec", "--env", login.as_str(), store.as_str(), "valkey-cli", "-e", "--raw", "--user", ADMINISTRATOR, "CONFIG"];
    let configure = |words: &[&str]| web.exec(&[&client[..], words].concat());
    let limit = configure(&["GET", "maxmemory"])?.lines().last().ok_or("the server states no limit")?.parse::<u64>()?;
    let reduced = limit / 4;
    configure(&["SET", "maxmemory", &reduced.to_string()])?;
    web.exec(&["docker", "update", "--memory", &MEMORY.to_string(), "--memory-swap", &MEMORY.to_string(), &store])?;
    web.exec(&["systemctl", "stop", &agent])?;
    web.exec(&["sh", "-ec", REWRITE, "sh", &shop.unit("relay")])?;
    shop.declare(&within("west"))?;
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
    assert_eq!((web.state_of(&agent, "ActiveState")?.as_str(), drifted(shop.drift().await?)), ("active", BTreeMap::new()));

    let repaired = web.components().await?;
    web.interrupt(Outage::PowerLoss).await?.end().await?;
    eventually(async || {
        let (returned, differences) = (web.components().await?, drifted(shop.drift().await?));
        (returned == repaired && differences.is_empty()).ok_or_else(|| format!("after the power loss {returned:?} run in place of {repaired:?}, with {differences:?}").into())
    })
    .await
}

#[tokio::test]
async fn a_release_that_was_killed_or_lost_its_docker_is_named_by_a_repair_that_creates_nothing_and_finished_by_the_next_apply() -> Outcome {
    let shop = Deployment::start("repair").await?;
    let ([web], release) = (&shop.machines, "app:web/release".parse::<Address>()?);
    let serving = |word: &str| {
        let page = site("web", word);
        let production = shop.with_entrance(web).routes(route(&page).visibility(Visibility::Private)).containers(idle_container("beside").env("VERSION", word));
        shop.backend().apps(&page).environments(production)
    };
    let finish = async |claims: &[&str], version: &str| -> Outcome {
        web.served(HOST).await?;
        assert_eq!(shop.unlock().await?, claims, "the claims that were left");
        let ((exit, repaired), changes) = web.changes(shop.engine(&["state", "repair", "production"]).answered::<Recovery>()).await?;
        let unsettled = repaired.resources.iter().filter_map(|(address, settlement)| settlement.is_open().then_some(address)).collect::<Vec<_>>();
        assert_eq!((exit == ExitCode::Ok, repaired.pending.is_some(), unsettled), (false, true, vec![&release]), "the release, and nothing else, is left to the next apply: {repaired:?}");
        assert!(!changes.iter().any(|event| event.starts_with("create ")), "a repair creates no container: {changes:?}");
        web.served(HOST).await?;

        let applied = shop.apply().await?;
        assert_eq!((&applied.outcome.release, applied.failures(), applied.withheld()), (&repaired.pending, Vec::new(), BTreeSet::new()), "the next apply finishes the release the repair named");
        let running = web.running().await?;
        assert_eq!((web.served(HOST).await?.as_str(), running.len()), (version, 3), "one copy, the container beside it and the proxy run: {running:?}");
        Ok(())
    };
    shop.deploy(&serving("first")).await?;

    shop.declare(&serving("second"))?;
    web.kill_worker(&mut shop.engine(APPLY), &Fault::CrashAfter.at(0), Call::is_upload).await?;
    finish(&["apply production", "run app:web/process:web"], "second").await?;

    shop.declare(&serving("third"))?;
    let held = web.hold(&mut shop.engine(APPLY), Pause::after(0), Call::is_upload).await?;
    let outage = web.without_docker()?;
    let report = held.report().await?;
    assert!(!report.failures().is_empty(), "the run ended without Docker and reports no failure: {report:?}");
    drop(outage);
    finish(&[], "third").await
}
