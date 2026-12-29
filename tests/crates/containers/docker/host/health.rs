use core::{assert_matches, slice, time::Duration};

use nonempty_collections::nev;
use rstest::rstest;
use serde_json::json;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::instant;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan, Run, Step};
use zirbana_docker::{ContainerSpec, DockerError, NotReady, Project};

use super::{BOUND, ENDING, Outcome, PORT, check, echoing, engine, planned, project, refusal, shell, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

fn answering(status: &str) -> String {
    let answer = format!("HTTP/1.1 {status}\\r\\nContent-Length: 0\\r\\n\\r\\n");
    format!("exec nc -lk -p {PORT} -e sh -c 'while read -r line && [ ${{#line}} -gt 1 ]; do :; done; printf \"{answer}\"'")
}

fn health_page() -> Check { Check::Http { port: PORT, path: "/health".to_owned() } }

fn listening_after_a_restart() -> String { format!("mkdir /tmp/ran && exit 37; exec nc -lk -p {PORT} -e cat") }

fn restarting(project: &Project, script: &str, probe: Probe) -> Outcome<ContainerSpec> {
    let always = json!({ "Entrypoint": ["sh", "-c", script], "HostConfig": { "RestartPolicy": { "Name": "always" } } });
    with_settings(ContainerSpec { probe, ..echoing(project, "web") }, always)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nothing_listens_on_the_port_it_states(Probe { port: Some(PORT), .. }, "exec sleep 600", Some(1))]
#[case::its_second_run_listens_there(Probe { port: Some(PORT), .. }, listening_after_a_restart(), None)]
#[case::it_answers(Probe { check: Some(health_page()), .. }, answering("200 OK"), None)]
#[case::it_answers_not_found(Probe { check: Some(health_page()), .. }, answering("404 Not Found"), Some(22))]
#[case::it_accepts_and_never_answers(Probe { check: Some(health_page()), .. }, format!("exec nc -lk -p {PORT} -e sleep 600"), Some(28))]
#[case::each_run_ends_before_it_is_dialed(Probe { check: Some(Check::Tcp(PORT)), .. }, "exit 37", Some(37))]
#[case::each_run_ends_before_it_is_asked(Probe { check: Some(Check::Command(nev!["true".to_owned()])), .. }, "exit 37", Some(37))]
#[tokio::test]
async fn a_container_runs_on_once_its_probe_passes_and_is_stopped_when_it_never_does(#[case] probe: Probe, #[case] script: String, #[case] failed: Option<u32>) -> Outcome<()> {
    let (engine, project) = (engine()?, project("health")?);
    let within = failed.map_or(ENDING, |_| Duration::from_secs(6));
    let spec = restarting(&project, &script, Probe { within, ..probe })?;
    let status = match engine.converge(&spec).await {
        Ok(_) => None,
        refused => match refusal(refused)? {
            DockerError::NotReady { reason: NotReady::Failed { status, .. }, .. } => Some(status),
            other => return Err(other.into()),
        },
    };
    let running = engine.container(&spec.name).await?.ok_or("the container is gone")?.state.and_then(|state| state.running);
    assert_eq!((status, running), (failed, Some(failed.is_none())));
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
    let spec = restarting(&project, &listening_after_a_restart(), Probe { check: Some(Check::Tcp(PORT)), within: ENDING, .. })?;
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
