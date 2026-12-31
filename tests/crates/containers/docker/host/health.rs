use core::{assert_matches, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{RestartPolicy, RestartPolicyNameEnum};
use nonempty_collections::{NEVec, nev};
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana_docker::containers::health::{Check, Probe, Readiness};
use zirbana_docker::containers::{Container, Exit};
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{ContainerSpec, DockerError, NotReady};

use super::{ENDING, Outcome, PORT, check, echoing, project, refusal, shell, with_settings};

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
    let engine = project("health")?;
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
        specs.push(with_settings(ContainerSpec { probe, ..echoing(&engine.project, name) }, body)?);
    }
    let desired = Desired { containers: specs.iter().cloned().map(NEVec::new).collect(), .. };
    let refused = engine.converge(&desired).await.err().into_iter().flat_map(NEVec::<DockerError>::from);
    let refused = refused.map(|failure| match failure {
        DockerError::NotReady { name, reason: NotReady::Failed { status, .. } } => Ok((name, status)),
        DockerError::NotReady { name, reason: NotReady::Exited { exit: Some(Exit { status, .. }), output: Some(output) } } if output.contains("no such setting") => Ok((name, status)),
        other => Err(other),
    });
    let left = engine.observe().await?.containers;
    let running = left.iter().filter(|held| held.is_running()).map(|held| held.name.as_str()).map(str::to_owned).collect::<BTreeSet<_>>();
    let failed = trials.iter().filter_map(|(name, .., failed)| Some((engine.project.container_name(name), (*failed)?))).collect::<BTreeMap<_, _>>();
    let passed = specs.into_iter().map(|spec| spec.name).filter(|name| !failed.contains_key(name)).collect();
    assert_eq!((refused.collect::<Result<BTreeMap<_, _>, _>>()?, running), (failed, passed));
    Ok(())
}

#[tokio::test]
async fn a_program_that_nothing_checks_replaces_the_one_before_it_only_once_it_has_lasted() -> Outcome<()> {
    const MIN_READY: Duration = Duration::from_secs(3);
    let engine = project("health")?;
    let version = |script: &str| {
        let probe = Probe { min_ready: MIN_READY, within: ENDING, .. };
        with_settings(ContainerSpec { probe, ..echoing(&engine.project, "worker") }, json!({ "Entrypoint": ["sh", "-c", script] }))
    };
    let begun = Instant::now();
    let first = engine.install(&version("exec sleep 600")?).await?;
    assert!(begun.elapsed() >= MIN_READY, "the first version counts after {:?}", begun.elapsed());
    let refused = refusal(engine.install(&version("sleep 1; exit 37")?).await)?;
    assert_matches!(refused, DockerError::NotReady { reason: NotReady::Exited { exit: Some(Exit { status: 37, .. }), .. }, .. });
    assert_eq!(engine.container(&engine.project.container_name("worker")).await?.filter(Container::is_running).map(|left| left.id), Some(first), "the former version works on");
    Ok(())
}

#[tokio::test]
async fn readiness_is_what_the_program_answers_now_and_a_restart_policy_waits_for_it() -> Outcome<()> {
    let engine = project("health")?;
    let probe = Probe { check: Some(check("head -c 1000000 /dev/zero; test ! -e /tmp/broken")), within: ENDING, .. };
    let web = with_settings(ContainerSpec { probe, ..echoing(&engine.project, "web") }, json!({ "Healthcheck": { "Interval": 3_600_000_000_000_i64 } }))?;
    let id = engine.install(&web).await?;
    let look = async || {
        let web = engine.container(&id).await?.ok_or("the container is gone")?;
        Outcome::Ok((engine.readiness(&web).await?, web.started, web.inspection.host_config.and_then(|host| host.restart_policy?.name)))
    };
    let (ready, first, _) = look().await?;
    assert_eq!(ready, Readiness { started: first, refusal: None });

    engine.output(&id, shell("touch /tmp/broken")).await?;
    let (broken, started, _) = look().await?;
    assert_eq!(started, first, "the same program, which Docker recorded as healthy within its interval");
    assert_matches!(broken.refusal, Some(NotReady::Failed { status: 1, .. }));
    let hasty = ContainerSpec { probe: Probe { within: Duration::from_secs(3), ..web.probe.clone() }, ..web };
    assert_matches!(engine.wait_ready(&hasty, &id).await, Err(DockerError::NotReady { reason: NotReady::Failed { status: 1, .. }, .. }));
    engine.stop(&id).await?;
    assert_matches!(look().await?.0.refusal, Some(NotReady::Exited { exit: Some(_), .. }));

    let restart = RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), ..RestartPolicy::default() };
    let asked = engine.start_again(&id, Some(&restart), Duration::ZERO).await?;
    assert_matches!(asked.refusal, Some(NotReady::Failed { status: 1, .. }), "a start without patience asks once");
    let (_, second, policy) = look().await?;
    assert_ne!(second, first, "another run of the program");
    assert_ne!(policy, restart.name, "a program that is not ready yet");
    engine.output(&id, shell("rm /tmp/broken")).await?;
    let ready = engine.start_again(&id, Some(&restart), ENDING).await?;
    assert_eq!((ready.refusal, look().await?), (None, (Readiness { started: second, refusal: None }, second, restart.name)), "the next start goes on with the same program");
    Ok(())
}
