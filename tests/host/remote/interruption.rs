use core::error::Error;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use hyper::{Method, Uri};
use serde_json::{Value, json};
use zirbana_faults::{Broken, Fault, Line, sweep};

use crate::support::machine::{Machine, answering, app, unrouted, with};
use crate::support::unique;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn changes_the_release(method: &Method, uri: &Uri) -> bool {
    let is_named = uri.query().is_some_and(|query| query.starts_with("name="));
    *method != Method::GET && (is_named || uri.path().contains("/networks/") || ["/archive", "/stop", "/update"].iter().any(|change| uri.path().ends_with(change)))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_release_killed_after_any_change_keeps_answering_and_the_next_apply_finishes_it() -> Result<(), Broken<Box<dyn Error>>> {
    let environment = |machine: &Machine| with(machine.routed("app:web/process:serve"), &json!({ "place": [{ "workload": "app:web/process:serve", "on": "machine:web" }] }));
    let version = |word: &str| -> Value { json!([app("web", &json!({}), &json!({ "serve": answering(word), "migrate": { "entry": ["true"], "run": "release" } }))]) };
    let idle = Mutex::new(Vec::<(Machine, String)>::new());
    sweep(Fault::KilledAfter, 4, async |line: &Arc<Line>| {
        let held = idle.lock().pop();
        let (machine, former) = match held {
            Some(held) => held,
            None => {
                let (machine, first) = (Machine::start("cut").await?, unique("version"));
                machine.define(&version(&first), &environment(&machine))?;
                machine.converge().await?;
                (machine, first)
            }
        };
        let next = unique("version");
        machine.define(&version(&next), &environment(&machine))?;
        machine.through(line, changes_the_release)?;
        drop(line.until_killed(machine.engine(&["apply", "production"]).output()).await);
        let during = machine.served("example.org").await?;
        assert!([&former, &next].contains(&&during), "the route answers {during:?} after the kill");
        let (state, surviving) = (machine.state().await?, machine.running().await?);
        let recorded =
            state.record(&"app:web/release".parse()?).and_then(|record| record.outputs()?.values.get("release")).map(|released| released["containers"].to_string()).ok_or("no release is recorded")?;
        assert!(surviving.values().any(|id| recorded.contains(id.as_str())), "the record names {recorded}, and these run after the kill: {surviving:?}");

        machine.reconnect()?;
        machine.converge().await?;
        let running = machine.running().await?;
        assert_eq!((machine.served("example.org").await?, running.keys().map(String::as_str).collect::<Vec<_>>()), (next.clone(), vec!["app.web.serve.1", "ingress.proxy"]));
        idle.lock().push((machine, next));
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn another_release_moves_the_route_of_an_interrupted_one_and_the_proxy_goes_with_the_last_route() -> Result<(), Box<dyn Error>> {
    let (machine, line) = (Machine::start("moved").await?, Arc::new(Line::new(Fault::KilledAfter, 0)));
    let serving = |serve: Value| json!([app("web", &json!({}), &json!({ "serve": serve }))]);
    let routes = machine.routed("app:web/process:serve");
    machine.define(&serving(answering("first")), &routes)?;
    machine.converge().await?;

    machine.define(&serving(answering("second")), &routes)?;
    machine.through(&line, |_, uri| uri.path().ends_with("/archive"))?;
    let ended = line.until_killed(machine.engine(&["apply", "production"]).output()).await;
    assert!(ended.is_none(), "the run ends before it switches the route: {ended:?}");
    machine.reconnect()?;
    machine.define(&serving(answering("third")), &routes)?;
    machine.converge().await?;
    let running = machine.running().await?;
    assert_eq!((machine.served("example.org").await?.as_str(), running.keys().map(String::as_str).collect::<Vec<_>>()), ("third", vec!["app.web.serve.1", "app.web.serve.2", "ingress.proxy"]));

    machine.define(&serving(unrouted("third")), &json!({}))?;
    machine.converge().await?;
    let left = (machine.running().await?.into_keys().collect::<Vec<_>>(), machine.docker.volume(&machine.project.container_name("ingress.proxy.state")).await?);
    assert_eq!(left, (vec!["app.web.serve.1".to_owned()], None), "containers, and the certificates of the proxy");
    Ok(())
}
