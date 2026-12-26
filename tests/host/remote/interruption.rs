use core::error::Error;
use core::time::Duration;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use hyper::{Method, Uri};
use rstest::rstest;
use rustix::process::Signal;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::{sleep, timeout};
use zirbana::decoding::read;
use zirbana_deployment::requests::Progress;
use zirbana_deployment::runs::{RunReport, RunState};
use zirbana_faults::{Broken, Fault, Line, sweep};

use crate::support::machine::{Machine, WITHIN, answering, app, unrouted, with};
use crate::support::{Report, interrupt_worker, signal_worker, succeeded, unique};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn changes_the_release(method: &Method, uri: &Uri) -> bool {
    let is_named = uri.query().is_some_and(|query| query.starts_with("name="));
    !matches!(*method, Method::GET | Method::HEAD) && (is_named || uri.path().contains("/networks/") || ["/archive", "/stop", "/update"].iter().any(|change| uri.path().ends_with(change)))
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
        interrupt_worker(line, &mut machine.engine(&["apply", "production"]), Signal::KILL).await?;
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
    machine.through(&line, |method, uri| *method == Method::PUT && uri.path().ends_with("/archive"))?;
    assert!(interrupt_worker(&line, &mut machine.engine(&["apply", "production"]), Signal::KILL).await?, "the run ends before it switches the route");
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
async fn another_checkout_follows_a_release_after_its_client_dies() -> Result<(), Box<dyn Error>> {
    let (machine, line) = (Machine::start("follow").await?, Arc::new(Line::new(Fault::Held, 0)));
    let release = |word: &str| machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering(word) }))]), &machine.routed("app:web/process:serve"));
    release("first")?;
    machine.converge().await?;

    release("second")?;
    machine.through(&line, creates_the_second_copy)?;
    let mut client = machine.engine(&["apply", "production", "--progress", "json"]).spawn()?;
    let mut progress = BufReader::new(client.stderr.take().ok_or("the client has no progress stream")?).lines();
    let first = timeout(WITHIN, progress.next_line()).await??.ok_or("the run ended without progress")?;
    let Progress::Run { id, environment } = read(first.as_bytes())? else { return Err(first.into()) };
    assert_eq!(timeout(WITHIN, line.until_killed(client.wait())).await?.transpose()?, None, "the release waits at its second copy");
    client.kill().await?;
    release("third")?;
    line.release();

    let follow = async |after: u64| -> Result<RunReport, Box<dyn Error>> {
        let mut command = machine.elsewhere(&["run", "follow", &id.to_string(), environment.as_ref(), "--after", &after.to_string(), "--json"]);
        Ok(read(succeeded(timeout(WITHIN, command.output()).await??)?.as_bytes())?)
    };
    let report = follow(0).await?;
    assert_eq!((report.run.id, report.run.environment), (id, environment.clone()));
    assert!(report.cursor > 0, "the worker recorded no changes");
    assert!(report.events.iter().map(|event| (event.attempt, event.sequence)).eq((1..=report.cursor).map(|sequence| (1, sequence))), "the first attempt has a gap");
    let RunState::Succeeded { result } = report.status else { return Err(format!("the release ended with {}", report.status).into()) };
    let answer: Report = serde_path_to_error::deserialize(result.get("value").ok_or("the release has no result value")?)?;
    answer.whole()?;
    assert_eq!(machine.served("example.org").await?, "second");
    let continued = follow(report.cursor - 1).await?;
    assert_eq!(continued.events.first().map(|event| event.sequence), Some(report.cursor));
    let beyond = follow(u64::MAX).await?;
    assert_eq!((beyond.cursor, beyond.end, beyond.events.len()), (report.cursor, Some(report.cursor), 0));
    Ok(())
}

