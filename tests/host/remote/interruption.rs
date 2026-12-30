use core::assert_matches;
use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use hyper::{Method, Uri};
use itertools::Itertools;
use jiff::Timestamp;
use rmcp::ClientHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CancelTaskParams, ClientCapabilities, ClientConfig, GetTaskParams, Implementation, NotificationMetaObject, ProgressNotificationParam, ProtocolVersion,
    TaskPayload,
};
use rmcp::service::{NotificationContext, RoleClient, RunningService, serve_client};
use rstest::rstest;
use rustix::process::Signal;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::reference::Address;
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::requests::runs::Action;
use zirbana_deployment::{Failure, RunHandle};
use zirbana_docker_tests::Outage;
use zirbana_faults::{Failpoint, Fault, Pause, SweepError, sweep};

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, WITHIN, answering, app, eventually, internet, unrouted};
use crate::support::machines::{Machine, creates_a_component, creates_a_network, names_a_container, starts_a_container, writes_the_routes};
use crate::support::{Report, interrupt_worker, signal_worker, succeeded, unique, variant};

// --- [TYPES] ---------------------------------------------------------------------------

struct Listener(UnboundedSender<Uuid>);

impl ClientHandler for Listener {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(ClientCapabilities::builder().enable_tasks().build(), Implementation::new("operator", "1")).with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE)
    }

    async fn on_progress(&self, _: ProgressNotificationParam, NotificationContext { mut extensions, .. }: NotificationContext<RoleClient>) {
        let meta = extensions.remove::<NotificationMetaObject>();
        let progress = meta.and_then(|mut meta| serde_path_to_error::deserialize(meta.0.0.remove("zirbana/progress")?).ok());
        if let Some(Progress::Run { id, .. }) = progress {
            self.0.send(id).unwrap_or_default();
        }
    }
}

struct Assistant {
    server: Child,
    connection: RunningService<RoleClient, Listener>,
    runs: UnboundedReceiver<Uuid>,
}

impl Assistant {
    async fn connect(shop: &Deployment) -> Result<Self, Box<dyn Error>> {
        let mut server = shop.engine(&["mcp"]).stdin(Stdio::piped()).stderr(Stdio::inherit()).spawn()?;
        let pipes = server.stdout.take().zip(server.stdin.take()).ok_or("the server has no pipes")?;
        let (sender, runs) = unbounded_channel();
        Ok(Self { server, connection: serve_client(Listener(sender), pipes).await?, runs })
    }

