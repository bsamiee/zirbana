use core::{assert_matches, future::pending, net::Ipv4Addr, time::Duration};
use std::{collections::HashMap, sync::Arc};

use bollard::models::HostConfig;
use futures::future::join;
use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::{sync::oneshot, time::timeout};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::{Container, temporary};
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{ContainerSpec, DockerError, Label};
use zirbana_docker_tests::Call;
use zirbana_faults::{Failpoint, Fault};

use super::{Cut, ENDING, ORDERS, Outcome, PORT, Shop, at_each_write};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn asked(client: &temporary::Container, name: &str) -> Outcome<Vec<u8>> {
    const ASKING: &str = "until printf %s \"$1\" | nc \"$2\" \"$3\" | grep .; do sleep 0.1; done";
    let (order, port) = (str::from_utf8(ORDERS)?, PORT.to_string());
    Ok(client.commands().within(ENDING).exec(["sh", "-c", ASKING, "sh", order, name, &port]).await?.trim_ascii_end().to_vec())
}

async fn asked_while_answering(listener: &TcpListener, client: &temporary::Container, name: &str) -> Outcome<Vec<u8>> {
    let answering = async {
        let (mut socket, _) = listener.accept().await?;
        let mut order = [0; ORDERS.len()];
        socket.read_exact(&mut order).await?;
        order.make_ascii_uppercase();
        socket.write_all(&order).await
    };
    let (answered, asked) = timeout(2 * ENDING, join(answering, asked(client, name))).await?;
    answered?;
    asked
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn interrupted_readiness_probes_leave_no_helper_containers(#[values(Fault::CrashAfter, Fault::Cancellation, Fault::LostReply)] fault: Fault) -> Outcome<()> {
    at_each_write(fault, async |point: &Arc<Failpoint>| {
        let (home, shop) = (TempDir::new_in("/tmp")?, Shop::open("helpers")?);
        let id = shop.install(&ContainerSpec { probe: Probe { check: Some(Check::Tcp(PORT)), within: ENDING, .. }, ..shop.echoing("web") }).await?;
        let web = shop.container(&id).await?.ok_or("the container is gone")?;
        let cut = shop.cut(point, Call::is_write)?;
        let readiness = cut.run(cut.wait_ready(&web)).await?;
        let Cut { shop: docker, wire, .. } = cut;
        drop(docker);
        let left = shop.helpers().summaries().await?;
        let _dropped = (fault == Fault::Cancellation).then_some(wire);
        shop.remove_expired(home.path(), Timestamp::now() + Duration::from_hours(1)).await?;
        for helper in left.into_iter().chain(shop.helpers().summaries().await?).filter_map(|held| held.id) {
            shop.removed(&helper).await?;
        }
        assert_matches!((point.is_reached(), readiness), (true, _) | (false, Some(Ok(()))), "readiness of {id} at {point}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_isolated_container_has_its_volume_alone_and_goes_also_when_its_caller_leaves() -> Outcome<()> {
    let shop = Shop::open("isolated")?;
    let (web, alone) = (shop.install(&shop.storing("web")).await?, shop.storing("alone"));
    let is_running = async |started: &Container| Ok::<_, DockerError>(started.is_running());
    assert_matches!(shop.isolated(&alone, is_running).await, Err(DockerError::VolumeInUse { container, .. }) if container == web, "its volume is mounted by {web}");
    shop.stop(&web).await?;
    assert!(shop.isolated(&alone, is_running).await?, "the container serves its caller");
    assert_eq!(shop.container(&alone.name).await?, None, "the container after its work");

    let (sender, started) = oneshot::channel();
    let working = shop.isolated(&alone, async |container: &Container| {
        drop(sender.send(container.id.clone()));
        pending::<Result<(), DockerError>>().await
    });
    tokio::select! {
        ended = working => return Err(format!("the work ended first: {ended:?}").into()),
        started = timeout(ENDING, started) => drop(started??),
    }
    timeout(ENDING, shop.finished()).await?;
    assert_eq!(shop.container(&alone.name).await?, None, "the container of a caller that left");
    Ok(())
}

#[tokio::test]
async fn a_relay_outlasts_a_plan_of_its_project_and_the_loss_of_its_container() -> Outcome<()> {
    let (shop, listener) = (Shop::open("relay")?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?);
    shop.ensure_network(shop.project.network()).await?;
    let relay = shop.relay("orders", PORT, listener.local_addr()?).await?;
    let label = HashMap::from([("label".to_owned(), vec![format!("{}={}", shop.project.namespace.key(Label::Project), shop.project)])]);
    let relaying = async || Outcome::Ok(shop.containers(label.clone()).await?.into_iter().filter_map(|held| held.id).exactly_one().map_err(|relays| relays.to_string())?);
    let first = relaying().await?;
    shop.converge(&Desired::default()).await?;
    assert_eq!(relaying().await?, first, "a plan without containers leaves the relay alone");

    shop.remove(&first).await?;
    let client = temporary::Container::in_network(&shop, shop.project.network().name).await?;
    let answer = client.scoped(async |client| asked_while_answering(&listener, client, "orders").await).await?;
    assert_eq!(answer, ORDERS.to_ascii_uppercase(), "the relay starts again");
    let second = relaying().await?;
    drop(relay);
    shop.removed(&second).await
}

#[tokio::test]
async fn a_relay_answers_to_the_name_of_a_container_until_it_steps_back() -> Outcome<()> {
    let (shop, listener) = (Shop::open("stand-in")?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?);
    let web = shop.install(&shop.service("web", None, HostConfig::default())).await?;
    let relay = shop.relay("relay", PORT, listener.local_addr()?).await?;
    let client = temporary::Container::in_network(&shop, shop.project.network().name).await?;
    let asking = client.scoped(async |client| {
        let before = asked(client, "web").await?;
        relay.stand_in(&web).await?;
        let is_running = shop.container(&web).await?.is_some_and(|web| web.is_running());
        let beside = asked_while_answering(&listener, client, "web").await?;
        let returned = relay.step_back(&web).await?;
        assert_eq!((is_running, returned.is_running(), returned.id), (false, true, web));
        Outcome::Ok([before, beside, asked(client, "web").await?])
    });
    assert_eq!(asking.await?, [ORDERS.to_vec(), ORDERS.to_ascii_uppercase(), ORDERS.to_vec()]);
    Ok(())
}
