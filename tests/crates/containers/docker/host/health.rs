use core::{assert_matches, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{RestartPolicy, RestartPolicyNameEnum};
use nonempty_collections::nev;
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana_docker::containers::health::{Check, Probe, Readiness};
use zirbana_docker::containers::{Container, Exit};
use zirbana_docker::projects::plan::{Plan, Policy};
use zirbana_docker::{ContainerSpec, DockerError, NotReady, Project};

use super::{BOUND, ENDING, Outcome, PORT, check, echoing, engine, project, refusal, shell, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

fn answering(status: &str) -> String {
    let answer = format!("HTTP/1.1 {status}\\r\\nContent-Length: 0\\r\\n\\r\\n");
    format!("exec nc -lk -p {PORT} -e sh -c 'while read -r line && [ ${{#line}} -gt 1 ]; do :; done; printf \"{answer}\"'")
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn containers_run_on_once_their_probes_pass_and_stop_when_they_never_do() -> Outcome<()> {
    const SILENT: &str = "exec sleep 600";
    const ENDED: &str = "echo no such setting >&2; exit 37";
    let (engine, project) = (engine()?, project("health")?);
    let asked = |check| Probe { check: Some(check), .. };
    let page = || asked(Check::Http { port: PORT, path: "/health".to_owned() });
    let healthy = json!({ "Test": ["CMD-SHELL", "true"] });
    let trials = [
        ("silent", Probe { port: Some(PORT), .. }, SILENT.to_owned(), Value::Null, Some(1)),
        ("silent-with-a-health-check", Probe { port: Some(PORT), .. }, SILENT.to_owned(), healthy, None),
        ("listening-in-its-second-run", Probe { port: Some(PORT), .. }, format!("mkdir /tmp/ran && exit 37; exec nc -lk -p {PORT} -e cat"), Value::Null, None),
        ("answering", page(), answering("200 OK"), Value::Null, None),
        ("answering-not-found", page(), answering("404 Not Found"), Value::Null, Some(22)),
        ("accepting-without-an-answer", page(), format!("exec nc -lk -p {PORT} -e sleep 600"), Value::Null, Some(28)),
        ("ended-before-it-is-dialed", asked(Check::Tcp(PORT)), ENDED.to_owned(), Value::Null, Some(37)),
        ("ended-before-it-is-asked", asked(Check::Command(nev!["true".to_owned()])), ENDED.to_owned(), Value::Null, Some(37)),
    ];
    let mut specs = Vec::new();
    for (name, probe, script, health, failed) in &trials {
        let probe = Probe { within: failed.map_or(ENDING, |_| Duration::from_secs(6)), ..probe.clone() };
        let body = json!({ "Entrypoint": ["sh", "-c", script], "Healthcheck": health, "HostConfig": { "RestartPolicy": { "Name": "always" } } });
        specs.push(with_settings(ContainerSpec { probe, ..echoing(&project, name) }, body)?);
    }
    let observed = engine.observe_project(&project, BOUND).await.map_err(shown)?;
    let refused = engine.apply_plan(Plan::new(&specs, &[], &observed, &Policy::default())?, BOUND).await.err().map_or_default(Vec::from);
    let refused = refused.into_iter().map(|failure| match failure {
        DockerError::NotReady { name, reason: NotReady::Failed { status, .. } } => Ok((name, status)),
        DockerError::NotReady { name, reason: NotReady::Exited { exit: Some(Exit { status, .. }), output: Some(output) } } if output.contains("no such setting") => Ok((name, status)),
        other => Err(other),
    });
    let left = engine.observe_project(&project, BOUND).await.map_err(shown)?.containers;
    let running = left.iter().filter(|held| held.is_running()).map(|held| held.name.as_str()).map(str::to_owned).collect::<BTreeSet<_>>();
    let failed = trials.iter().filter_map(|(name, .., failed)| Some((project.container_name(name), (*failed)?))).collect::<BTreeMap<_, _>>();
    let passed = specs.into_iter().map(|spec| spec.name).filter(|name| !failed.contains_key(name)).collect();
    assert_eq!((refused.collect::<Result<BTreeMap<_, _>, _>>()?, running), (failed, passed));
    Ok(())
}

#[tokio::test]
async fn a_program_that_nothing_checks_replaces_the_one_before_it_only_once_it_has_lasted() -> Outcome<()> {
    const MIN_READY: Duration = Duration::from_secs(3);
    let (engine, project) = (engine()?, project("health")?);
    let version = |script: &str| {
        let probe = Probe { min_ready: MIN_READY, within: ENDING, .. };
        with_settings(ContainerSpec { probe, ..echoing(&project, "worker") }, json!({ "Entrypoint": ["sh", "-c", script] }))
    };
    let begun = Instant::now();
    let first = engine.converge(&version("exec sleep 600")?).await.map_err(shown)?;
    assert!(begun.elapsed() >= MIN_READY, "the first version counts after {:?}", begun.elapsed());
    let refused = engine.converge(&version("sleep 1; exit 37")?).await;
    assert_matches!(refusal(refused)?, DockerError::NotReady { reason: NotReady::Exited { exit: Some(Exit { status: 37, .. }), .. }, .. });
    let left = engine.container(&project.container_name("worker")).await?.ok_or("no version is left")?;
    assert_eq!((left.id.as_str(), left.is_running()), (first.as_str(), true), "the former version works on");
    Ok(())
}

#[tokio::test]
async fn a_start_without_patience_asks_once_and_the_next_one_goes_on_with_the_same_program() -> Outcome<()> {
    let (engine, project) = (engine()?, project("health")?);
    let serve = format!("until test -e /tmp/open; do sleep 0.1; done; exec nc -lk -p {PORT} -e cat");
    let probe = Probe { check: Some(Check::Tcp(PORT)), within: ENDING, .. };
    let spec = with_settings(ContainerSpec { probe, ..echoing(&project, "web") }, json!({ "Entrypoint": ["sh", "-c", serve] }))?;
    let id = engine.create(&spec).await?;
    let restart = RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), ..RestartPolicy::default() };
    let policy = async || Outcome::Ok(engine.container(&id).await?.and_then(|web| web.inspection.host_config?.restart_policy?.name));

    let asked = engine.start_again(&project, &id, Some(&restart), Duration::ZERO).await?;
    assert_matches!(asked.refusal, Some(NotReady::Failed { status: 1, .. }));
    assert_ne!(policy().await?, restart.name, "a program that is not ready yet");
    engine.output(&id, shell("touch /tmp/open")).await?;
    let ready = engine.start_again(&project, &id, Some(&restart), ENDING).await?;
    assert_eq!((ready.container.started, ready.refusal, policy().await?), (asked.container.started, None, restart.name));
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
    let web = engine.container(&id).await?.ok_or("the container is gone")?;
    assert_matches!(engine.readiness(&project, &web).await?.refusal, Some(NotReady::Failed { status: 1, .. }), "a check that Docker recorded within its interval");
    let refused = engine.wait_ready(&ContainerSpec { probe: checked(Duration::from_secs(3)), ..spec }, &id).await;
    assert_matches!(refused, Err(DockerError::NotReady { reason: NotReady::Failed { status: 1, .. }, .. }));
    Ok(())
}

#[tokio::test]
async fn readiness_follows_the_program_from_its_first_answer_over_its_loss_to_its_next_start() -> Outcome<()> {
    let (engine, project) = (engine()?, project("health")?);
    let serve = format!("nc -lk -p {PORT} -e cat & echo $! >/tmp/server; while :; do sleep 1 & wait $!; done");
    let probe = Probe { check: Some(Check::Tcp(PORT)), within: ENDING, .. };
    let spec = with_settings(ContainerSpec { probe, ..echoing(&project, "web") }, json!({ "Entrypoint": ["sh", "-c", serve] }))?;
    let id = engine.converge(&spec).await.map_err(shown)?;
    let look = async || {
        let web = engine.container(&id).await?.ok_or("the container is gone")?;
        Outcome::Ok((engine.readiness(&project, &web).await?, web))
    };

    let (ready, first) = look().await?;
    assert_eq!(ready, Readiness { started: first.started, refusal: None });
    engine.output(&id, shell("kill $(cat /tmp/server)")).await?;
    let (silent, Container { started, .. }) = look().await?;
    assert_eq!(started, first.started, "the program that no longer listens");
    assert_matches!(silent.refusal, Some(NotReady::Failed { status: 1, .. }));
    engine.stop(&id).await?;
    let (stopped, _) = look().await?;
    assert_matches!(stopped.refusal, Some(NotReady::Exited { exit: Some(_), .. }));

    engine.start_again(&project, &id, None, ENDING).await?;
    let (ready, second) = look().await?;
    assert_eq!(ready, Readiness { started: second.started, refusal: None });
    assert!(second.started > first.started, "{:?} after {:?}", second.started, first.started);
    assert_eq!(engine.project_containers(&Project::helper(project.namespace.clone())).await?, [], "helpers of the probes");
    Ok(())
}
