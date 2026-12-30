use core::error::Error;
use core::net::Ipv4Addr;
use core::{assert_matches, future::pending, pin::pin};
use std::{collections::HashMap, sync::Arc};

use http::Method;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::{sync::oneshot, time};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::{Container, temporary};
use zirbana_docker::projects::plan::{Change, Plan, Policy};
use zirbana_docker::projects::replacement::Member;
use zirbana_docker::relay::Relay;
use zirbana_docker::{Conflict, ConflictOwner, ContainerSpec, Docker, DockerError, Host, Label, NotReady, Project};
use zirbana_docker_tests::engine_socket;
use zirbana_faults::{Failpoint, Fault, Pause, wire};

use super::{BOUND, ENDING, ORDERS, Outcome, PORT, at_each_write, cut, echoing, engine, mounted_web, planned, printing, project, refusal, remove_expired, removed, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Relayed {
    engine: Docker,
    project: Project,
    listener: TcpListener,
}

impl Relayed {
    async fn new() -> Outcome<Self> {
        let relayed = Self { engine: engine()?, project: project("relay")?, listener: TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await? };
        relayed.engine.ensure_network(&relayed.project.namespace, relayed.project.network()).await?;
        Ok(relayed)
    }

    async fn open(&self) -> Outcome<Relay> {
        let relay = self.engine.relay(&self.project, PORT, self.listener.local_addr()?).await?;
        Ok(relay.answer_to("orders").await.map(|()| relay)?)
    }

    async fn container(&self) -> Outcome<Option<String>> {
        let label = format!("{}={}", self.project.namespace.key(Label::Project), self.project);
        let listed = self.engine.containers(HashMap::from([("label".to_owned(), vec![label])])).await?;
        let ids = listed.into_iter().filter_map(|held| held.id);
        Ok(ids.at_most_one().map_err(|several| format!("expected one relay, found {}", several.format(", ")))?)
    }

    async fn ask(&self) -> Outcome<Vec<u8>> {
        let script = "until printf %s \"$1\" | nc orders \"$2\" | grep .; do sleep 0.1; done";
        let command = ["sh", "-c", script, "sh", str::from_utf8(ORDERS)?, &PORT.to_string()].map(str::to_owned);
        let client = temporary::Container::in_network(&self.engine, &self.project.namespace, self.project.network().name).await?;
        let asked = client.scoped(async |helper| helper.run(command.into(), Limits { within: ENDING, .. }).await).await?;
        Ok(asked.stdout.trim_ascii_end().to_vec())
    }

    async fn answer(&self) -> Outcome<Vec<u8>> {
        let answering = async {
            let (mut socket, _) = self.listener.accept().await?;
            let mut order = [0; ORDERS.len()];
            socket.read_exact(&mut order).await?;
            socket.write_all(&order).await?;
            Ok::<_, Box<dyn Error>>(())
        };
        let mut asking = pin!(self.ask());
        tokio::select! {
            asked = &mut asking => asked,
            answered = answering => {
                answered?;
                asking.await
            }
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn interrupted_readiness_probes_leave_no_helper_containers(#[values(Fault::CrashAfter, Fault::Cancellation, Fault::LostReply)] fault: Fault) -> Outcome<()> {
    let (engine, web) = (engine()?, echoing(&project("probed")?, "web"));
    let id = engine.converge(&web).await.map_err(shown)?;
    let trial = async |point: &Arc<Failpoint>| {
        let (home, project) = (TempDir::new_in("/tmp")?, project("helpers")?);
        let (docker, wire) = cut(home.path(), point)?;
        let probed = ContainerSpec { project: project.clone(), probe: Probe { check: Some(Check::Tcp(PORT)), within: ENDING, .. }, ..web.clone() };
        let readiness = Box::pin(point.run(docker.wait_ready(&probed, &id))).await;
        drop(docker);
        let helpers = async || engine.project_containers(&Project::helper(project.namespace.clone())).await;
        let left = helpers().await?;
        let _dropped = (fault == Fault::Cancellation).then_some(wire);
        remove_expired(&engine, &project, home.path(), Timestamp::now() + ENDING).await.map_err(shown)?;
        for helper in left.into_iter().chain(helpers().await?).filter_map(|held| held.id) {
            removed(&engine, &helper).await?;
        }
        assert_matches!((point.is_reached(), readiness), (true, _) | (false, Some(Ok(()))), "readiness of {id} at {point}");
        Ok(())
    };
    at_each_write(fault, trial).await
}

#[tokio::test(flavor = "current_thread")]
async fn readiness_timeouts_remove_helpers_even_during_creation() -> Outcome<()> {
    let (engine, project, home) = (engine()?, project("helpers")?, TempDir::new_in("/tmp")?);
    let spec = echoing(&project, "web");
    let id = engine.converge(&spec).await.map_err(shown)?;
    let socket = home.path().join("probe");
    let attach = Pause::before(0);
    let _wire = wire::http(&socket, engine_socket()?, &attach.point, |method, uri| *method == Method::POST && uri.path().ends_with("/attach"))?;
    let docker = Docker::connect(Host::socket(&socket))?;
    let probed = ContainerSpec { probe: Probe { check: Some(Check::Tcp(PORT)), within: ENDING, .. }, ..spec };
    let mut waiting = pin!(docker.wait_ready(&probed, &id));
    let attach = time::timeout(ENDING, attach.during(&mut waiting)).await??;
    let helpers = engine.project_containers(&Project::helper(project.namespace)).await?;
    let [created] = helpers.as_array::<1>().ok_or_else(|| format!("expected one helper for {id}, found {helpers:?}"))?;
    let helper = created.id.as_deref().ok_or("the probe helper has no ID")?;
    time::pause();
    time::advance(probed.probe.within).await;
    time::resume();
    let refused = time::timeout(ENDING, waiting).await;
    attach.resume();
    time::timeout(ENDING, docker.finished()).await?;
    removed(&engine, helper).await?;
    assert_matches!(refused?, Err(DockerError::NotReady { name, reason: NotReady::Unprobed }) if name == probed.name);
    Ok(())
}

#[tokio::test]
async fn dropping_a_helper_removes_it_even_when_its_command_ignores_signals() -> Outcome<()> {
    let (engine, project) = (engine()?, project("helpers")?);
    let helper = temporary::Container::in_network(&engine, &project.namespace, "none".to_owned()).await?;
    let id = helper.id().to_owned();
    let _command = printing(&engine, &id, "trap '' TERM INT HUP; echo; exec tail -f /dev/null").await?;
    drop(helper);
    removed(&engine, &id).await
}

#[tokio::test]
async fn an_isolated_container_has_its_volume_alone_and_goes_also_when_its_caller_leaves() -> Outcome<()> {
    let (engine, project) = (engine()?, project("isolated")?);
    let web = engine.converge(&mounted_web(&project)?).await.map_err(shown)?;
    let alone = ContainerSpec { name: project.container_name("alone"), identity: "alone".to_owned(), ..mounted_web(&project)? };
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
        started = time::timeout(ENDING, started) => drop(started??),
    }
    time::timeout(ENDING, engine.finished()).await?;
    assert_eq!(engine.container(&alone.name).await?, None, "the container of a caller that left");
    Ok(())
}

#[tokio::test]
async fn a_relay_outlasts_a_plan_of_its_project_and_the_loss_of_its_container() -> Outcome<()> {
    let relayed = Relayed::new().await?;
    let relay = relayed.open().await?;
    let container = relayed.container().await?.ok_or("the relay has no container")?;
    let observed = relayed.engine.observe_project(&relayed.project, BOUND).await.map_err(shown)?;
    relayed.engine.apply_plan(Plan::new(&[], &[], &observed, &Policy::default())?, BOUND).await.map_err(shown)?;
    assert_eq!(relayed.container().await?.as_ref(), Some(&container), "a plan without containers leaves the relay alone");

    relayed.engine.remove(&container).await?;
    assert_eq!(relayed.answer().await?, ORDERS, "the relay starts again");
    let container = relayed.container().await?.ok_or("the relay has no other container")?;
    drop(relay);
    removed(&relayed.engine, &container).await
}

#[tokio::test]
async fn a_relay_stands_in_for_a_container_and_gives_its_name_back_when_it_is_ready() -> Outcome<()> {
    let relayed = Relayed::new().await?;
    let Relayed { engine, project, listener } = &relayed;
    let named = json!({ "NetworkingConfig": { "EndpointsConfig": { (project.network().name): { "Aliases": ["orders"] } } } });
    let id = engine.converge(&with_settings(echoing(project, "web"), named)?).await.map_err(shown)?;
    let is_served = async || Ok::<_, Box<dyn Error>>(engine.container(&id).await?.as_ref().is_some_and(Container::is_running));

    let relay = engine.relay(project, PORT, listener.local_addr()?).await?;
    relay.stand_in(&id).await?;
    assert_eq!((relayed.answer().await?.as_slice(), is_served().await?), (ORDERS, false), "the socket answers in place of {id}");

    let returned = relay.step_back(&id).await?.id;
    assert_eq!((relayed.ask().await?.as_slice(), is_served().await?, relayed.container().await?), (ORDERS, true, Some(returned)), "the container answers again, alone");
    Ok(())
}

#[tokio::test]
async fn planning_allows_transient_project_helpers_and_refuses_foreign_endpoints() -> Outcome<()> {
    let (engine, project, stranger) = (engine()?, project("helped")?, project("stranger")?);
    let network = project.network().name;
    let spec = with_settings(echoing(&project, "web"), json!({ "NetworkingConfig": { "EndpointsConfig": { (network.as_str()): {} } } }))?;
    engine.ensure_network(&project.namespace, project.network()).await?;
    let helper = temporary::Container::in_network(&engine, &project.namespace, network.clone()).await?;
    let change = planned(&engine, &spec).await;
    helper.close().await?;
    assert_eq!(change?, Change::Install(nev![Member { spec: spec.clone(), .. }]));

    let beside = temporary::Container::in_network(&engine, &stranger.namespace, network.clone()).await?;
    let refused = refusal(engine.converge(&spec).await)?;
    let expected = Conflict { name: network, owner: ConflictOwner::ForeignEndpoint(beside.id().to_owned()) };
    beside.close().await?;
    assert_matches!(refused, DockerError::Conflict(conflicts) if conflicts == nev![expected]);
    Ok(())
}
