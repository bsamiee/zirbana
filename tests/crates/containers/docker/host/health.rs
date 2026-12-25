use core::assert_matches;
use core::time::Duration;

use nonempty_collections::nev;
use rstest::rstest;
use serde_json::json;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, DockerError, NotReady};

use crate::{ENDING, Outcome, PORT, check, echoing, engine, project, refusal, shell, shown, stated};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::dialed(Check::Tcp(PORT))]
#[case::asked(Check::Command(nev!["true".to_owned()]))]
#[tokio::test]
async fn a_container_that_ends_at_each_start_is_reported_with_the_status_it_ended_with(#[case] check: Check) -> Outcome<()> {
    let (engine, project) = (engine()?, project("health")?);
    let ending = stated(echoing(&project, "web"), &json!({ "Entrypoint": ["sh", "-c", "exit 37"], "HostConfig": { "RestartPolicy": { "Name": "always" } } }))?;
    let refused = refusal(engine.converge(&ContainerSpec { probe: Probe { check: Some(check), within: Duration::from_secs(4) }, ..ending }).await)?;
    assert_matches!(refused, DockerError::NotReady { reason: NotReady::Failed { status: 37, .. }, .. });
    Ok(())
}

#[tokio::test]
async fn a_container_is_ready_by_a_check_that_ran_during_the_wait_and_not_by_an_older_verdict() -> Outcome<()> {
    let (engine, project) = (engine()?, project("health")?);
    let checked = |within| Probe { check: Some(check("head -c 1000000 /dev/zero; test ! -e /tmp/broken")), within };
    let hourly = json!({ "Healthcheck": { "Interval": 3_600_000_000_000_i64 } });
    let spec = stated(ContainerSpec { probe: checked(ENDING), ..echoing(&project, "web") }, &hourly)?;
    let id = engine.converge(&spec).await.map_err(shown)?;
    engine.wait_ready(&spec, &id).await.map_err(shown)?;
    engine.output(&id, shell("touch /tmp/broken")).await?;
    let refused = refusal(engine.wait_ready(&ContainerSpec { probe: checked(Duration::from_secs(3)), ..spec }, &id).await)?;
    assert_matches!(refused, DockerError::NotReady { reason: NotReady::Failed { status: 1, .. }, .. });
    Ok(())
}
