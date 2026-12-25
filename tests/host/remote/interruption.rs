use core::error::Error;
use core::time::Duration;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use hyper::{Method, Uri};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tokio::time::sleep;
use zirbana_faults::{Broken, Fault, Line, sweep};

use crate::support::machine::{Machine, answering, app, unrouted, with};
use crate::support::unique;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn changes_the_release(method: &Method, uri: &Uri) -> bool {
    let is_named = uri.query().is_some_and(|query| query.starts_with("name="));
    *method != Method::GET && (is_named || uri.path().contains("/networks/") || ["/archive", "/stop", "/update"].iter().any(|change| uri.path().ends_with(change)))
}

fn creates_the_second_copy(_: &Method, uri: &Uri) -> bool {
    uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".incoming.") && query.contains(".app.web.serve.2"))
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

#[tokio::test]
async fn a_release_stopped_while_one_copy_starts_returns_the_copies_that_already_moved() -> Result<(), Box<dyn Error>> {
    let (machine, line) = (Machine::start("stopped").await?, Arc::new(Line::new(Fault::Held, 0)));
    let release = |word: &str| machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering(word) }))]), &machine.routed("app:web/process:serve"));
    release("first")?;
    machine.converge().await?;
    let before = machine.running().await?;

    release("second")?;
    machine.through(&line, creates_the_second_copy)?;
    let mut applying = machine.engine(&["apply", "production"]).spawn()?;
    let pid = applying.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the engine has no process ID")?;
    let early = line.until_killed(applying.wait()).await;
    assert!(early.is_none(), "the run ends before it starts the second copy: {early:?}");
    while machine.running().await?.get("app.web.serve.1").is_none_or(|id| before.get("app.web.serve.1") == Some(id)) {
        sleep(Duration::from_millis(100)).await;
    }
    for _ in 0..2 {
        kill_process(pid, Signal::INT)?;
        sleep(Duration::from_secs(1)).await;
    }
    line.release();
    let ended = applying.wait_with_output().await?;
    let said = String::from_utf8_lossy(&ended.stderr);
    assert!(!ended.status.success(), "a stopped run reports a release: {said}");
    assert_eq!((machine.running().await?, machine.served("example.org").await?.as_str()), (before, "first"), "{said}");
    Ok(())
}
