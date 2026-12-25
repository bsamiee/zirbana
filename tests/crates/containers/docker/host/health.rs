use core::assert_matches;
use core::time::Duration;
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, RestartPolicy, RestartPolicyNameEnum};
use nonempty_collections::nev;
use rstest::rstest;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::is_running;
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, DockerError, NotReady};
use zirbana_faults::{Fault, Line};

use crate::{BOUND, ENDING, Outcome, PORT, cut, echoing, engine, project, shown};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::dialed(Check::Tcp(PORT))]
#[case::asked(Check::Command(nev!["true".to_owned()]))]
#[tokio::test]
async fn a_container_that_ends_at_each_start_is_reported_with_the_status_it_ended_with(#[case] check: Check) -> Outcome<()> {
    let (engine, project) = (engine()?, project("health")?);
    let restart_policy = Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ALWAYS), ..RestartPolicy::default() });
    let entrypoint = Some(["sh", "-c", "exit 37"].map(str::to_owned).into());
    let body = ContainerCreateBody { entrypoint, host_config: Some(HostConfig { restart_policy, ..HostConfig::default() }), ..ContainerCreateBody::default() };
    let spec = ContainerSpec { body, probe: Probe { check: Some(check), within: Duration::from_secs(4) }, ..echoing(&project, "web") };
    let refused = engine.converge(&spec).await.map_err(Vec::from);
    assert_matches!(refused.as_ref().map_err(Vec::as_slice), Err([DockerError::NotReady { reason: NotReady::Failed { status: 37, .. }, .. }]));
    Ok(())
}

#[tokio::test]
async fn a_check_passes_by_its_status_whatever_it_prints() -> Outcome<()> {
    let (engine, project) = (engine()?, project("health")?);
    let check = Check::Command(["sh", "-c", "head -c 1000000 /dev/zero"].map(str::to_owned).into_iter().collect::<Vec<_>>().try_into().map_err(|_| "the command is empty")?);
    engine.converge(&ContainerSpec { probe: Probe { check: Some(check), within: ENDING }, ..echoing(&project, "web") }).await.map(drop).map_err(shown)
}

#[tokio::test]
async fn a_container_its_caller_saw_ready_is_asked_again_only_after_it_restarted() -> Outcome<()> {
    let (engine, home, project) = (engine()?, TempDir::new_in("/tmp")?, project("health")?);
    let restart_policy = Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ALWAYS), ..RestartPolicy::default() });
    let echo = echoing(&project, "web");
    let entrypoint = Some(["sh", "-c", "nc -lk -p 80 -e cat & until rm /tmp/end 2>/dev/null; do sleep 0.1; done"].map(str::to_owned).into());
    let body = ContainerCreateBody { entrypoint, host_config: Some(HostConfig { restart_policy, ..HostConfig::default() }), ..echo.body.clone() };
    let spec = ContainerSpec { body, probe: Probe { check: Some(Check::Tcp(PORT)), within: ENDING }, ..echo };
    let id = engine.converge(&spec).await.map_err(shown)?;
    let again = async |ready: &[&String]| {
        let (refusing, _wire) = cut(home.path(), &Arc::new(Line::new(Fault::Unsent, 0)))?;
        let observed = Observation { ready: ready.iter().copied().cloned().collect(), ..engine.observe_project(&project, BOUND).await.map_err(shown)? };
        Outcome::Ok(refusing.converge_from(&spec, &observed).await.is_ok())
    };
    assert_eq!((again(&[]).await?, again(&[&id]).await?), (false, true), "only a container nobody recorded needs a helper");
    engine.output(&id, ExecConfig { cmd: Some(["touch", "/tmp/end"].map(str::to_owned).into()), ..ExecConfig::default() }).await?;
    timeout(ENDING, async {
        while engine.container(&id).await?.is_none_or(|held| held.restart_count < Some(1) || !is_running(&held)) {}
        Outcome::Ok(())
    })
    .await??;
    assert!(!again(&[&id]).await?, "a container that restarted could still be starting");
    Ok(())
}
