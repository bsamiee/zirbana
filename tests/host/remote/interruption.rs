use core::assert_matches;
use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use bollard::query_parameters::EventsOptions;
use futures::TryStreamExt;
use hyper::{Method, Uri};
use itertools::Itertools;
use jiff::Timestamp;
use object_store::path::Path;
use rstest::rstest;
use rustix::process::Signal;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::{interval, timeout};
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::reference::Address;
use zirbana_deployment::FailureClass;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Phase, Progress};
use zirbana_deployment::releases::runs::{RunEvent, RunHandle, RunReport, RunState};
use zirbana_docker::Label;
use zirbana_faults::{Broken, Fault, Line, sweep};
use zirbana_state::{Environment, Files, Scope};

use crate::support::machine::{Machine, WITHIN, answering, app, loopback_server, unrouted, with};
use crate::support::{Report, interrupt_worker, signal_worker, succeeded, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

fn changes_the_release(method: &Method, uri: &Uri) -> bool {
    let is_named = uri.query().is_some_and(|query| query.starts_with("name="));
    !matches!(*method, Method::GET | Method::HEAD) && (is_named || uri.path().contains("/networks/") || ["/archive", "/stop", "/update"].iter().any(|change| uri.path().ends_with(change)))
}

fn creates_the_second_copy(_: &Method, uri: &Uri) -> bool {
    uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".incoming.") && query.contains(".app.web.serve.2"))
}

async fn within<T>(stage: &str, work: impl Future<Output = T>) -> Result<T, Box<dyn Error>> { timeout(WITHIN, work).await.map_err(|error| format!("{stage}: {error}").into()) }

fn queue(machine: &Machine) -> Result<Environment, Box<dyn Error>> {
    let folder = EngineHome::User(&machine.path("home")).path(Location::Store);
    let (backend, environment) = machine.project.name.rsplit_once('.').ok_or("the project has no environment")?;
    let root = Path::from(backend).join(environment).join("runs");
    Ok(Environment { store: Arc::new(Files::new(folder)), root, .. })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RECOVERY]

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
                let (machine, first) = (Machine::with_engine("cut").await?, unique("version"));
                machine.define(&version(&first), &environment(&machine))?;
                machine.converge().await?;
                (machine, first)
            }
        };
        let next = unique("version");
        machine.define(&version(&next), &environment(&machine))?;
        machine.through(line, changes_the_release)?;
        let killed = interrupt_worker(line, &mut machine.engine(&["apply", "production"]), Signal::KILL).await?;
        let during = machine.served("example.org").await?;
        assert!(during == next || killed && during == former, "the route answers {during:?} after {line}");
        let (state, surviving) = (machine.state().await?, machine.running().await?);
        let released = state.record(&"app:web/release".parse()?).and_then(|record| record.outputs()?.values.get("release")).ok_or("no release is recorded")?;
        let recorded: Vec<(serde::de::IgnoredAny, String)> = serde_path_to_error::deserialize(&released["containers"])?;
        assert!(recorded.iter().any(|(_, id)| surviving.values().contains(id)), "the record names {recorded:?}, and these run after the kill: {surviving:?}");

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
    let (machine, line) = (Machine::with_engine("moved").await?, Arc::new(Line::new(Fault::KilledAfter, 0)));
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
    let state = machine.state().await?;
    let released = state.record(&"app:web/release".parse()?).and_then(|record| record.outputs()?.values.get("release"));
    let switch = released.and_then(|release| release.pointer("/routes/switch")).ok_or("the release records no routes")?;
    assert_eq!([switch.get("previous"), switch.get("retired")], [None; 2], "a finished switch has no way back and nothing left to drain: {switch}");

    machine.define(&serving(unrouted("third")), &json!({}))?;
    machine.converge().await?;
    let left = (machine.running().await?.into_keys().collect::<Vec<_>>(), machine.docker.volume(&machine.project.container_name("ingress.proxy.state")).await?);
    assert_eq!(left, (vec!["app.web.serve.1".to_owned()], None), "containers, and the certificates of the proxy");
    Ok(())
}

// --- [FOLLOWERS]

