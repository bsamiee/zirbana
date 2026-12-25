use core::convert::Infallible;
use core::error::Error;
use core::time::Duration;
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig, NetworkingConfig};
use jiff::Timestamp;
use rstest::rstest;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::helpers::{HelperContainer, IMAGES};
use zirbana_docker::expiry::Sweep;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, DockerError, Namespace, Project};
use zirbana_faults::{Fault, Line};

use crate::{BOUND, ENDING, Outcome, PORT, cut, echoing, engine, project, removed, shown, swept};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn waited(fault: Fault, line: &Arc<Line>) -> Outcome<()> {
    let (engine, home, project) = (engine()?, TempDir::new_in("/tmp")?, project("helpers")?);
    let spec = ContainerSpec { probe: Probe { check: Some(Check::Tcp(PORT)), within: ENDING }, ..echoing(&project, "web") };
    let id = engine.create(&spec).await?;
    engine.api().start_container(&id, None).await?;
    let (docker, wire) = cut(home.path(), line)?;
    drop(line.until_killed(docker.wait_ready(&spec, &id)).await);
    drop(docker);
    let helpers = async || engine.project_containers(&Project::helper(project.namespace.clone())).await;
    let left = helpers().await?;
    let _dropped = (fault == Fault::Dropped).then_some(wire);
    let later = Timestamp::now() + ENDING;
    let sweep = Sweep { namespace: &project.namespace, home: "", deadlines: home.path(), now: later, helpers_before: later, bound: BOUND };
    engine.remove_expired(sweep).await.map_err(shown)?;
    for helper in left.into_iter().chain(helpers().await?).filter_map(|held| held.id) {
        removed(&engine, &helper).await?;
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_wait_for_readiness_cut_at_any_write_leaves_no_helper(#[values(Fault::KilledAfter, Fault::Dropped, Fault::Unanswered)] fault: Fault) -> Outcome<()> {
    swept(fault, async |line| Box::pin(waited(fault, line)).await).await
}

#[tokio::test]
async fn a_helper_ends_with_its_owner_whatever_its_command_does() -> Outcome<()> {
    let (engine, project) = (engine()?, project("helpers")?);
    let image = engine.acquire(&IMAGES.curl, None).await?.id.to_string();
    let helper = HelperContainer::start(&engine, &project.namespace, ContainerCreateBody { image: Some(image), ..ContainerCreateBody::default() }, None).await?;
    let id = helper.id().to_owned();
    let command = ["sh", "-c", "trap '' TERM INT HUP; sleep 600"].map(str::to_owned);
    assert!(timeout(Duration::from_secs(1), helper.run(command.into(), Limits { .. })).await.is_err(), "the command outlasts its caller");
    drop(helper);
    removed(&engine, &id).await
}

#[tokio::test]
async fn a_project_is_planned_at_every_moment_of_a_helper_in_its_network_and_refused_beside_a_stranger() -> Outcome<()> {
    let (engine, project, stranger) = (engine()?, project("helped")?, project("stranger")?);
    let network = project.network().name;
    let networking_config = Some(NetworkingConfig { endpoints_config: Some([(network.clone(), EndpointSettings::default())].into()) });
    let spec = echoing(&project, "web");
    let spec = ContainerSpec { body: ContainerCreateBody { networking_config, ..spec.body }, ..spec };
    engine.ensure_network(&project.namespace, project.network()).await?;
    let image = engine.acquire(&spec.image, None).await?.id.to_string();
    let started = async |namespace: &Namespace| {
        let joining = HostConfig { network_mode: Some(network.clone()), ..HostConfig::default() };
        HelperContainer::start(&engine, namespace, ContainerCreateBody { image: Some(image.clone()), host_config: Some(joining), ..ContainerCreateBody::default() }, None).await
    };
    let planned = async || Ok::<_, Box<dyn Error>>(Plan::new(&project, core::slice::from_ref(&spec), &[], &engine.observe_project(&project, BOUND).await.map_err(shown)?));
    let helping = async {
        for _ in 0..10 {
            started(&project.namespace).await?.close().await?;
        }
        Outcome::Ok(())
    };
    let planning = async {
        loop {
            if let Err(refused) = planned().await? {
                break Outcome::<Infallible>::Err(refused.into());
            }
        }
    };
    tokio::select! {
        helped = helping => helped?,
        Err(refused) = planning => return Err(refused),
    }
    let beside = started(&stranger.namespace).await?;
    let refused = planned().await?;
    beside.close().await?;
    assert!(matches!(refused, Err(DockerError::Conflict(_))), "{refused:?} beside a container of another program");
    Ok(())
}