    async fn call(&self, tool: &str, arguments: &Value) -> Result<CallToolResponse, Box<dyn Error>> {
        let request = CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments.as_object().cloned().unwrap_or_default());
        Ok(timeout(WITHIN, self.connection.call_tool_once(request)).await.map_err(|elapsed| format!("`{tool}` gives no answer: {elapsed}"))??)
    }

    async fn watch(&self, tool: &str, arguments: &Value) -> Result<String, Box<dyn Error>> {
        match self.call(tool, arguments).await? {
            CallToolResponse::Task(created) => Ok(created.task.task_id),
            ended => Err(format!("`{tool}` ended before anybody could watch it: {ended:?}").into()),
        }
    }

    async fn ended(&self, task: &str) -> Result<TaskPayload, Box<dyn Error>> {
        eventually(async || match self.connection.get_task(GetTaskParams::new(task)).await?.task.payload {
            TaskPayload::Working => Err(format!("task {task} goes on").into()),
            payload => Ok(payload),
        })
        .await
    }

    async fn detach(&self) -> Result<RunHandle, Box<dyn Error>> {
        let answer = match self.call("apply", &json!({ "environment": "production", "detach": true })).await? {
            CallToolResponse::Task(created) => match self.ended(&created.task.task_id).await? {
                TaskPayload::Completed { result } => Value::Object(result),
                payload => return Err(format!("the submission ended without an answer: {payload:?}").into()),
            },
            CallToolResponse::Complete(result) => serde_json::to_value(result)?,
            answer => return Err(format!("the submission asks for more: {answer:?}").into()),
        };
        let receipt = answer.pointer("/structuredContent/result/value").ok_or_else(|| format!("no receipt in {answer}"))?;
        Ok(serde_path_to_error::deserialize(receipt)?)
    }

    async fn close(mut self) -> Result<(), Box<dyn Error>> {
        self.connection.cancellation_token().cancel();
        let ended = timeout(WITHIN, self.server.wait()).await.map_err(|elapsed| format!("the server goes on without its assistant: {elapsed}"))?;
        Ok(ended?.exit_ok()?)
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

const HOST: &str = "example.org";

const SERVE: &str = "app:web/process:serve";

fn release(shop: &Deployment, word: &str, tasks: &Value) -> io::Result<()> { shop.define(&json!([app("web", &json!({}), &with(json!({ "serve": answering(word) }), tasks))]), &shop.routed(SERVE)) }

fn migration() -> Value { json!({ "migrate": { "entry": ["true"], "run": "release" } }) }

// --- [MOMENTS]

fn changes_the_release(method: &Method, uri: &Uri) -> bool {
    !method.is_safe() && (names_a_container(uri) || uri.path().contains("/networks/") || ["/archive", "/stop", "/update"].iter().any(|change| uri.path().ends_with(change)))
}

fn awaits_a_task(_: &Method, uri: &Uri) -> bool { uri.path().ends_with("/wait") && uri.query().is_none_or(|query| !query.contains("condition=removed")) }

// --- [VISITORS]

async fn unanswered(web: &Machine, (at, waited): (Timestamp, Duration), error: reqwest::Error) -> Box<dyn Error> {
    let events = web.events(Duration::from_mins(1)).await.unwrap_or_else(|unread| unread.to_string());
    let told = events.lines().map(|line| {
        let dated = line.split_once(' ').and_then(|(nanoseconds, event)| Some((Timestamp::from_nanosecond(nanoseconds.parse().ok()?).ok()?, event)));
        dated.map_or_else(|| line.to_owned(), |(moment, event)| format!("{:+.3} s: {event}", moment.duration_since(at).as_secs_f64()))
    });
    format!("a visit at {at} ended after {waited:?}: {error:?}\nDocker, counted from the start of that visit:\n{}", told.format("\n")).into()
}

async fn visited<T>(web: &Machine, work: impl Future<Output = T>) -> Result<(T, BTreeSet<String>), Box<dyn Error>> {
    let ended = CancellationToken::new();
    let working = async {
        let _ended = ended.clone().drop_guard();
        work.await
    };
    let visiting = async {
        let mut pages = BTreeSet::new();
        loop {
            let (at, begun) = (Timestamp::now(), Instant::now());
            match web.served(HOST).await {
                Ok(page) => _ = pages.insert(page),
                Err(error) => break Err(unanswered(web, (at, begun.elapsed()), error).await),
            }
            if ended.run_until_cancelled(sleep(Duration::from_millis(50))).await.is_none() {
                break Ok::<_, Box<dyn Error>>(pages);
            }
        }
    };
    let (output, pages) = tokio::join!(working, visiting);
    Ok((output, pages?))
}

async fn until_alone(web: &Machine, copies: usize) -> Result<(), Box<dyn Error>> {
    let [serve, ingress] = [SERVE, "ingress"].try_map(str::parse::<Address>)?;
    eventually(async || {
        let (components, containers) = (web.components().await?, web.running().await?);
        let serving = components.keys().filter(|component| serve.contains(component)).count();
        let is_alone = serving == copies && components.contains_key(&ingress) && components.len() == copies + 1 && containers.len() == components.len();
        is_alone.ok_or_else(|| format!("expected {copies} copies of the app, its entrance and nothing else, found {containers:?}").into())
    })
    .await
}

// --- [RUNS]

async fn run(shop: &Deployment, action: Action, id: Uuid) -> Result<RunReport, Box<dyn Error>> {
    let mut command = shop.elsewhere(&["run", &action.to_string(), &id.to_string(), "production", "--json"]);
    let output = timeout(WITHIN, command.output()).await.map_err(|error| format!("run {action} {id}: {error}"))??;
    Ok(read(succeeded(output)?.as_bytes())?)
}

async fn resumed(shop: &Deployment, id: Uuid) -> Result<RunReport, Box<dyn Error>> {
    run(shop, Action::Resume, id).await?;
    let report = run(shop, Action::Follow, id).await?;
    assert_matches!(&report.status, RunState::Succeeded { .. }, "{report}");
    Ok(report)
}

async fn released(shop: &Deployment, app: &str) -> Result<Uuid, Box<dyn Error>> {
    let applied = Report::read(&timeout(WITHIN, shop.engine(&["apply", "production", app, "--json"]).output()).await??)?;
    Ok(applied.release.ok_or_else(|| format!("{app} has no newer release"))?.revision.id)
}

async fn submitted_without_a_key(shop: &Deployment) -> Result<Uuid, Box<dyn Error>> {
    let mut submitting = shop.engine(&["apply", "production", "app:web", "--detach", "--json"]);
    let RunHandle { id, .. } = variant(succeeded(timeout(WITHIN, submitting.env_remove("ZIRBANA_MACHINE_WEB_KEY").output()).await??)?.as_bytes())?;
    let report = run(shop, Action::Follow, id).await?;
    assert_matches!(&report.status, RunState::Failed { .. }, "{report}");
    Ok(id)
}

// --- [DEPENDENCIES]

fn define_caller(shop: &Deployment, caller: &str, dependency: &str) -> io::Result<()> {
    let caller = app("web", &json!({ "api": { "process": "app:api/process:serve" } }), &json!({ "serve": unrouted(caller) }));
    shop.define(&json!([app("api", &json!({}), &json!({ "serve": answering(dependency) })), caller]), &json!({}))
}

async fn dependency(web: &Machine) -> Result<String, Box<dyn Error>> { web.copy("app:api/process:serve").await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [WORKERS]

#[tokio::test]
async fn a_release_killed_after_any_change_keeps_answering_and_the_next_apply_finishes_it() -> Result<(), SweepError<Box<dyn Error>>> {
    let define = |shop: &Deployment, word: &str| {
        let one_copy = json!({ "place": [{ "workload": SERVE, "on": "machine:web" }] });
        shop.define(&json!([app("web", &json!({}), &json!({ "serve": answering(word) }))]), &with(shop.routed(SERVE), &one_copy))
    };
    let idle = Mutex::new(Vec::<(Deployment, String)>::new());
    sweep(Fault::CrashAfter, 4, async |point: &Arc<Failpoint>| {
        let released = idle.lock().pop();
        let (shop, former) = match released {
            Some(released) => released,
            None => {
                let (shop, first) = (Deployment::start("cut").await?, unique("version"));
                define(&shop, &first)?;
                shop.converge().await?;
                (shop, first)
            }
        };
        let ([web], next) = (&shop.machines, unique("version"));
        define(&shop, &next)?;
        let releasing = async {
            let docker = web.intercept(point, changes_the_release)?;
            interrupt_worker(point, &mut shop.engine(&["apply", "production"]), Signal::KILL).await?;
            drop(docker);
            shop.converge().await
        };
        let (finished, pages) = visited(web, releasing).await?;
        finished?;
        let versions = BTreeSet::from([former, next.clone()]);
        assert!(pages.is_subset(&versions), "visitors got {pages:?} of {versions:?} around {point}");
        assert_eq!(web.served(HOST).await?, next, "after {point}");
        until_alone(web, 1).await?;
        idle.lock().push((shop, next));
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[case::after_its_network(creates_a_network)]
#[case::after_its_proxy(creates_a_component)]
#[case::after_its_routes(writes_the_routes)]
#[tokio::test]
async fn a_first_release_killed_while_it_sets_up_its_machine_is_finished_by_the_next_apply(#[case] is_moment: fn(&Method, &Uri) -> bool) -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("begun").await?;
    let [web] = &shop.machines;
    release(&shop, "first", &json!({}))?;
    let point = Fault::CrashAfter.at(0);
    let docker = web.intercept(&point, is_moment)?;
    assert!(interrupt_worker(&point, &mut shop.engine(&["apply", "production"]), Signal::KILL).await?, "the release ended before {point}");
    drop(docker);
    shop.converge().await?;
    assert_eq!(web.served(HOST).await?, "first");
    until_alone(web, 2).await
}

#[tokio::test]
async fn an_interrupted_release_leaves_its_visitors_the_former_copies_and_resumes_after_it_was_cancelled() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("stopped").await?;
    let [web] = &shop.machines;
    release(&shop, "first", &json!({}))?;
    shop.converge().await?;
    let before = web.running().await?;

    release(&shop, "second", &json!({}))?;
    let pause = Pause::before(1);
    let docker = web.intercept(&pause.point, starts_a_container)?;
    let mut applying = shop.engine(&["apply", "production", "--json"]).spawn()?;
    let paused = timeout(WITHIN, pause.during(applying.wait())).await??;
    let stopping = async {
        signal_worker(&applying, Signal::INT)?;
        paused.resume();
        timeout(WITHIN, applying.wait_with_output()).await?
    };
    let (stopped, pages) = visited(web, stopping).await?;
    let stopped = stopped?;
    drop(docker);
    assert!(!stopped.status.success(), "an interrupted run reports a release: {stopped:?}");
    assert!(pages.iter().all(|page| page == "first"), "visitors got {pages:?} from a release that never switched its routes");
    assert_eq!((web.running().await?, web.served(HOST).await?.as_str()), (before, "first"), "{stopped:?}");

    let RunHandle { id, .. } = variant(&stopped.stdout).map_err(|error| format!("{error}: {stopped:?}"))?;
    let cancelled = run(&shop, Action::Cancel, id).await?;
    assert_matches!(cancelled.status, RunState::Cancelled { .. }, "{cancelled}");
    let report = resumed(&shop, id).await?;
    assert_eq!(report.events.iter().map(|event| event.attempt).dedup().collect::<Vec<_>>(), [1, 2]);
    assert!(report.events.iter().map(|event| event.sequence).eq(1..=report.cursor), "the events of both attempts have a gap: {:?}", report.events);
    assert_eq!(web.served(HOST).await?, "second");
    until_alone(web, 2).await
}

#[tokio::test]
async fn a_version_that_ends_at_its_start_says_why_and_one_killed_in_its_switch_gives_way_to_the_next() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("ending").await?;
    let [web] = &shop.machines;
    release(&shop, "first", &json!({}))?;
    shop.converge().await?;
    let before = web.running().await?;

    let ending = with(answering("second"), &json!({ "entry": ["sh", "-c", "printf 'the %s is unset\\n' greeting; exit 78"] }));
    release(&shop, "second", &json!({ "serve": ending }))?;
    let (refused, pages) = visited(web, shop.apply()).await?;
    let refused = refused?;
    assert!(refused.failures.iter().any(|failure| failure.contains("the greeting is unset")), "nobody learns what the version printed: {refused:?}");
    assert_eq!((pages, web.running().await?), (["first".to_owned()].into(), before), "{refused:?}");

    release(&shop, "third", &json!({}))?;
    shop.converge().await?;
    assert_eq!(web.served(HOST).await?, "third", "the version after the broken one");
    until_alone(web, 2).await?;

    release(&shop, "fourth", &json!({}))?;
    let point = Fault::CrashAfter.at(0);
    let docker = web.intercept(&point, writes_the_routes)?;
    assert!(interrupt_worker(&point, &mut shop.engine(&["apply", "production"]), Signal::KILL).await?, "the release ended before {point}");
    drop(docker);
    release(&shop, "fifth", &json!({}))?;
    let (replaced, pages) = visited(web, shop.converge()).await?;
    replaced?;
    let versions = BTreeSet::from(["third", "fourth", "fifth"].map(str::to_owned));
    assert!(pages.is_subset(&versions), "visitors got {pages:?} while a version replaced one that was killed in its switch");
    assert_eq!(web.served(HOST).await?, "fifth");
    until_alone(web, 2).await
}

// --- [CLIENTS]

#[tokio::test]
async fn a_release_goes_on_when_its_terminal_is_gone_and_tells_each_reader_what_they_missed() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("terminal").await?;
    let [web] = &shop.machines;
    release(&shop, "submitted", &migration())?;
    let pause = Pause::before(0);
    let _docker = web.intercept(&pause.point, awaits_a_task)?;
    let mut terminal = shop.engine(&["apply", "production", "--progress", "json"]).spawn()?;
    let mut progress = BufReader::new(terminal.stderr.take().ok_or("the terminal has no progress stream")?).lines();
    let paused = timeout(WITHIN, pause.during(terminal.wait())).await??;
    let first = timeout(WITHIN, progress.next_line()).await??.ok_or("the run ended without progress")?;
    let Progress::Run { id, .. } = read::<Progress>(first.as_bytes())? else { return Err(format!("the first line names no run: {first}").into()) };
    terminal.kill().await?;
    release(&shop, "edited", &migration())?;
    let active = run(&shop, Action::Resume, id).await?;
    paused.resume();
    assert_matches!(active.status, RunState::Running { attempt: 1, .. }, "{active}");

    let report = run(&shop, Action::Follow, id).await?;
    let RunState::Succeeded { result } = &report.status else { return Err(report.to_string().into()) };
    serde_path_to_error::deserialize::<_, Report>(result.get("value").ok_or("the run has no report")?)?.whole()?;
    assert_eq!(web.served(HOST).await?, "submitted");
    let order = |report: &RunReport| report.events.iter().map(|event| (event.attempt, event.sequence)).collect::<Vec<_>>();
    assert_eq!((order(&report), report.end), ((1..=report.cursor).map(|sequence| (1, sequence)).collect(), Some(report.cursor)));
    let missed = async |after: u64| -> Result<_, Box<dyn Error>> { Ok(order(&shop.answer(&["run", "follow", &id.to_string(), "production", "--after", &after.to_string()]).await?)) };
    assert_eq!([missed(report.cursor - 1).await?, missed(report.cursor).await?], [vec![(1, report.cursor)], Vec::new()]);
    Ok(())
}

#[tokio::test(flavor = "local")]
async fn a_closed_assistant_cancels_the_release_it_waits_for_and_leaves_the_environment_to_the_next_one() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("attached").await?;
    let [web] = &shop.machines;
    release(&shop, "cancelled", &migration())?;
    let pause = Pause::before(0);
    let docker = web.intercept(&pause.point, awaits_a_task)?;
    let mut assistant = Assistant::connect(&shop).await?;
    assistant.watch("apply", &json!({ "environment": "production" })).await?;
    let paused = timeout(WITHIN, pause.during(assistant.server.wait())).await.map_err(|elapsed| format!("the release never waits for its task: {elapsed}"))??;
    let id = timeout(WITHIN, assistant.runs.recv()).await.map_err(|elapsed| format!("no notice names the run: {elapsed}"))?.ok_or("the connection ended before a notice named the run")?;
    assistant.close().await?;
    let cancelled = run(&shop, Action::Follow, id).await?;
    drop((paused, docker));
    assert_matches!(&cancelled.status, RunState::Cancelled { failure: Some(Failure { cancelled: true, .. }) }, "{cancelled}");
    let serve = SERVE.parse::<Address>()?;
    let copies = web.components().await?.into_keys().filter(|address| serve.contains(address)).collect::<Vec<_>>();
    assert_eq!(copies, Vec::<Address>::new(), "a cancelled release starts no copy");

    release(&shop, "next", &migration())?;
    shop.converge().await?;
    assert_eq!(web.served(HOST).await?, "next");
    Ok(())
}

#[tokio::test(flavor = "local")]
async fn a_detached_release_goes_on_when_its_assistant_cancels_a_watch_and_when_it_closes() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("detached").await?;
    let [web] = &shop.machines;
    release(&shop, "detached", &migration())?;
    let pause = Pause::before(0);
    let _docker = web.intercept(&pause.point, awaits_a_task)?;
    let mut assistant = Assistant::connect(&shop).await?;
    let receipt = assistant.detach().await?;
    let paused = timeout(WITHIN, pause.during(assistant.server.wait())).await??;

    let cancelled = assistant.watch("run-follow", &json!(receipt)).await?;
    assistant.connection.cancel_task(CancelTaskParams::new(&cancelled)).await?;
    assistant.ended(&cancelled).await?;
    assistant.watch("run-follow", &json!(receipt)).await?;
    assistant.close().await?;
    let active = run(&shop, Action::Resume, receipt.id).await?;
    paused.resume();
    assert_matches!(active.status, RunState::Running { attempt: 1, .. }, "{active}");

    let released = run(&shop, Action::Follow, receipt.id).await?;
    assert_matches!(&released.status, RunState::Succeeded { .. }, "{released}");
    assert_eq!(web.served(HOST).await?, "detached");
    Ok(())
}