#[tokio::test]
async fn a_live_worker_keeps_its_run_when_its_client_and_queue_claim_are_lost() -> Result<(), Box<dyn Error>> {
    let (machine, line) = (Machine::with_engine("follow").await?, Arc::new(Line::new(Fault::Held, 0)));
    let release = |word: &str| machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering(word) }))]), &machine.routed("app:web/process:serve"));
    release("first")?;
    machine.converge().await?;

    release("second")?;
    machine.through(&line, creates_the_second_copy)?;
    let mut client = machine.engine(&["apply", "production", "--progress", "json"]).spawn()?;
    let mut progress = BufReader::new(client.stderr.take().ok_or("the client has no progress stream")?).lines();
    let first = timeout(WITHIN, progress.next_line()).await??.ok_or("the run ended without progress")?;
    let Progress::Run { id, environment } = read::<Progress>(first.as_bytes())? else { return Err(first.into()) };
    assert_eq!(timeout(WITHIN, line.until_killed(client.wait())).await?.transpose()?, None, "the release waits at its second copy");
    client.kill().await?;
    release("third")?;
    let runs = queue(&machine)?;
    let ended = runs.take_over(&Scope::write([id])).await?;
    let mut resume = machine.elsewhere(&["run", "resume", &id.to_string(), environment.as_ref(), "--json"]);
    let resumed = timeout(WITHIN, resume.output()).await;
    line.release();
    assert_matches!(ended.as_slice(), [_]);
    let active: RunReport = read(succeeded(resumed??)?.as_bytes())?;
    assert_matches!(active.status, RunState::Running { attempt: 1, .. } if active.run.id == id);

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
    let scope = Scope::write([id]);
    timeout(WITHIN, async {
        let mut observe = interval(Duration::from_millis(20));
        loop {
            observe.tick().await;
            if runs.read::<Uuid, Timestamp>(&scope).await?.get(&id).is_none() {
                break Ok::<_, zirbana_state::StateFailure>(());
            }
        }
    })
    .await
    .map_err(|_| format!("finished run {id} is still queued"))??;
    Ok(())
}

#[rstest]
#[case::missing_dependency(false)]
#[case::running_dependency(true)]
#[tokio::test]
async fn resuming_a_caller_identifies_the_newer_release_in_its_selection(#[case] running: bool) -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("resumed-dependency").await?;
    let serve = loopback_server()?;
    let define = |caller: &str, dependency: &str| {
        let api = app("api", &json!({}), &json!({ "serve": serve(dependency) }));
        let web = app("web", &json!({ "api": { "process": "app:api/process:serve" } }), &json!({ "serve": unrouted(caller) }));
        machine.define(&json!([api, web]), &json!({}))
    };
    define("original", "original")?;
    let mut deploy = machine.engine(&["apply", "production", "app:web", "--detach", "--json"]);
    let queued = timeout(WITHIN, deploy.env_remove("ZIRBANA_MACHINE_WEB_KEY").output()).await??;
    let RunHandle { id, environment } = read(succeeded(queued)?.as_bytes())?;
    let mut follow = machine.elsewhere(&["run", "follow", &id.to_string(), environment.as_ref(), "--json"]);
    let failed: RunReport = read(succeeded(timeout(WITHIN, follow.output()).await??)?.as_bytes())?;
    assert_matches!(failed.status, RunState::Failed { .. });
    let publish = async |app: &str| -> Result<Uuid, Box<dyn Error>> {
        let deployed = timeout(WITHIN, machine.engine(&["apply", "production", app, "--json"]).output()).await??;
        Ok(Report::read(&deployed)?.release.ok_or("the app has no newer release")?.revision.id)
    };
    let caller = if running {
        define("replacement", "original")?;
        Some(publish("app:web").await?)
    } else {
        None
    };
    define("replacement", "newer")?;
    let dependency = publish("app:api").await?;
    let api = machine.running().await?.remove("app.api.serve.1").ok_or("the dependency was not started")?;
    if !running {
        machine.docker.stop_and_remove(&api).await?;
    }
    let mut resume = machine.elsewhere(&["run", "resume", &id.to_string(), "production", "--json"]);
    let resumed: RunReport = read(succeeded(timeout(WITHIN, resume.output()).await??)?.as_bytes())?;
    let expected = Some(caller.unwrap_or(dependency));
    let immediate = match resumed.status {
        RunState::Queued | RunState::Running { .. } => caller,
        _ => expected,
    };
    assert_eq!(resumed.supersedes, immediate);
    let finished: RunReport = read(succeeded(timeout(WITHIN, follow.output()).await??)?.as_bytes())?;
    assert_matches!(finished.status, RunState::Succeeded { .. });
    assert_eq!(finished.supersedes, expected);
    let live = machine.running().await?.remove("app.api.serve.1").ok_or("the dependency is missing after the deployment")?;
    assert_eq!(live == api, running);
    Ok(())
}

