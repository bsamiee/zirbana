use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;

use bollard::models::ContainerSummaryStateEnum;
use itertools::Itertools;
use rstest::rstest;
use rustix::process::Signal;
use serde::de::IgnoredAny;
use serde_json::json;
use sysexits::ExitCode;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Container, local};
use zirbana_deployment::development::sessions::{SessionKey, SessionProcess};
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_docker::{Docker, Host};
use zirbana_docker_tests::{Call, Proxy};
use zirbana_faults::{Fault, Pause, SweepError, sweep};
use zirbana_filesystem::locks::LockFile;
use zirbana_service_manager::supervision::Stop;

use crate::support::checkout::{Checkout, Up};
use crate::support::programs::{idle_container, site};
use crate::support::{ENGINE, Invocation, interrupt_worker, unique};

// --- [VALUES] --------------------------------------------------------------------------

const SOON: Duration = Duration::from_secs(20);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn serves(trial: &Checkout, revised: &str, beside: &[&str], revision: Uuid) -> Outcome {
    let declared = iter::once(&revised).chain(beside).map(|name| idle_container(name).address()).sorted().collect_vec();
    let listed = trial.docker.summaries().await?.len();
    assert_eq!((listed, trial.docker.addresses().await?), (declared.len(), declared), "containers of the checkout, all of which run");
    assert_eq!(trial.docker.inside(idle_container(revised).address(), "printenv REVISION").await?, revision.to_string(), "the revision of {revised}");
    Ok(())
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn declare<const COUNT: usize>(trial: &Checkout, containers: [Container; COUNT]) -> io::Result<()> { trial.declare(&trial.backend().local(local().containers(containers))) }
fn revised(name: &str, revision: Uuid) -> Container { idle_container(name).env("REVISION", revision.to_string()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_apply_killed_after_any_write_is_finished_by_the_next_one() -> Result<(), SweepError<Box<dyn Error>>> {
    let finished = RefCell::new(Vec::new());
    sweep(Fault::CrashAfter, 4, async |point| {
        let used = finished.borrow_mut().pop();
        let trial = match used {
            Some(trial) => trial,
            None => {
                let trial = Checkout::new("cut").await?;
                declare(&trial, [revised("web", Uuid::new_v4()), idle_container("neighbor"), idle_container("left")])?;
                trial.converge().await?;
                trial
            }
        };
        let (next, sibling) = (Uuid::new_v4(), unique("beside"));
        declare(&trial, [revised("web", next), idle_container("neighbor"), idle_container(&sibling)])?;
        let proxy = trial.proxy()?;
        let interception = proxy.intercept(point, Call::is_write)?;
        timeout(SOON, interrupt_worker(point, trial.engine(&["apply"]).through(&proxy.socket))).await??;
        drop(interception);

        trial.converge().await?;
        serves(&trial, "web", &["neighbor", &sibling], next).await?;
        let after = trial.docker.components().await?;
        trial.converge().await?;
        assert_eq!(trial.docker.components().await?, after, "a repeated apply changes nothing");
        finished.borrow_mut().push(trial);
        Ok(())
    })
    .await
}

#[rstest]
#[case::once(0, <Stop>::GRACE + Duration::from_secs(2))]
#[case::twice(1, <Stop>::GRACE / 4)]
#[tokio::test]
async fn an_interrupted_apply_gives_the_checkout_back_though_docker_never_answers(#[case] ignored: usize, #[case] within: Duration) -> Outcome {
    let (trial, next) = (Checkout::new("stalled").await?, Uuid::new_v4());
    declare(&trial, [revised("worker", Uuid::new_v4())])?;
    trial.converge().await?;
    let before = trial.docker.components().await?;
    declare(&trial, [revised("worker", next)])?;

    let (proxy, creating) = (trial.proxy()?, Pause::after(0));
    let _interception = proxy.intercept(&creating.point, Call::is_create)?;
    let mut applying = trial.engine(&["apply"]).through(&proxy.socket).start()?;
    let _unanswered = applying.paused(creating).await?;
    let staged = trial.docker.summaries().await?;
    assert!(staged.iter().any(|container| container.state == Some(ContainerSummaryStateEnum::CREATED)), "{staged:?}");
    for _ in 0..ignored {
        applying.signal_worker(Signal::INT)?;
        applying.until(sleep(<Stop>::GRACE / 20)).await.map_err(|ended| format!("the first interrupt waits for Docker: {ended}"))?;
    }
    applying.signal_worker(Signal::INT)?;
    let ended = applying.ended(within).await?;
    assert_matches!(ExitCode::try_from(ended.status), Ok(ExitCode::Unavailable | ExitCode::TempFail), "{ended:?}");
    assert_eq!(trial.docker.components().await?, before, "what ran before the interrupted apply");
    timeout(SOON, trial.converge()).await??;
    serves(&trial, "worker", &[], next).await
}

#[tokio::test]
async fn an_interrupted_session_keeps_its_checkout_until_the_previous_replacement_rolls_back() -> Outcome {
    let (trial, engine) = (Checkout::new("rollback").await?, Engine::read(ENGINE.into())?);
    let creates = trial.proxy()?;
    let stops = Proxy::new(&creates.socket)?;
    let (replacement, rollback) = (Fault::CrashAfter.at(1), Pause::before(0));
    let _creating = creates.intercept(&replacement, |call| matches!(call, Call::Create { name: Some(name) } if name.contains(".incoming.")))?;
    let replaced = Arc::clone(&replacement);
    let _stopping = stops.intercept(&rollback.point, move |call| replaced.is_reached() && call.is_stop())?;
    let mut server = trial.session_through(&stops.socket).await?;
    let broker = SessionProcess::connect(trial.home.path(), &engine, &Docker::connect(Host::socket(&stops.socket))?).await?;
    let sessions = broker.endpoint().connect().await?.ok_or("the session process has ended")?;
    let request = json!({ "session": SessionKey::Checkout(trial.project.name.clone()), "servers": null });
    let (mut lease, _) = sessions.lease::<IgnoredAny>(&request).await?;
    _ = lease.perform::<IgnoredAny>(&json!({ "hold": [site("site", "first").select("web").address()] })).await?;
    let owned = trial.docker.project(&trial.project.clone().owned_by(broker.owner(&trial.project.name)), NonZero::<usize>::MIN);
    let declare = |word: &str| trial.declare(&trial.backend().apps(site("site", word)));
    declare("first")?;
    let first = Up::start(trial.engine(&["up"]).through(&stops.socket)).await?;
    let before = trial.docker.components().await?;
    first.killed().await?;

    declare("second")?;
    let mut replacing = trial.engine(&["up"]).through(&stops.socket).start()?;
    replacing.until(replacement.reached()).await?;
    replacing.killed().await?;
    assert_ne!(owned.replacements().await?, BTreeSet::new(), "what the killed session was replacing");

    let mut recovering = trial.engine(&["up"]).through(&stops.socket).start()?;
    let rollback = recovering.paused(rollback).await?;
    recovering.signal(Signal::INT)?;
    recovering.until(sleep(<Stop>::GRACE / 4)).await?;
    let lock = EngineHome::User(trial.home.path()).path(Location::CheckoutLock { project: &trial.project.name });
    assert!(LockFile::new(lock).is_locked()?, "`up` released the checkout during rollback");
    rollback.resume();
    let recovered = recovering.ended(<Stop>::GRACE).await?;
    assert_matches!(ExitCode::try_from(recovered.status), Ok(_), "`up` ended by itself after the rollback: {recovered:?}");
    assert_eq!(trial.docker.components().await?, before, "the process from before the replacement serves");
    assert_eq!(owned.replacements().await?, BTreeSet::new(), "replacements after the rollback");
    drop(lease);
    timeout(SOON, server.wait()).await??.exit_ok()?;
    Ok(())
}
