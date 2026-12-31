use core::net::Ipv4Addr;
use core::{assert_matches, future::pending};
use std::{collections::HashMap, sync::Arc};

use futures::future::join;
use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::{sync::oneshot, time::timeout};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::{Container, temporary};
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{ContainerSpec, DockerError, Label, Project};
use zirbana_faults::{Failpoint, Fault};

use super::{BOUND, ENDING, ORDERS, Outcome, PORT, at_each_write, cut, echoing, mounted_web, project, remove_expired, removed};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn interrupted_readiness_probes_leave_no_helper_containers(#[values(Fault::CrashAfter, Fault::Cancellation, Fault::LostReply)] fault: Fault) -> Outcome<()> {
    let probed = project("probed")?;
    let web = ContainerSpec { probe: Probe { check: Some(Check::Tcp(PORT)), within: ENDING, .. }, ..echoing(&probed.project, "web") };
    let id = probed.install(&web).await?;
    let trial = async |point: &Arc<Failpoint>| {
        let (home, engine) = (TempDir::new_in("/tmp")?, project("helpers")?);
        let (docker, wire) = cut(&engine, point)?;
        let readiness = Box::pin(point.run(docker.wait_ready(&web, &id))).await;
        drop(docker);
        let helpers = async || engine.project(&Project::helper(engine.project.namespace.clone()), BOUND).summaries().await;
        let left = helpers().await?;
        let _dropped = (fault == Fault::Cancellation).then_some(wire);
        remove_expired(&engine, home.path(), Timestamp::now() + ENDING).await?;
        for helper in left.into_iter().chain(helpers().await?).filter_map(|held| held.id) {
            removed(&engine, &helper).await?;
        }
        assert_matches!((point.is_reached(), readiness), (true, _) | (false, Some(Ok(()))), "readiness of {id} at {point}");
        Ok(())
    };
    at_each_write(fault, trial).await
}

#[tokio::test]
async fn an_isolated_container_has_its_volume_alone_and_goes_also_when_its_caller_leaves() -> Outcome<()> {
    let engine = project("isolated")?;
    let web = engine.install(&mounted_web(&engine.project)?).await?;
    let alone = ContainerSpec { name: engine.project.container_name("alone"), identity: "alone".to_owned(), ..mounted_web(&engine.project)? };
    let is_running = async |started: &Container| Ok::<_, DockerError>(started.is_running());
    assert_matches!(engine.isolated(&alone, is_running).await, Err(DockerError::VolumeInUse { container, .. }) if container == web, "its volume is mounted by {web}");
    engine.stop(&web).await?;
    assert!(engine.isolated(&alone, is_running).await?, "the container serves its caller");
    assert_eq!(engine.container(&alone.name).await?, None, "the container after its work");

    let (sender, started) = oneshot::channel();
    let working = engine.isolated(&alone, async |container: &Container| {
        drop(sender.send(container.id.clone()));
        pending::<Result<(), DockerError>>().await
    });
    tokio::select! {
        ended = working => return Err(format!("the work ended first: {ended:?}").into()),
        started = timeout(ENDING, started) => drop(started??),
    }
    timeout(ENDING, engine.finished()).await?;
    assert_eq!(engine.container(&alone.name).await?, None, "the container of a caller that left");
    Ok(())
}

#[tokio::test]
async fn a_relay_outlasts_a_plan_of_its_project_and_the_loss_of_its_container() -> Outcome<()> {
    const ASKING: &str = "until printf %s \"$1\" | nc orders \"$2\" | grep .; do sleep 0.1; done";
    let (engine, listener) = (project("relay")?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?);
    engine.ensure_network(engine.project.network()).await?;
    let relay = engine.relay(PORT, listener.local_addr()?).await?;
    relay.answer_to("orders").await?;
    let label = HashMap::from([("label".to_owned(), vec![format!("{}={}", engine.project.namespace.key(Label::Project), engine.project)])]);
    let relaying = async || Outcome::Ok(engine.containers(label.clone()).await?.into_iter().filter_map(|held| held.id).exactly_one().map_err(|relays| relays.to_string())?);
    let first = relaying().await?;
    engine.converge(&Desired::default()).await?;
    assert_eq!(relaying().await?, first, "a plan without containers leaves the relay alone");

    engine.remove(&first).await?;
    let answering = async {
        let (mut socket, _) = listener.accept().await?;
        let mut order = [0; ORDERS.len()];
        socket.read_exact(&mut order).await?;
        socket.write_all(&order).await?;
        Outcome::Ok(())
    };
    let client = temporary::Container::in_network(&engine, engine.project.network().name).await?;
    let command = ["sh", "-c", ASKING, "sh", str::from_utf8(ORDERS)?, &PORT.to_string()].map(str::to_owned).into();
    let asking = client.scoped(async |helper| helper.run(command, Limits { within: ENDING, .. }).await);
    let (answered, asked) = timeout(2 * ENDING, join(answering, asking)).await?;
    answered?;
    assert_eq!(asked?.stdout.trim_ascii_end(), ORDERS, "the relay starts again");
    let second = relaying().await?;
    drop(relay);
    removed(&engine, &second).await
}
