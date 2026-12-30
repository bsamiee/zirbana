use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use bollard::models::{ContainerSummaryStateEnum, ExecConfig};
use hyper::Method;
use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::reference::{Id, Kind};
use zirbana_deployment::development::sessions::{ComponentKey, LeaseRequest, SessionKey, SessionProcess};
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::ownership::Component;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Host};
use zirbana_faults::{Failpoint, Fault, Pause, SweepError, sweep, wire};
use zirbana_filesystem::locks::LockFile;
use zirbana_service_manager::supervision::Stop;

use crate::support::checkout::{Checkout, Up};
use crate::support::endpoint::local_docker;
use crate::support::{BUSYBOX, ENGINE, interrupt_worker, session_on, signal_worker};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn inventory(trial: &Checkout) -> Result<BTreeMap<String, (Id<{ Kind::Container }>, ContainerSummaryStateEnum, String)>, Box<dyn Error>> {
    let listed = trial.docker.project_containers(&trial.project).await?.into_iter().map(|held| {
        let name = names(&held).next().ok_or("Docker omitted the container name")?.to_owned();
        let Some(Component::Container(address)) = Component::read(held.labels.as_ref()) else { return Err("the container belongs to no declared container".into()) };
        Ok((name, (address, held.state.ok_or("no container state")?, held.id.ok_or("no container ID")?)))
    });
    listed.collect()
}

fn idle(name: &str, revision: Uuid) -> Value {
    let command = ["tail", "-f", "/dev/null"];
    json!({ "id": format!("container:{name}"), "image": BUSYBOX, "env": { "REVISION": revision }, "command": command, "keep": { "stop": { "signal": "KILL" } } })
}

fn define(trial: &Checkout, revision: Uuid, sibling: &str) -> io::Result<()> {
    trial.define(&json!({ "local": { "containers": [idle("web", revision), idle("neighbor", Uuid::nil()), idle(sibling, Uuid::nil())] } }))
}