#[rstest]
#[case::attached(false)]
#[case::following_a_detached_run(true)]
#[tokio::test]
async fn closing_mcp_cancels_only_its_attached_apply(#[case] detached: bool) -> Result<(), Box<dyn Error>> {
    let (machine, line) = (Machine::with_engine("disconnect").await?, Arc::new(Line::new(Fault::Held, 0)));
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
    let Progress::Run { environment, id } = serde_path_to_error::deserialize::<_, Progress>(event)? else { return Err(notice.to_string().into()) };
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
async fn a_lost_progress_page_keeps_the_failed_task_and_its_partial_result() -> Result<(), Box<dyn Error>> {
    let (machine, line) = (Machine::with_engine("progress").await?, Arc::new(Line::new(Fault::Held, 0)));
    machine.define(&json!([app("web", &json!({}), &json!({ "migrate": { "entry": ["false"], "run": "release" } }))]), &json!({}))?;
    machine.through(&line, |_, uri| uri.path().ends_with("/wait"))?;
    let mut applying = machine.engine(&["apply", "production", "--progress", "json", "--json"]).spawn()?;
    let mut progress = BufReader::new(applying.stderr.take().ok_or("the client has no progress stream")?).lines();
    assert_eq!(timeout(WITHIN, line.until_killed(applying.wait())).await?.transpose()?, None);
    let first = timeout(WITHIN, progress.next_line()).await??.ok_or("the task ended without progress")?;
    let Progress::Run { id, environment } = read::<Progress>(first.as_bytes())? else { return Err(first.into()) };
    let task = "app:web/process:migrate".parse::<Address>()?;
    timeout(WITHIN, async {
        while let Some(frame) = progress.next_line().await? {
            if let Progress::RunEvent { id: observed, event, .. } = read::<Progress>(frame.as_bytes())?
                && observed == id
                && event.address == task
                && matches!(event.phase, Phase::Started { .. })
            {
                return Ok::<_, Box<dyn Error>>(());
            }
        }
        Err("the worker stopped before recording the task".into())
    })
    .await??;
    let events = queue(&machine)?.partition(&id.to_string()).partition("events");
    let root = events.stored().await?.into_iter().exactly_one().map_err(|_| "expected one page of task events")?;
    let events = Environment { root, ..events };
    let holder = events.take_over(&Scope::everything()).await?.into_iter().exactly_one().map_err(|_| "expected a progress writer")?;
    let page = events.claim::<u64, RunEvent>(Scope::everything(), &holder).await?;
    let (&last, _) = page.found().iter().next_back().ok_or("the reported event was not stored")?;
    line.release();
    let stopped = timeout(WITHIN, applying.wait_with_output()).await??;
    let mut follow = machine.elsewhere(&["run", "follow", &id.to_string(), environment.as_ref(), "--json"]);
    let held: RunReport = read(succeeded(timeout(WITHIN, follow.output()).await??)?.as_bytes())?;
    drop(page);
    assert_eq!(ExitCode::try_from(stopped.status), Ok(ExitCode::DataErr), "{stopped:?}");
    let RunState::Failed { failure } = held.status else { return Err(held.to_string().into()) };
    assert_eq!((failure.class, failure.run.map(|run| run.id), held.end), (FailureClass::Refused, Some(id), None));
    let partial = failure.partial.ok_or("lost the task result when the progress writer was displaced")?;
    let report: Report = serde_path_to_error::deserialize(partial.get("value").ok_or("missing partial deployment")?)?;
    let attached = Report::read(&stopped)?;
    assert_matches!(report.failures.as_slice(), [_, ..]);
    assert_eq!((report.release, report.withheld), (attached.release, attached.withheld));
    let ended: RunReport = read(succeeded(timeout(WITHIN, follow.output()).await??)?.as_bytes())?;
    assert_eq!((ended.cursor, ended.end), (last, Some(last)));
    Ok(())
}

// --- [CANCELLATION]

#[tokio::test]
async fn an_interrupted_release_restores_its_copies_and_resumes_after_its_event_page_is_free() -> Result<(), Box<dyn Error>> {
    let (machine, line) = (Machine::with_engine("stopped").await?, Arc::new(Line::new(Fault::Held, 0)));
    let release = |word: &str| machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering(word) }))]), &machine.routed("app:web/process:serve"));
    release("first")?;
    machine.converge().await?;
    let before = machine.running().await?;

    release("second")?;
    machine.through(&line, creates_the_second_copy)?;
    let project = &machine.project;
    let filters = HashMap::from([("event".to_owned(), vec!["rename".to_owned()]), ("label".to_owned(), vec![format!("{}={project}", project.namespace.key(Label::Project))])]);
    let mut renames = pin!(machine.docker.api().events(Some(EventsOptions { since: Some(Timestamp::now().as_second().to_string()), until: None, filters: Some(filters) })));
    let mut applying = machine.engine(&["apply", "production"]).spawn()?;
    assert_eq!(within("the creation of the second copy", line.until_killed(applying.wait())).await?.transpose()?, None);
    let runs = queue(&machine)?;
    let pending = runs.inspect::<Uuid, Timestamp>().await?;
    let (&id, _) = pending.state.iter().exactly_one().map_err(|_| "expected one pending release")?;
    let [(worker, _)] = pending.claims.as_array().ok_or("expected one release worker")?;
    within("the replacement of the first copy", async {
        while machine.running().await?.get("app.web.serve.1").is_none_or(|container| before.get("app.web.serve.1") == Some(container)) {
            renames.try_next().await?.ok_or("Docker stopped reporting replacements")?;
        }
        Ok::<_, Box<dyn Error>>(())
    })
    .await??;
    signal_worker(&applying, Signal::INT)?;
    let ended = within("the end of the interrupted apply", applying.wait_with_output()).await??;
    line.release();
    let said = String::from_utf8_lossy(&ended.stderr);
    assert!(!ended.status.success(), "a stopped run reports a release: {said}");
    assert_eq!((machine.running().await?, machine.served("example.org").await?.as_str()), (before, "first"), "{said}");

    let events = runs.partition(&id.to_string()).partition("events");
    let root = events.stored().await?.into_iter().exactly_one().map_err(|_| "expected one page of release events")?;
    let page = Environment { root, ..events }.claim::<u64, RunEvent>(Scope::everything(), worker).await?;
    let (&cursor, _) = page.found().iter().next_back().ok_or("the first attempt recorded no events")?;
    let app = "app:web/release".parse::<Address>()?;
    let recovered = page.found().iter().rev().find(|(_, event)| event.address == app).map(|(_, event)| &event.phase);
    assert_matches!(recovered, Some(Phase::Failed { failure }) if failure.class == FailureClass::Unavailable);
    let resume = async || -> Result<RunReport, Box<dyn Error>> {
        let mut command = machine.elsewhere(&["run", "resume", &id.to_string(), "production", "--json"]);
        Ok(read(succeeded(within("a resumption", command.output()).await??)?.as_bytes())?)
    };
    let mut cancel = machine.elsewhere(&["run", "cancel", &id.to_string(), "production", "--json"]);
    let refused = within("a cancel beside a held event page", cancel.output()).await??;
    let held = resume().await;
    page.release().await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::TempFail), "{refused:?}");
    assert_matches!(held?.status, RunState::Running { attempt: 1, .. });
    let queue = runs.claim::<Uuid, Timestamp>(Scope::write([id]), worker).await?;
    let blocked = within("a cancel beside a held queue", cancel.output()).await??;
    queue.release().await?;
    assert_eq!(ExitCode::try_from(blocked.status), Ok(ExitCode::TempFail), "{blocked:?}");
    let cancelled: RunReport = read(succeeded(within("a cancel of the interrupted run", cancel.output()).await??)?.as_bytes())?;
    assert_matches!(cancelled.status, RunState::Cancelled { .. } if cancelled.end == Some(cursor));
    resume().await?;
    let mut follow = machine.elsewhere(&["run", "follow", &id.to_string(), "production", "--after", &cursor.to_string(), "--json"]);
    let report: RunReport = read(succeeded(within("the end of the resumed run", follow.output()).await??)?.as_bytes())?;
    assert_matches!(report.status, RunState::Succeeded { .. });
    assert_eq!(report.events.first().map(|event| (event.attempt, event.sequence)), Some((2, cursor + 1)));
    assert_eq!(machine.served("example.org").await?, "second");
    Ok(())
}
