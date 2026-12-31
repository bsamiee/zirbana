use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use bollard::models::ContainerSummaryStateEnum;
use hyper::Method;
use rstest::rstest;
use rustix::process::Signal;
use serde::de::IgnoredAny;
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::reference::{Id, Kind};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Container, local};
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
use crate::support::programs::{idle_container, site};
use crate::support::{ENGINE, Invocation, interrupt_worker, session_on, signal_client, signal_worker};

// --- [VALUES] --------------------------------------------------------------------------

const SOON: Duration = Duration::from_secs(20);

// --- [FIXTURES] ------------------------------------------------------------------------

async fn inventory(trial: &Checkout) -> Outcome<BTreeMap<String, (Id<{ Kind::Container }>, ContainerSummaryStateEnum, String)>> {
    let listed = trial.docker.summaries().await?.into_iter().map(|held| {
        let name = names(&held).next().ok_or("Docker omitted the container name")?.to_owned();
        let Some(Component::Container(address)) = Component::read(held.labels.as_ref()) else { return Err("the container belongs to no declared container".into()) };
        Ok((name, (address, held.state.ok_or("no container state")?, held.id.ok_or("no container ID")?)))
    });
    listed.collect()
}

fn declare<const COUNT: usize>(trial: &Checkout, containers: [Container; COUNT]) -> io::Result<()> { trial.declare(&trial.backend().local(local().containers(containers))) }

fn revised(name: &str, revision: Uuid) -> Container { idle_container(name).env("REVISION", revision.to_string()) }

async fn revision(trial: &Checkout, container: &str) -> Outcome<Uuid> { Ok(trial.docker.run(container, &["printenv", "REVISION"]).await?.trim_end().parse()?) }