// --- [LATE_RUNS]

#[tokio::test]
async fn a_run_resumed_late_names_the_newer_release_it_replaces_and_starts_only_a_dependency_that_is_gone() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("late").await?;
    let [web] = &shop.machines;
    define_caller(&shop, "submitted", "submitted")?;
    let first = submitted_without_a_key(&shop).await?;
    define_caller(&shop, "newer", "submitted")?;
    let caller = released(&shop, "app:web").await?;
    define_caller(&shop, "newer", "newest")?;
    released(&shop, "app:api").await?;
    let running = dependency(web).await?;
    let beside = resumed(&shop, first).await?;
    let left = dependency(web).await?;

    define_caller(&shop, "submitted", "submitted")?;
    let second = submitted_without_a_key(&shop).await?;
    define_caller(&shop, "submitted", "newer")?;
    let called = released(&shop, "app:api").await?;
    web.docker.stop_and_remove(&dependency(web).await?).await?;
    let alone = resumed(&shop, second).await?;
    let page = web.read(&dependency(web).await?, "/www/index.html").await?;
    assert_eq!(
        [(beside.supersedes, left), (alone.supersedes, page)],
        [(Some(caller), running), (Some(called), "submitted".to_owned())],
        "a dependency that runs stays, and one that is gone starts as the run has it: {beside}\n{alone}"
    );
    Ok(())
}

