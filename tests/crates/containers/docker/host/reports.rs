use core::{assert_matches, pin::pin, time::Duration};

use bollard::errors::Error;
use bollard::models::{HostConfig, RestartPolicy, RestartPolicyNameEnum};
use futures::{StreamExt, TryStreamExt, future};
use tokio::time::{Instant, timeout};
use zirbana_docker::containers::events::{Action, Followed};
use zirbana_docker::containers::{Exit, logs::Selection};
use zirbana_docker::{DockerError, statistics::ContainerUsage};
use zirbana_terminal::console::OutputStream;

use super::{ENDING, Outcome, Shop, on};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn events_and_logs_follow_a_container_through_each_of_its_runs() -> Outcome<()> {
    let (shop, long) = (Shop::open("runs")?, "a".repeat(40_000));
    let mut followed = pin!(shop.follow(vec![shop.project.clone()], Duration::ZERO));
    assert_matches!(followed.next().await, Some(Ok(Followed::Listed(held))) if held.is_empty());
    let restart_policy = Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ON_FAILURE), maximum_retry_count: Some(1) });
    let script = format!("head -c {} /dev/zero | tr '\\0' a; echo; echo failed >&2; exit 3", long.len());
    let id = shop.create(&shop.program("run", &script, HostConfig { restart_policy, ..HostConfig::default() })).await?;
    shop.launch(&id).await?;
    let failed = |restarts| Action::Exited { exit: Exit { status: 3, cause: None }, restarts };
    let expected = [Action::Created, Action::Started, failed(true), Action::Started, failed(false)];
    let events = followed.take(expected.len()).try_collect::<Vec<_>>();
    let lines = shop.logs(&id, Selection { follow: true, .. }).try_collect::<Vec<_>>();
    let (events, lines) = timeout(ENDING, future::join(events, lines)).await?;
    shop.remove(&id).await?;
    let events = events?.into_iter().map(|told| match told {
        Followed::Changed(event) => Ok(event.action),
        listed @ Followed::Listed(_) => Err(Box::new(listed)),
    });
    assert_eq!(events.collect::<Vec<_>>(), expected.map(Ok), "events of {id}");
    let mut printed = lines?.iter().map(|line| (line.stream, line.text())).collect::<Vec<_>>();
    printed.sort_unstable();
    let expected = [(OutputStream::Stdout, long.as_str()), (OutputStream::Stdout, &long), (OutputStream::Stderr, "failed"), (OutputStream::Stderr, "failed")];
    assert_eq!(printed, expected.map(|(stream, line)| (stream, line.to_owned())), "lines of {id}");
    Ok(())
}

#[tokio::test]
async fn statistics_report_usage_while_running_and_exit_state_until_removal() -> Outcome<()> {
    let shop = Shop::open("statistics")?;
    let id = shop.install(&on(shop.echoing("web"), HostConfig { memory: Some(64 << 20), ..HostConfig::default() })).await?;
    let mut usage = pin!(shop.usage(&id, Duration::from_secs(2)));
    let first = usage.next().await.ok_or("the samples ended")?.sample.0?.ok_or("Docker sent no sample")?;
    let running = shop.statistics(&id, Some(&first), Instant::now() + ENDING).await;
    let (limit, later) = (running.container.0?.memory_limit_bytes, running.sample.0?.ok_or("Docker took no sample of a running container")?);
    assert!(later.time > first.time && later.cores.is_some_and(|cores| cores.since == first.time && cores.total >= 0.0), "cores between {first:?} and {later:?}");
    assert!(later.memory.is_some_and(|memory| memory.used_bytes > 0 && Some(memory.used_bytes) < limit) && later.tasks == Some(1) && later.networks.is_some_and(|held| held.len() == 1), "{limit:?}");
    let memory = shop.memory(&id).await?.ok_or("Docker measured no memory")?;
    assert!(memory.limit_bytes == limit && memory.working_set_bytes.is_some_and(|used| used > 0 && Some(used) < limit), "{memory:?}");
    let is_running = async || Outcome::Ok(shop.running_containers().await?.iter().any(|held| held.id.as_ref() == Some(&id)));
    assert!(is_running().await?, "{id} runs");
    shop.stop(&id).await?;
    assert!(!is_running().await?, "{id} was stopped");
    let ended = shop.statistics(&id, Some(&first), Instant::now() + ENDING).await;
    assert_matches!((ended.sample.0, ended.container.0), (Ok(None), Ok(held)) if held.exit.is_some() && held.finished.is_some());
    shop.remove(&id).await?;
    assert_eq!(shop.memory(&id).await?, None, "{id} was removed");
    let ContainerUsage { container, sample } = shop.statistics(&id, None, Instant::now() + ENDING).await;
    assert_matches!((sample.0, container.0), (Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 404, .. })), Err(DockerError::Missing { .. })));
    Ok(())
}
