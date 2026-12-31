use core::{assert_matches, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{HealthConfig, HostConfig, RestartPolicyNameEnum};
use nonempty_collections::{NEVec, nev};
use tokio::time::Instant;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::{Container, Exit};
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{ContainerSpec, DockerError, NotReady};
use zirbana_terminal::process::{CommandError, ExitStatus};

use super::{ENDING, Outcome, PORT, Shop, check, refusal, restarting, shell, words};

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
    let shop = Shop::open("health")?;
    let asked = |check| Probe { check: Some(check), .. };
    let page = || asked(Check::Http { port: PORT, path: "/health".to_owned() });
    let healthy = HealthConfig { test: Some(words(["CMD-SHELL", "true"])), ..HealthConfig::default() };
    let trials = [
        ("silent", Probe { port: Some(PORT), .. }, SILENT.to_owned(), None, Some(1)),
        ("silent-with-a-health-check", Probe { port: Some(PORT), .. }, SILENT.to_owned(), Some(healthy), None),
        ("listening-in-its-second-run", Probe { port: Some(PORT), .. }, format!("mkdir /tmp/ran && exit 37; exec nc -lk -p {PORT} -e cat"), None, None),
        ("answering", page(), answering("200 OK"), None, None),
        ("answering-not-found", page(), answering("404 Not Found"), None, Some(22)),
        ("accepting-without-an-answer", page(), format!("exec nc -lk -p {PORT} -e sleep 600"), None, Some(28)),
        ("refused-by-its-own-check", asked(check("exit 5")), SILENT.to_owned(), None, Some(5)),
        ("ended-before-it-is-dialed", asked(Check::Tcp(PORT)), ENDED.to_owned(), None, Some(37)),
        ("ended-before-it-is-asked", asked(Check::Command(nev!["true".to_owned()])), ENDED.to_owned(), None, Some(37)),
    ];
    let mut specs = Vec::new();
    for (name, probe, script, health, failed) in &trials {
        let probe = Probe { within: failed.map_or(ENDING, |_| Duration::from_secs(6)), ..probe.clone() };
        let mut spec = ContainerSpec { probe, ..shop.program(name, script, HostConfig { restart_policy: Some(restarting(RestartPolicyNameEnum::ALWAYS)), ..HostConfig::default() }) };
        spec.body.healthcheck = health.clone();
        specs.push(spec);
    }
    let desired = Desired { containers: specs.iter().cloned().map(NEVec::new).collect(), .. };
    let refused = shop.converge(&desired).await.err().into_iter().flat_map(NEVec::<DockerError>::from);
    let refused = refused.map(|failure| match failure {
        DockerError::NotReady { name, reason: NotReady::Failed(CommandError { status: ExitStatus::Exited(status), .. }) } => Ok((name, status)),
        DockerError::NotReady { name, reason: NotReady::Exited { exit: Some(Exit { status, .. }), output: Some(output) } } if output.contains("no such setting") => Ok((name, status)),
        other => Err(other),
    });
    let left = shop.observe().await?.containers;
    let running = left.iter().filter(|held| held.is_running()).map(|held| held.name.as_str()).map(str::to_owned).collect::<BTreeSet<_>>();
    let failed = trials.iter().filter_map(|(name, .., failed)| Some((shop.project.container_name(name), (*failed)?))).collect::<BTreeMap<_, _>>();
    let passed = specs.into_iter().map(|spec| spec.name).filter(|name| !failed.contains_key(name)).collect();
    assert_eq!((refused.collect::<Result<BTreeMap<_, _>, _>>()?, running), (failed, passed));
    Ok(())
}

#[tokio::test]
async fn a_program_that_nothing_checks_replaces_the_one_before_it_only_once_it_has_lasted() -> Outcome<()> {
    const MIN_READY: Duration = Duration::from_secs(3);
    let shop = Shop::open("health")?;
    let version = |script: &str| ContainerSpec { probe: Probe { min_ready: MIN_READY, within: ENDING, .. }, ..shop.program("worker", script, HostConfig::default()) };
    let begun = Instant::now();
    let first = shop.install(&version("exec sleep 600")).await?;
    assert!(begun.elapsed() >= MIN_READY, "the first version counts after {:?}", begun.elapsed());
    let refused = refusal(shop.install(&version("sleep 1; exit 37")).await)?;
    assert_matches!(refused, DockerError::NotReady { reason: NotReady::Exited { exit: Some(Exit { status: 37, .. }), .. }, .. });
    assert_eq!(shop.container(&shop.project.container_name("worker")).await?.filter(Container::is_running).map(|left| left.id), Some(first), "the former version works on");
    Ok(())
}

#[tokio::test]
async fn readiness_is_what_the_program_answers_now_and_a_restart_policy_waits_for_it() -> Outcome<()> {
    let shop = Shop::open("health")?;
    let probe = Probe { check: Some(check("head -c 1000000 /dev/zero; test ! -e /tmp/broken")), within: ENDING, .. };
    let mut web = ContainerSpec { probe, ..shop.echoing("web") };
    web.body.healthcheck = Some(HealthConfig { interval: Some(3_600_000_000_000), ..HealthConfig::default() });
    let id = shop.install(&web).await?;
    let look = async || {
        let web = shop.container(&id).await?.ok_or("the container is gone")?;
        Outcome::Ok((shop.readiness(&web).await?, web.started, web.inspection.host_config.and_then(|host| host.restart_policy?.name)))
    };
    let (ready, first, _) = look().await?;
    assert_eq!(ready, None);

    shop.commands(&id).exec(shell("touch /tmp/broken")).await?;
    let (broken, started, _) = look().await?;
    assert_eq!(started, first, "the same program, which Docker recorded as healthy within its interval");
    assert_matches!(broken, Some(NotReady::Failed(CommandError { status: ExitStatus::Exited(1), .. })));
    let hasty = ContainerSpec { probe: Probe { within: Duration::from_secs(3), ..web.probe.clone() }, ..web };
    assert_matches!(shop.wait_ready(&hasty, &id).await, Err(DockerError::NotReady { reason: NotReady::Failed(CommandError { status: ExitStatus::Exited(1), .. }), .. }));
    shop.stop(&id).await?;
    assert_matches!(look().await?.0, Some(NotReady::Exited { exit: Some(_), .. }));

    let restart = Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED));
    let asked = shop.start_again(&id, restart.as_ref(), Duration::ZERO).await?;
    assert_matches!(asked.refusal, Some(NotReady::Unprobed | NotReady::Failed(_)), "Docker still waits for the first success of the command");
    let (_, second, policy) = look().await?;
    assert_ne!(second, first, "another run of the program");
    assert_ne!(policy, Some(RestartPolicyNameEnum::UNLESS_STOPPED), "a program that is not ready yet");
    shop.commands(&id).exec(shell("rm /tmp/broken")).await?;
    let ready = shop.start_again(&id, restart.as_ref(), ENDING).await?;
    assert_eq!((ready.refusal, look().await?), (None, (None, second, Some(RestartPolicyNameEnum::UNLESS_STOPPED))), "the next start goes on with the same program");
    Ok(())
}