#[rstest]
#[case::attached(false)]
#[case::following_a_detached_run(true)]
#[tokio::test]
async fn closing_mcp_cancels_only_its_attached_apply(#[case] detached: bool) -> Result<(), Box<dyn Error>> {
    let (machine, line) = (Machine::start("disconnect").await?, Arc::new(Line::new(Fault::Held, 0)));
    let release = |word: &str| machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering(word) }))]), &machine.routed("app:web/process:serve"));
    release("first")?;
    machine.converge().await?;
    release("second")?;
    machine.through(&line, creates_the_second_copy)?;

    let mut server = machine.engine(&["mcp"]).stdin(Stdio::piped()).spawn()?;
    let mut input = server.stdin.take().ok_or("no MCP input")?;
    let mut replies = BufReader::new(server.stdout.as_mut().ok_or("no MCP output")?).lines();
    let mut send = async |frame: Value| input.write_all(format!("{frame}\n").as_bytes()).await;
    let mut receive = async || -> Result<Value, Box<dyn Error>> { Ok(read(timeout(WITHIN, replies.next_line()).await??.ok_or("MCP ended before answering")?.as_bytes())?) };
    let initialize = json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "operator", "version": "1" } });
    send(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": initialize })).await?;
    assert_eq!(receive().await?.get("id").and_then(Value::as_u64), Some(1));
    send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await?;
    let follow = |name: &str, arguments: Value| {
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": name, "arguments": arguments, "_meta": { "progressToken": "release" } }
        })
    };
    let arguments = json!({ "environment": "production", "detach": detached });
    let call = if detached {
        send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "apply", "arguments": arguments } })).await?;
        let response = receive().await?;
        let receipt = response.pointer("/result/structuredContent/result").ok_or_else(|| response.to_string())?;
        assert_eq!(receipt.get("kind").and_then(Value::as_str), Some("receipt"), "{response}");
        follow("run-follow", receipt.get("value").cloned().ok_or("the receipt has no run")?)
    } else {
        follow("apply", arguments)
    };
    send(call).await?;
    let notice = receive().await?;
    let event = notice.pointer("/params/_meta/zirbana~1progress").ok_or_else(|| notice.to_string())?;
    let Progress::Run { environment, id } = serde_path_to_error::deserialize(event)? else { return Err(notice.to_string().into()) };
    assert_eq!(timeout(WITHIN, line.until_killed(server.wait())).await?.transpose()?, None);
    drop(input);
    let closed = timeout(WITHIN, server.wait_with_output()).await??;
    assert!(closed.status.success(), "{}", String::from_utf8_lossy(&closed.stderr));
    _ = detached.then(|| line.release());
    let mut command = machine.elsewhere(&["run", "follow", &id.to_string(), environment.as_ref(), "--json"]);
    let report: RunReport = read(succeeded(timeout(WITHIN, command.output()).await??)?.as_bytes())?;
    assert_eq!(report.run.id, id);
    match (detached, &report.status) {
        (false, RunState::Cancelled { failure: Some(failure) }) => {
            assert!(failure.cancelled);
            assert_eq!(failure.run.as_ref().map(|run| run.id), Some(id));
        }
        (true, RunState::Succeeded { .. }) => assert_eq!(machine.served("example.org").await?, "second"),
        _ => return Err(report.to_string().into()),
    }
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
    let early = line.until_killed(applying.wait()).await;
    assert!(early.is_none(), "the run ends before it starts the second copy: {early:?}");
    while machine.running().await?.get("app.web.serve.1").is_none_or(|id| before.get("app.web.serve.1") == Some(id)) {
        sleep(Duration::from_millis(100)).await;
    }
    for _ in 0..2 {
        signal_worker(&applying, Signal::INT)?;
        sleep(Duration::from_secs(1)).await;
    }
    line.release();
    let ended = applying.wait_with_output().await?;
    let said = String::from_utf8_lossy(&ended.stderr);
    assert!(!ended.status.success(), "a stopped run reports a release: {said}");
    assert_eq!((machine.running().await?, machine.served("example.org").await?.as_str()), (before, "first"), "{said}");
    Ok(())
}