// --- [CLAIMS]

#[rstest]
#[case::in_its_migration(&migration(), awaits_a_task)]
#[case::while_it_creates_a_copy(&json!({}), creates_a_component)]
#[tokio::test]
async fn a_run_that_lost_its_environment_touches_nothing_of_the_release_after_it(#[case] tasks: &Value, #[case] is_moment: fn(&Method, &Uri) -> bool) -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("takeover").await?;
    let [web] = &shop.machines;
    release(&shop, "first", tasks)?;
    shop.converge().await?;

    release(&shop, "losing", tasks)?;
    let pause = Pause::before(0);
    let docker = web.intercept(&pause.point, is_moment)?;
    let mut losing = pin!(async { shop.engine(&["apply", "production"]).output().await });
    let paused = timeout(WITHIN, pause.during(&mut losing)).await??;
    succeeded(shop.engine(&["state", "unlock", "production"]).output().await?)?;
    release(&shop, "next", tasks)?;
    shop.converge().await?;

    let observed = async || -> Result<_, Box<dyn Error>> {
        let containers = web.docker.project_containers(&shop.project).await?.into_iter().map(|container| Some((container.id?, (container.names, container.state))));
        Ok(containers.collect::<Option<BTreeMap<_, _>>>().ok_or("Docker omitted the ID of a container")?)
    };
    let released = observed().await?;
    let ending = async {
        paused.resume();
        Ok(timeout(WITHIN, losing).await??)
    };
    let (lost, events) = web.changes(ending).await?;
    drop(docker);
    assert_eq!(ExitCode::try_from(lost.status), Ok(ExitCode::TempFail), "a run that lost its environment says that it can be tried again: {lost:?}");
    assert_eq!(observed().await?, released, "the run left something behind: {events:?}\n{lost:?}");
    let touched = events.iter().filter(|event| event.split(' ').nth(1).is_some_and(|id| released.contains_key(id))).collect::<Vec<_>>();
    assert_eq!((touched, web.served(HOST).await?.as_str()), (Vec::new(), "next"), "{lost:?}");
    let ((), events) = web.changes(shop.converge()).await?;
    assert_eq!(events, Vec::<String>::new(), "the next apply has nothing to repair");
    Ok(())
}