async fn killed(trial: &Checkout, sibling: &str, point: &Arc<Failpoint>) -> Outcome {
    let next = Uuid::new_v4();
    declare(trial, [revised("web", next), idle_container("neighbor"), idle_container(sibling)])?;
    let socket = trial.path("docker.sock");
    let proxy = wire::http(&socket, trial.socket()?, point, |method, _| !matches!(*method, Method::GET | Method::HEAD))?;
    timeout(SOON, interrupt_worker(point, trial.engine(&["apply"]).through(&socket), Signal::KILL)).await??;
    drop(proxy);
    fs_err::remove_file(socket)?;

    trial.converge().await?;
    let after = inventory(trial).await?;
    trial.converge().await?;
    assert_eq!(inventory(trial).await?, after, "a repeated apply after {point} changes nothing");
    let wanted = ["web", "neighbor", sibling].map(|name| (trial.docker.project.container_name(name), ContainerSummaryStateEnum::RUNNING));
    assert_eq!(after.into_iter().map(|(name, (_, state, _))| (name, state)).collect::<BTreeMap<_, _>>(), wanted.into(), "after {point}");
    assert_eq!(revision(trial, &trial.docker.project.container_name("web")).await?, next, "after {point}");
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
                let trial = Checkout::new("cut").await?;
                declare(&trial, [revised("web", Uuid::new_v4()), idle_container("neighbor"), idle_container("left")])?;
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
async fn an_interrupted_apply_gives_the_checkout_back_though_docker_never_answers(#[case] ignored: usize, #[case] within: Duration) -> Outcome {
    let (trial, worker, next) = (Checkout::new("stalled").await?, Id::<{ Kind::Container }>::parse_name("worker")?, Uuid::new_v4());
    declare(&trial, [revised("worker", Uuid::new_v4())])?;
    trial.converge().await?;
    let before = trial.docker.components().await?;
    declare(&trial, [revised("worker", next)])?;

    let (socket, creating) = (trial.path("docker.sock"), Pause::after(0));
    let _proxy = wire::http(&socket, trial.socket()?, &creating.point, |method, uri| *method == Method::POST && uri.path().ends_with("/containers/create"))?;
    let mut applying = trial.engine(&["apply"]).through(&socket).spawn()?;
    let _unanswered = timeout(SOON, creating.during(applying.wait())).await??;
    let staged = inventory(&trial).await?;
    assert!(staged.values().any(|(address, state, _)| address == &worker && *state == ContainerSummaryStateEnum::CREATED), "{staged:?}");
    for _ in 0..ignored {
        signal_worker(applying.id(), Signal::INT)?;
        let early = timeout(<Stop>::GRACE / 20, applying.wait()).await;
        assert!(early.is_err(), "the first interrupt waits for Docker: {early:?}");
    }
    signal_worker(applying.id(), Signal::INT)?;
    let ended = timeout(within, applying.wait()).await;
    ended.is_err().then(|| signal_worker(applying.id(), Signal::KILL)).transpose()?;
    assert_matches!(ExitCode::try_from(ended??), Ok(ExitCode::Unavailable | ExitCode::TempFail));
    assert_eq!(trial.docker.components().await?, before, "what ran before the interrupted apply");
    timeout(SOON, trial.converge()).await??;
    let recovered = inventory(&trial).await?.into_values().collect::<Vec<_>>();
    assert_matches!(recovered.as_slice(), [(address, ContainerSummaryStateEnum::RUNNING, _)] if *address == worker, "{recovered:?}");
    assert_eq!(revision(&trial, &trial.docker.project.container_name("worker")).await?, next);
    Ok(())
}

#[tokio::test]
async fn an_interrupted_session_keeps_its_checkout_until_the_previous_replacement_rolls_back() -> Outcome {
    let trial = Checkout::new("rollback").await?;
    let home = trial.home.path();
    let (creates, stops) = (home.join("create.sock"), home.join("stop.sock"));
    let (replacement, rollback) = (Fault::CrashAfter.at(0), Pause::before(0));
    let is_serving = Arc::new(AtomicBool::new(false));
    let replaces = Arc::clone(&is_serving);
    let _creates = wire::http(&creates, trial.socket()?, &replacement, move |_, uri| {
        replaces.load(Ordering::Relaxed) && uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".incoming."))
    })?;
    let incoming = Arc::clone(&replacement);
    let _stops = wire::http(&stops, &creates, &rollback.point, move |method, uri| incoming.is_reached() && *method == Method::POST && uri.path().ends_with("/stop"))?;
    let docker = Docker::connect(Host::socket(&stops))?;
    let mut server = session_on(home, &docker, false).await?;
    let engine = Engine::read(ENGINE.into())?;
    let broker = SessionProcess::connect(home, &engine, &docker).await?;
    let mut lease = broker.client().await?;
    let session = SessionKey::Checkout(trial.docker.project.name.clone());
    _ = lease.acquire::<IgnoredAny>(&LeaseRequest::Session(session.clone())).await?;
    let process = ComponentKey { session, component: "app:site/process:web".parse()? };
    _ = lease.acquire::<()>(&LeaseRequest::Component(process)).await?;
    let owned = trial.docker.project(&trial.docker.project.clone().owned_by(broker.owner(&trial.docker.project.name)), NonZero::<usize>::MIN);
    let up = || -> Command {
        let mut command = trial.engine(&["up"]);
        command.through(&stops);
        command
    };
    let declare = |word: &str| trial.declare(&trial.backend().apps(site("site", word)));
    declare("first")?;
    let first = Up::start(&mut up()).await?;
    let before = trial.docker.components().await?;
    first.killed().await?;
    is_serving.store(true, Ordering::Relaxed);

    declare("second")?;
    let mut replacing = up().spawn()?;
    assert_eq!(timeout(SOON, replacement.run(replacing.wait())).await?.transpose()?, None);
    replacing.kill().await?;
    assert!(!owned.replacements().await?.is_empty());

    let mut recovering = up().spawn()?;
    let rollback = timeout(SOON, rollback.during(recovering.wait())).await??;
    signal_client(&recovering, Signal::INT)?;
    let lock = EngineHome::User(home).path(Location::CheckoutLock { project: &trial.docker.project.name });
    let ended = timeout(<Stop>::GRACE / 4, recovering.wait()).await;
    assert!(ended.is_err() && LockFile::new(lock).is_locked()?, "up released the checkout during rollback: {ended:?}");
    rollback.resume();
    let recovered = timeout(<Stop>::GRACE, recovering.wait()).await??;
    assert_matches!(ExitCode::try_from(recovered), Ok(_), "`up` ended by itself after the rollback");
    assert_eq!(trial.docker.components().await?, before, "the process from before the replacement serves");
    assert!(owned.replacements().await?.is_empty());
    drop(lease);
    timeout(SOON, server.wait()).await??.exit_ok()?;
    Ok(())
}