async fn killed(trial: &Checkout, sibling: &str, point: &Arc<Failpoint>) -> Result<(), Box<dyn Error>> {
    let next = Uuid::new_v4();
    define(trial, next, sibling)?;
    let engine = trial.docker.host().local_socket().ok_or("the engine has no local socket")?;
    let socket = trial.home.path().join("docker.sock");
    let proxy = wire::http(&socket, engine, point, |method, _| !matches!(*method, Method::GET | Method::HEAD))?;
    let mut command = trial.engine(&["apply"])?;
    command.env("DOCKER_HOST", format!("unix://{}", socket.display()));
    timeout(Duration::from_secs(20), interrupt_worker(point, &mut command, Signal::KILL)).await??;
    drop(proxy);
    fs_err::remove_file(socket)?;

    trial.converge().await?;
    let after = inventory(trial).await?;
    trial.converge().await?;
    assert_eq!(inventory(trial).await?, after, "a repeated apply after {point} changes nothing");
    let wanted = ["web", "neighbor", sibling].map(|name| (trial.project.container_name(name), ContainerSummaryStateEnum::RUNNING));
    assert_eq!(after.into_iter().map(|(name, (_, state, _))| (name, state)).collect::<BTreeMap<_, _>>(), wanted.into(), "after {point}");
    let web = trial.docker.container(&trial.project.container_name("web")).await?.and_then(|held| held.inspection.config?.env).unwrap_or_default();
    assert!(web.contains(&format!("REVISION={next}")), "after {point}: {web:?}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_apply_killed_after_any_write_is_finished_by_the_next_one() -> Result<(), SweepError<Box<dyn Error>>> {
    let reached = RefCell::new(Vec::new());
    sweep(Fault::CrashAfter, 4, async |point| {
        let held = reached.borrow_mut().pop();
        let (trial, [former, next]) = match held {
            Some(held) => held,
            None => {
                let trial = Checkout::new(&local_docker().await?, "cut")?;
                define(&trial, Uuid::new_v4(), "left")?;
                trial.converge().await?;
                (trial, ["left", "right"])
            }
        };
        killed(&trial, next, point).await?;
        reached.borrow_mut().push((trial, [next, former]));
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[case::once(0, <Stop>::GRACE + Duration::from_secs(2))]
#[case::twice(1, <Stop>::GRACE / 4)]
#[tokio::test]
async fn an_interrupted_apply_gives_the_checkout_back_though_docker_never_answers(#[case] ignored: usize, #[case] within: Duration) -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "stalled")?;
    let worker = Id::<{ Kind::Container }>::parse_name("worker")?;
    let define = |revision: Uuid| trial.define(&json!({ "local": { "containers": [idle("worker", revision)] } }));
    define(Uuid::new_v4())?;
    trial.converge().await?;
    let before = trial.running().await?;
    let next = Uuid::new_v4();
    define(next)?;

    let engine = trial.docker.host().local_socket().ok_or("the engine has no local socket")?;
    let (socket, creating) = (trial.home.path().join("docker.sock"), Pause::after(0));
    let _proxy = wire::http(&socket, engine, &creating.point, |method, uri| *method == Method::POST && uri.path().ends_with("/containers/create"))?;
    let mut applying = trial.engine(&["apply"])?.env("DOCKER_HOST", format!("unix://{}", socket.display())).spawn()?;
    let _unanswered = timeout(Duration::from_secs(20), creating.during(applying.wait())).await??;
    let staged = inventory(&trial).await?;
    assert!(staged.values().any(|(address, state, _)| address == &worker && *state == ContainerSummaryStateEnum::CREATED), "{staged:?}");
    for _ in 0..ignored {
        signal_worker(&applying, Signal::INT)?;
        let early = timeout(<Stop>::GRACE / 20, applying.wait()).await;
        assert!(early.is_err(), "the first interrupt waits for Docker: {early:?}");
    }
    signal_worker(&applying, Signal::INT)?;
    let ended = timeout(within, applying.wait()).await;
    ended.is_err().then(|| signal_worker(&applying, Signal::KILL)).transpose()?;
    assert_matches!(ExitCode::try_from(ended??), Ok(ExitCode::Unavailable | ExitCode::TempFail));
    assert_eq!(trial.running().await?, before, "what ran before the interrupted apply");
    timeout(Duration::from_secs(20), trial.converge()).await??;
    let mut recovered = inventory(&trial).await?;
    let (address, state, id) = recovered.remove(&trial.project.container_name(worker.name())).ok_or("the successor never started")?;
    assert_eq!((address, state, recovered), (worker, ContainerSummaryStateEnum::RUNNING, BTreeMap::new()));
    let cmd = Some(["sh", "-c", r#"printf '%s' "$REVISION""#].map(str::to_owned).into());
    let revision = trial.docker.output(&id, ExecConfig { cmd, ..ExecConfig::default() }).await?;
    assert_eq!(Uuid::try_parse_ascii(&revision)?, next);
    Ok(())
}

#[tokio::test]
async fn an_interrupted_session_keeps_its_checkout_until_the_previous_replacement_rolls_back() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "rollback")?;
    let home = trial.home.path();
    let socket = trial.docker.host().local_socket().ok_or("the engine has no local socket")?;
    let (creates, stops) = (home.join("create.sock"), home.join("stop.sock"));
    let (replacement, rollback) = (Fault::CrashAfter.at(0), Pause::before(0));
    let is_serving = Arc::new(AtomicBool::new(false));
    let replaces = Arc::clone(&is_serving);
    let _creates = wire::http(&creates, socket, &replacement, move |_, uri| {
        replaces.load(Ordering::Relaxed) && uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".incoming."))
    })?;
    let incoming = Arc::clone(&replacement);
    let _stops = wire::http(&stops, &creates, &rollback.point, move |method, uri| incoming.is_reached() && *method == Method::POST && uri.path().ends_with("/stop"))?;
    let docker = Docker::connect(Host::socket(&stops))?;
    let mut server = session_on(home, &docker, false).await?;
    let engine = Engine::read(ENGINE.into())?;
    let broker = SessionProcess::connect(home, &engine, &docker).await?;
    let mut lease = broker.client().await?;
    _ = lease.acquire::<IgnoredAny>(&LeaseRequest::Session(SessionKey::checkout(&trial.project.name))).await?;
    let process = ComponentKey { checkout: trial.project.name.clone(), component: "app:site/process:serve".parse()? };
    _ = lease.acquire::<()>(&LeaseRequest::Component(process)).await?;
    let project = trial.project.clone().owned_by(broker.owner(&trial.project.name));
    let up = || {
        let mut command = trial.engine(&["up"])?;
        command.env("DOCKER_HOST", format!("unix://{}", stops.display()));
        Ok::<_, io::Error>(command)
    };
    let define = |revision: Uuid| {
        let serve = json!({ "entry": ["httpd", "-f", "-p", "8080"], "port": 8080, "env": { "REVISION": revision }, "keep": { "stop": { "signal": "KILL" } } });
        trial.define(&json!({ "apps": [{ "id": "app:site", "source": { "image": { "reference": BUSYBOX } }, "processes": { "serve": serve } }] }))
    };
    define(Uuid::new_v4())?;
    let first = Up::start(&mut up()?).await?;
    let before = trial.running().await?;
    first.killed().await?;
    is_serving.store(true, Ordering::Relaxed);

    define(Uuid::new_v4())?;
    let mut replacing = up()?.spawn()?;
    assert_eq!(timeout(Duration::from_secs(20), replacement.run(replacing.wait())).await?.transpose()?, None);
    replacing.kill().await?;
    assert!(!trial.docker.replacements(&project).await?.is_empty());

    let mut recovering = up()?.spawn()?;
    let rollback = timeout(Duration::from_secs(20), rollback.during(recovering.wait())).await??;
    let pid = recovering.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("recovery ended before the interrupt")?;
    kill_process(pid, Signal::INT)?;
    let lock = EngineHome::User(home).path(Location::CheckoutLock { project: &trial.project.name });
    let ended = timeout(<Stop>::GRACE / 4, recovering.wait()).await;
    assert!(ended.is_err() && LockFile::new(lock).is_locked()?, "up released the checkout during rollback: {ended:?}");
    rollback.resume();
    let recovered = timeout(<Stop>::GRACE, recovering.wait()).await??;
    assert_matches!(ExitCode::try_from(recovered), Ok(_), "`up` ended by itself after the rollback");
    assert_eq!(trial.running().await?, before, "the process from before the replacement serves");
    assert!(trial.docker.replacements(&project).await?.is_empty());
    drop(lease);
    timeout(Duration::from_secs(20), server.wait()).await??.exit_ok()?;
    Ok(())
}
