use core::{assert_matches, time::Duration};
use std::sync::Arc;

use nonempty_collections::nev;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, DockerError, NotReady, containers::is_running, projects::Observation, projects::plan::Change};
use zirbana_faults::{Fault, Line};

use crate::{BOUND, ENDING, Outcome, PORT, check, cut, echoing, engine, planned, project, refusal, shell, shown, with_settings};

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
    let (engine, home, project) = (engine()?, TempDir::new_in("/tmp")?, project("health")?);
    let script = format!("nc -lk -p {PORT} -e cat & until rm /tmp/end 2>/dev/null; do sleep 0.1; done");
    let restarting = with_settings(echoing(&project, "web"), json!({ "Entrypoint": ["sh", "-c", script], "HostConfig": { "RestartPolicy": { "Name": "always" } } }))?;
    let spec = ContainerSpec { probe: Probe { check: Some(Check::Tcp(PORT)), within: ENDING, .. }, ..restarting };
    let id = engine.converge(&spec).await.map_err(shown)?;
    let again = async |ready: &[&String]| {
        let (refusing, _wire) = cut(home.path(), &Arc::new(Line::new(Fault::Unsent, 0)))?;
        let observed = Observation { ready: ready.iter().copied().cloned().collect(), ..engine.observe_project(&project, BOUND).await.map_err(shown)? };
        Outcome::Ok(refusing.converge_from(&spec, &observed).await.is_ok())
    };
    assert_eq!((again(&[]).await?, again(&[&id]).await?), (false, true), "only a container nobody recorded needs a helper");
    engine.output(&id, shell("touch /tmp/end")).await?;
    let restarted = async {
        while engine.container(&id).await?.is_none_or(|held| held.restart_count < Some(1) || !is_running(&held)) {}
        Outcome::Ok(())
    };
    timeout(ENDING, restarted).await??;
    assert!(!again(&[&id]).await?, "a container that restarted could still be starting");
    Ok(())
}
