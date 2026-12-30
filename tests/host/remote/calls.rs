use std::collections::BTreeSet;

use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::reference::{Address, Segment};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::changes::comparison::Field;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, answering, app, eventually};
use crate::support::machines::Machine;

// --- [VALUES] --------------------------------------------------------------------------

const CALL: &str = "app:web/process:call";

const GRIND: &str = "app:mill/process:grind";

const LOG: &str = "/tmp/calls";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn caller(machine: &Machine) -> Outcome<String> {
    let process = CALL.parse::<Address>()?;
    let running = machine.components().await?.into_iter().find(|(address, _)| process.contains(address));
    Ok(running.ok_or_else(|| format!("{CALL} does not run on {}", machine.name()))?.1)
}

async fn answers(machine: &Machine, caller: &str) -> Outcome<Vec<String>> { Ok(machine.read(caller, LOG).await?.lines().map(str::to_owned).collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_program_calls_a_process_at_one_address_while_it_is_released_grows_and_moves_between_machines() -> Outcome {
    const CALLS: &str = r#"while :; do
        word=$(wget -qO- -T 5 "$ZIRBANA_MILL_URL" 2>&1) && echo "$word" >>"$0" || echo "failed: $word" >>"$0"
        sleep 0.1
    done"#;
    let shop = Deployment::on("calls", ["web", "data"]).await?;
    let [web, _] = &shop.machines;
    let calling = json!({ "call": { "entry": ["sh", "-c", CALLS, LOG], "keep": { "stop": { "signal": "KILL" } } } });
    let calling = app("web", &json!({ "mill": { "process": GRIND } }), &calling);
    let define = |word: &str, place: Value| {
        let place = [json!({ "workload": CALL, "on": "machine:web" }), with(json!({ "workload": GRIND }), &place)];
        shop.define(&json!([calling, app("mill", &json!({}), &json!({ "grind": answering(word) }))]), &json!({ "networks": shop.networks(), "place": place }))
    };
    define("first", json!({ "on": "machine:data" }))?;
    shop.converge().await?;
    let program = caller(web).await?;
    let hears = async |word: &str| {
        let last = async || {
            let heard = answers(web, &program).await?;
            Ok((heard.last().map(String::as_str) == Some(word)).ok_or_else(|| format!("no answer {word:?}: {heard:?}"))?)
        };
        eventually(last).await
    };
    hears("first").await?;
    let begun = answers(web, &program).await?.len();

    for (step, word, place) in [
        ("a release with a copy on each machine", "second", json!({ "on": ["machine:web", "machine:data"], "replicas": "each" })),
        ("a move to the machine of the caller", "third", json!({ "on": "machine:web" })),
        ("a move away from it", "fourth", json!({ "on": "machine:data" })),
    ] {
        define(word, place)?;
        shop.converge().await?;
        hears(word).await.map_err(|error| format!("after {step}: {error}"))?;
        assert_eq!(caller(web).await?, program, "the program starts again after {step}, so its address changed");
    }
    let answered = answers(web, &program).await?.split_off(begun).into_iter().dedup_with_count().collect::<Vec<_>>();
    let heard = answered.iter().map(|(_, word)| word.as_str()).collect::<BTreeSet<_>>();
    assert_eq!(heard, BTreeSet::from(["first", "second", "third", "fourth"]), "what the calls got from the first release on: {answered:?}");

    let (_, proxy) = web.components().await?.into_iter().find(|(address, _)| matches!(address.root(), Segment::Instance(_))).ok_or("no proxy runs beside the program")?;
    web.run(&proxy, &["sh", "-c", "rm /etc/traefik/dynamic/app_mill.*"]).await?;
    let changed = GRIND.parse::<Address>()?.child(Segment::Ingress);
    let drifts = async || {
        let report = shop.drift().await?;
        let found = report.differences.iter().find(|difference| difference.address == changed && difference.fields.iter().any(Field::is_drifted)).and_then(|difference| difference.subject.clone());
        Ok(found.ok_or_else(|| format!("nobody names the route that is gone: {report}"))?)
    };
    let subject = eventually(drifts).await?;
    assert!(subject.starts_with("machine:web/services/"), "the machine and the proxy of the route: {subject}");
    shop.converge().await?;
    hears("fourth").await.map_err(|error| format!("after an apply put the route back: {error}"))?;
    Ok(())
}