// --- [POWER]

#[tokio::test]
async fn a_machine_that_loses_power_in_a_release_answers_when_it_returns_and_takes_the_next_one() -> Result<(), Box<dyn Error>> {
    const UNTIL_NOTICED: Duration = Duration::from_mins(5);
    let shop = Deployment::start("power").await?;
    let [web] = &shop.machines;
    release(&shop, "first", &json!({}))?;
    shop.converge().await?;

    release(&shop, "second", &json!({}))?;
    let pause = Pause::after(0);
    let docker = web.intercept(&pause.point, writes_the_routes)?;
    let mut command = shop.engine(&["apply", "--json", "production"]);
    let mut applying = pin!(command.envs(internet()).output());
    let paused = timeout(WITHIN, pause.during(&mut applying)).await??;
    let outage = web.interrupt(Outage::PowerLoss).await?;
    paused.resume();
    let cut = Report::read(&timeout(UNTIL_NOTICED, applying).await.map_err(|elapsed| format!("the apply never noticed that its machine is gone: {elapsed}"))??)?;
    drop(docker);
    assert!(!cut.failures.is_empty(), "the machine went dark and nothing failed: {cut:?}");
    outage.end().await?;
    let returned = eventually(async || Ok(web.served(HOST).await?)).await?;
    assert!(["first", "second"].contains(&returned.as_str()), "no version of the app answers after the start: {returned:?}");

    release(&shop, "third", &json!({}))?;
    shop.converge().await?;
    assert_eq!(web.served(HOST).await?, "third");
    until_alone(web, 2).await
}
