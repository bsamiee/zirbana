use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

use bollard::models::{ContainerSummaryStateEnum, ExecConfig};
use futures::future::OptionFuture;
use hyper::Method;
use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::json;
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::reference::{Id, Kind};
use zirbana_deployment::development::sessions::Broker;
use zirbana_deployment::host::Engine;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::ownership::labelled;
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Host, Label};
use zirbana_faults::{Broken, Fault, Line, sweep, wire};
use zirbana_filesystem::locks::Lock;
use zirbana_leases::LeaseKey;
use zirbana_service_manager::supervision::Stop;

use crate::support::checkout::{Checkout, served};
use crate::support::endpoint::local_docker;
use crate::support::{BUSYBOX, ENGINE, interrupt_worker, session_on, signal_worker};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn inventory(trial: &Checkout) -> Result<BTreeMap<String, (Id<{ Kind::Container }>, ContainerSummaryStateEnum, String)>, Box<dyn Error>> {
    let listed = trial.docker.project_containers(&trial.project).await?.into_iter().map(|held| {
        let name = names(&held).next().ok_or("Docker omitted the container name")?.to_owned();
        let address = labelled(held.labels.as_ref(), Label::Name).ok_or("no container address")?.parse()?;
        Ok((name, (address, held.state.ok_or("no container state")?, held.id.ok_or("no container ID")?)))
    });
    listed.collect()
}

