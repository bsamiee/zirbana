use core::{assert_matches, slice, time::Duration};

use nonempty_collections::nev;
use rstest::rstest;
use serde_json::json;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::instant;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan, Run, Step};
use zirbana_docker::{ContainerSpec, DockerError, NotReady};

use crate::{BOUND, ENDING, Outcome, PORT, check, echoing, engine, planned, project, refusal, shell, shown, with_settings};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::dialed(Probe { check: Some(Check::Tcp(PORT)), .. })]
#[case::asked(Probe { check: Some(Check::Command(nev!["true".to_owned()])), .. })]
#[case::stating_a_port_alone(Probe { port: Some(PORT), .. })]
#[tokio::test]
async fn readiness_failures_report_the_exit_status_of_a_restarting_container(#[case] probe: Probe) -> Outcome<()> {
    let (engine, project) = (engine()?, project("health")?);
    let ending = with_settings(echoing(&project, "web"), json!({ "Entrypoint": ["sh", "-c", "exit 37"], "HostConfig": { "RestartPolicy": { "Name": "always" } } }))?;
    let refused = refusal(engine.converge(&ContainerSpec { probe: Probe { within: Duration::from_secs(4), ..probe }, ..ending }).await)?;
    assert_matches!(refused, DockerError::NotReady { reason: NotReady::Failed { status: 37, .. }, .. });
    Ok(())
}

#[tokio::test]
async fn readiness_requires_a_fresh_health_check() -> Outcome<()> {
    let (engine, project) = (engine()?, project("health")?);
    let checked = |within| Probe { check: Some(check("head -c 1000000 /dev/zero; test ! -e /tmp/broken")), within, .. };
    let hourly = json!({ "Healthcheck": { "Interval": 3_600_000_000_000_i64 } });
    let spec = with_settings(ContainerSpec { probe: checked(ENDING), ..echoing(&project, "web") }, hourly)?;
    let id = engine.converge(&spec).await.map_err(shown)?;
    engine.wait_ready(&spec, &id).await?;
    engine.output(&id, shell("touch /tmp/broken")).await?;
    let refused = engine.wait_ready(&ContainerSpec { probe: checked(Duration::from_secs(3)), ..spec }, &id).await;
    assert_matches!(refused, Err(DockerError::NotReady { reason: NotReady::Failed { status: 1, .. }, .. }));
    Ok(())
}

#[tokio::test]
async fn an_engine_health_check_takes_precedence_over_the_port_probe() -> Outcome<()> {
    let (engine, project) = (engine()?, project("health")?);
    let silent = ContainerSpec { probe: Probe { port: Some(PORT.saturating_add(1)), within: ENDING, .. }, ..echoing(&project, "web") };
    let spec = with_settings(silent, json!({ "Healthcheck": { "Test": ["CMD-SHELL", "true"] } }))?;
    engine.converge(&spec).await.map_err(shown)?;
    assert_matches!(planned(&engine, &spec).await?, Change::Keep { run: None, .. });
    Ok(())
}

#[tokio::test]
async fn recorded_readiness_expires_on_restart() -> Outcome<()> {
    let (engine, project) = (engine()?, project("health")?);
    let script = format!("mkdir /tmp/ran && exit 37; exec nc -lk -p {PORT} -e cat");
    let restarting = with_settings(echoing(&project, "web"), json!({ "Entrypoint": ["sh", "-c", script], "HostConfig": { "RestartPolicy": { "Name": "always" } } }))?;
    let spec = ContainerSpec { probe: Probe { check: Some(Check::Tcp(PORT)), within: ENDING, .. }, ..restarting };
    let id = engine.converge(&spec).await.map_err(shown)?;
    let during_startup = async || {
        let next = |snapshot: &Observation| Plan::new(&project, slice::from_ref(&spec), &[], snapshot);
        let observed = engine.observe_project(&project, BOUND).await.map_err(shown)?;
        let [held] = observed.containers.as_array().ok_or("expected one web container")?;
        let started = instant(&spec.name, held.state.as_ref().and_then(|state| state.started_at.as_deref()))?.ok_or("missing container start time")?;
        let starting = Observation { time: started.checked_add(spec.probe.within)?, ready: [id.clone()].into(), ..observed };
        assert_matches!(next(&starting)?.steps.as_slice(), [Step { change: Change::Keep { run: Some(Run::Probe), .. }, .. }]);
        let settled = Observation { time: starting.time.checked_add(Duration::from_nanos(1))?, ..starting };
        assert_matches!(next(&settled)?.steps.as_slice(), [Step { change: Change::Keep { run: None, .. }, .. }]);
        Outcome::Ok(())
    };
    during_startup().await?;
    engine.restart(&id).await?;
    during_startup().await
}
