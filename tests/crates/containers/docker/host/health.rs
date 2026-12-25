use core::assert_matches;
use core::time::Duration;

use bollard::models::{ContainerCreateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum};
use nonempty_collections::nev;
use rstest::rstest;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, DockerError, NotReady};

use crate::{ENDING, Outcome, PORT, echoing, engine, project, shown};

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