async fn cut(trial: &Checkout, line: &Arc<Line>, signal: Signal) -> Result<(), Box<dyn Error>> {
    let container = Id::<{ Kind::Container }>::parse_name;
    let (web, neighbor, gone, new) = (container("web")?, container("neighbor")?, container("gone")?, container("new")?);
    let fetch = |host: &str| ["wget".to_owned(), "-qO-".to_owned(), format!("http://{host}/")];
    let idle = |id: &Id<{ Kind::Container }>| json!({ "id": id, "image": BUSYBOX, "command": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } });
    let define = |revision: Uuid, sibling: &Id<{ Kind::Container }>| {
        let serving = json!({
            "id": web, "image": BUSYBOX, "env": { "REVISION": revision.to_string() },
            "command": ["sh", "-c", r#"printf '%s' "$REVISION" > /tmp/index.html && exec httpd -f -h /tmp"#],
            "keep": { "ready": { "exec": fetch("127.0.0.1"), "within": "20s" }, "stop": { "signal": "KILL" } }
        });
        trial.define(&json!({ "local": { "containers": [serving, idle(&neighbor), idle(sibling)] } }))
    };
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    define(first, &gone)?;
    trial.converge().await?;
    let peer = trial.docker.container(&trial.project.container_name(neighbor.name())).await?.and_then(|held| held.id).ok_or("no neighbor ID")?;
    let served = async || -> Result<Uuid, Box<dyn Error>> {
        let cmd = Some(fetch(web.name().as_ref()).into());
        let answer = trial.docker.output(&peer, ExecConfig { cmd, ..ExecConfig::default() }).await?;
        Ok(Uuid::try_parse_ascii(&answer)?)
    };
    assert_eq!(served().await?, first, "{line}");

    define(second, &new)?;
    let engine = trial.docker.host().local_socket().ok_or("the engine has no local socket")?;
    let socket = trial.home.path().join("docker.sock");
    let proxy = wire::http(&socket, engine, line, |method, _| !matches!(*method, Method::GET | Method::HEAD))?;
    let mut command = trial.engine(&["apply"])?;
    command.env("DOCKER_HOST", format!("unix://{}", socket.display()));
    let interrupted = timeout(Duration::from_secs(20), interrupt_worker(line, &mut command, signal)).await??;
    drop(proxy);
    fs_err::remove_file(socket)?;
    let recovery = interrupted.then(async || {
        let during = served().await?;
        assert!([first, second].contains(&during), "{line} served {during}, replacing {first} with {second}");
        trial.converge().await
    });
    OptionFuture::from(recovery).await.transpose()?;
    assert_eq!(served().await?, second, "after {line}, interrupted={interrupted}");
    let after = inventory(trial).await?;
    trial.converge().await?;
    assert_eq!(inventory(trial).await?, after, "a repeated apply after {line} changes nothing");
    let wanted = [web, neighbor, new].map(|id| (trial.project.container_name(id.name()), (id, ContainerSummaryStateEnum::RUNNING)));
    let installed = after.into_iter().map(|(name, (address, state, _))| (name, (address, state))).collect::<BTreeMap<_, _>>();
    assert_eq!(installed, wanted.into(), "after {line}, interrupted={interrupted}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::killed_after_write(Fault::KilledAfter, Signal::KILL)]
#[case::interrupted_during_write(Fault::Dropped, Signal::INT)]
#[tokio::test]
async fn an_interrupted_apply_keeps_serving_and_the_next_one_finishes(#[case] fault: Fault, #[case] signal: Signal) -> Result<(), Broken<Box<dyn Error>>> {
    let idle = RefCell::new(Vec::new());
    sweep(fault, 4, async |line| {
        let held = idle.borrow_mut().pop();
        let trial = match held {
            Some(held) => held,
            None => Checkout::new(&local_docker().await?, "cut")?,
        };
        cut(&trial, line, signal).await?;
        idle.borrow_mut().push(trial);
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[case::grace(None)]
#[case::second_interrupt(Some(<Stop>::GRACE / 4))]
#[tokio::test]
async fn a_stalled_create_reply_does_not_hold_the_checkout_after_interrupt(#[case] again: Option<Duration>) -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "stalled")?;
    let worker = Id::<{ Kind::Container }>::parse_name("worker")?;
    let define = |revision: Uuid| {
        let container = json!({
            "id": worker, "image": BUSYBOX, "env": { "REVISION": revision },
            "command": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } }
        });
        trial.define(&json!({ "local": { "containers": [container] } }))
    };
    define(Uuid::new_v4())?;
    trial.converge().await?;
    let before = trial.running().await?;
    let next = Uuid::new_v4();
    define(next)?;

    let engine = trial.docker.host().local_socket().ok_or("the engine has no local socket")?;
    let (socket, line) = (trial.home.path().join("docker.sock"), Arc::new(Line::new(Fault::KilledAfter, 0)));
    let _proxy = wire::http(&socket, engine, &line, |method, uri| *method == Method::POST && uri.path().ends_with("/containers/create"))?;
    let mut applying = trial.engine(&["apply"])?.env("DOCKER_HOST", format!("unix://{}", socket.display())).spawn()?;
    assert_eq!(timeout(Duration::from_secs(20), line.until_killed(applying.wait())).await?.transpose()?, None);
    let staged = inventory(&trial).await?;
    assert!(staged.values().any(|(address, state, _)| address == &worker && *state == ContainerSummaryStateEnum::CREATED), "{staged:?}");
    signal_worker(&applying, Signal::INT)?;
    let within = again.unwrap_or(<Stop>::GRACE + Duration::from_secs(2));
    let ended = match (timeout(within, applying.wait()).await, again) {
        (Err(_), Some(budget)) => {
            signal_worker(&applying, Signal::INT)?;
            timeout(budget, applying.wait()).await
        }
        (ended, _) => ended,
    };
    let status = match ended {
        Ok(status) => status?,
        Err(elapsed) => {
            signal_worker(&applying, Signal::KILL)?;
            applying.wait().await?;
            return Err(elapsed.into());
        }
    };
    assert_matches!(ExitCode::try_from(status), Ok(ExitCode::Unavailable | ExitCode::TempFail));
    assert_eq!(trial.running().await?, before);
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
    let (replacement, rollback) = (Arc::new(Line::new(Fault::KilledAfter, 0)), Arc::new(Line::new(Fault::Held, 0)));
    let _creates = wire::http(&creates, socket, &replacement, |_, uri| uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".incoming.")))?;
    let incoming = Arc::clone(&replacement);
    let _stops = wire::http(&stops, &creates, &rollback, move |method, uri| incoming.intercepted() && *method == Method::POST && uri.path().ends_with("/stop"))?;
    let docker = Docker::connect(Host::socket(&stops))?;
    let mut server = session_on(home, &docker, false).await?;
    let engine = Engine::read(ENGINE.into())?;
    let broker = Broker::connect(home, &engine, &docker).await?;
    let lease = broker.hold(&LeaseKey::try_new(&trial.project.name)?).await?;
    let project = trial.project.clone().owned_by(broker.owner(&trial.project.name)?);
    let up = || trial.engine(&["up"]).and_then(|mut command| command.env("DOCKER_HOST", format!("unix://{}", stops.display())).spawn());
    let define = |revision: Uuid| {
        let serve = json!({ "entry": ["httpd", "-f", "-p", "8080"], "port": 8080, "env": { "REVISION": revision }, "keep": { "stop": { "signal": "KILL" } } });
        trial.define(&json!({ "apps": [{ "id": "app:site", "source": { "image": { "reference": BUSYBOX } }, "processes": { "serve": serve } }] }))
    };
    define(Uuid::new_v4())?;
    let mut first = up()?;
    let mut output = BufReader::new(first.stdout.take().ok_or("up has no output")?).lines();
    let ready = async {
        while served(&output.next_line().await?.ok_or("the first session ended before serving")?).is_none() {}
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(Duration::from_mins(1), ready).await??;
    let before = trial.running().await?;
    first.kill().await?;

    define(Uuid::new_v4())?;
    let mut replacing = up()?;
    assert_eq!(timeout(Duration::from_secs(20), replacement.until_killed(replacing.wait())).await?.transpose()?, None);
    replacing.kill().await?;
    assert!(!trial.docker.replacements(&project).await?.is_empty());

    let mut recovering = up()?;
    assert_eq!(timeout(Duration::from_secs(20), rollback.until_killed(recovering.wait())).await?.transpose()?, None);
    let pid = recovering.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("recovery ended before the interrupt")?;
    kill_process(pid, Signal::INT)?;
    let lock = EngineHome::User(home).path(Location::CheckoutLock { project: &trial.project.name });
    let ended = timeout(<Stop>::GRACE / 4, recovering.wait()).await;
    assert!(ended.is_err() && Lock::is_held(&lock)?, "up released the checkout during rollback: {ended:?}");
    rollback.release();
    timeout(<Stop>::GRACE, recovering.wait()).await??;
    assert_eq!(trial.running().await?, before);
    assert!(trial.docker.replacements(&project).await?.is_empty());
    drop(lease);
    timeout(Duration::from_secs(20), server.wait()).await??.exit_ok()?;
    Ok(())
}
