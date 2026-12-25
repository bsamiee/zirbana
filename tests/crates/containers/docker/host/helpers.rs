use core::assert_matches;
use core::pin::pin;
use core::time::Duration;
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, HostConfig};
use jiff::Timestamp;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::helpers::{HelperContainer, IMAGES};
use zirbana_docker::{ConflictOwner, ContainerSpec, Docker, DockerError, Namespace, NotReady, Project};
use zirbana_faults::{Fault, Line};

use crate::{ENDING, Outcome, PORT, at_each_write, check, cut, echoing, engine, planned, printing, project, refusal, remove_expired, removed, shell, shown, stated};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn helping(engine: &Docker, namespace: &Namespace, network_mode: Option<String>) -> Outcome<HelperContainer> {
    let image = Some(engine.acquire(&IMAGES.curl, None).await?.id.to_string());
    let body = ContainerCreateBody { image, host_config: Some(HostConfig { network_mode, ..HostConfig::default() }), ..ContainerCreateBody::default() };
    Ok(HelperContainer::start(engine, namespace, body, None).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_wait_for_readiness_cut_at_any_write_leaves_no_helper(#[values(Fault::KilledAfter, Fault::Dropped, Fault::Unanswered)] fault: Fault) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let (engine, home, project) = (engine()?, TempDir::new_in("/tmp")?, project("helpers")?);
        let plain = echoing(&project, "web");
        let id = engine.converge(&plain).await.map_err(shown)?;
        let (docker, wire) = cut(home.path(), line)?;
        drop(line.until_killed(docker.wait_ready(&ContainerSpec { probe: Probe { check: Some(Check::Tcp(PORT)), within: ENDING }, ..plain }, &id)).await);
        drop(docker);
        let helpers = async || engine.project_containers(&Project::helper(project.namespace.clone())).await;
        let left = helpers().await?;
        let _dropped = (fault == Fault::Dropped).then_some(wire);
        remove_expired(&engine, &project, home.path(), Timestamp::now() + ENDING).await.map_err(shown)?;
        for helper in left.into_iter().chain(helpers().await?).filter_map(|held| held.id) {
            removed(&engine, &helper).await?;
        }
        Ok(())
    };
    at_each_write(fault, trial).await
}

#[tokio::test]
async fn a_wait_past_its_deadline_has_removed_its_helper_even_one_that_was_still_being_made() -> Outcome<()> {
    let (engine, project) = (engine()?, project("helpers")?);
    let spec = echoing(&project, "web");
    let id = engine.converge(&spec).await.map_err(shown)?;
    for within in [1, 10, 40, 100, 200, 400, 800].map(Duration::from_millis) {
        let unanswered = Probe { check: Some(Check::Tcp(PORT.saturating_add(1))), within };
        let refused = refusal(engine.wait_ready(&ContainerSpec { probe: unanswered, ..spec.clone() }, &id).await)?;
        assert_matches!(refused, DockerError::NotReady { .. }, "{within:?}");
        assert_eq!(engine.project_containers(&Project::helper(project.namespace.clone())).await?, [], "helpers left after {within:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_container_is_ready_by_a_check_that_ran_during_the_wait_and_not_by_an_older_verdict() -> Outcome<()> {
    let (engine, project) = (engine()?, project("helpers")?);
    let checked = |within| Probe { check: Some(check("test ! -e /tmp/broken")), within };
    let hourly = json!({ "Healthcheck": { "Interval": 3_600_000_000_000_i64 } });
    let spec = stated(ContainerSpec { probe: checked(ENDING), ..echoing(&project, "web") }, &hourly)?;
    let id = engine.converge(&spec).await.map_err(shown)?;
    engine.wait_ready(&spec, &id).await.map_err(shown)?;
    engine.output(&id, shell("touch /tmp/broken")).await?;
    let refused = refusal(engine.wait_ready(&ContainerSpec { probe: checked(Duration::from_secs(3)), ..spec }, &id).await)?;
    assert_matches!(refused, DockerError::NotReady { reason: NotReady::Failed { status: 1, .. }, .. });
    Ok(())
}

#[tokio::test]
async fn a_helper_ends_with_its_owner_whatever_its_command_does() -> Outcome<()> {
    let (engine, project) = (engine()?, project("helpers")?);
    let helper = helping(&engine, &project.namespace, None).await?;
    let id = helper.id().to_owned();
    let _command = printing(&engine, &id, "trap '' TERM INT HUP; echo; sleep 600").await?;
    drop(helper);
    removed(&engine, &id).await
}

#[tokio::test]
async fn a_project_is_planned_at_every_moment_of_a_helper_in_its_network_and_refused_beside_a_stranger() -> Outcome<()> {
    let (engine, project, stranger) = (engine()?, project("helped")?, project("stranger")?);
    let network = project.network().name;
    let spec = stated(echoing(&project, "web"), &json!({ "NetworkingConfig": { "EndpointsConfig": { (network.as_str()): {} } } }))?;
    engine.ensure_network(&project.namespace, project.network()).await?;
    let mut working = pin!(async {
        for _ in 0..10 {
            helping(&engine, &project.namespace, Some(network.clone())).await?.close().await?;
        }
        Outcome::Ok(())
    });
    loop {
        tokio::select! {
            worked = &mut working => break worked?,
            change = planned(&engine, &spec) => drop(change?),
        }
    }
    let beside = helping(&engine, &stranger.namespace, Some(network.clone())).await?;
    let refused = refusal(engine.converge(&spec).await)?;
    assert_matches!(refused, DockerError::Conflict(conflicts) if conflicts.first().owner == ConflictOwner::ForeignEndpoint(beside.id().to_owned()));
    Ok(beside.close().await?)
}
