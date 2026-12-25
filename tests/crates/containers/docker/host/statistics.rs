use core::assert_matches;
use core::pin::pin;
use core::time::Duration;

use bollard::errors::Error;
use futures::StreamExt;
use tokio::time::Instant;
use zirbana_docker::DockerError;
use zirbana_docker::statistics::ContainerUsage;

use crate::{ENDING, Outcome, echoing, engine, project, shown};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_container_is_measured_while_it_runs_and_keeps_its_state_once_it_ended() -> Outcome<()> {
    let (engine, project) = (engine()?, project("statistics")?);
    let mut spec = echoing(&project, "web");
    spec.body.host_config.get_or_insert_default().memory = Some(64 << 20);
    let id = engine.converge(&spec).await.map_err(shown)?;
    let mut usage = pin!(engine.usage(&id, Duration::from_secs(2)));
    let first = usage.next().await.ok_or("the samples ended")?.sample?.ok_or("Docker sent no sample")?;
    let ContainerUsage { container, sample } = engine.statistics(&id, Some(&first), Instant::now() + ENDING).await;
    let later = sample?.ok_or("Docker took no sample of a running container")?;
    let limit = container?.memory_limit_bytes;
    assert!(later.time > first.time && later.cores.is_some_and(|cores| cores.since == first.time && cores.total >= 0.0), "cores between {first:?} and {later:?}");
    assert!(later.memory_bytes.is_some_and(|used| used > 0 && Some(used) < limit) && later.tasks == Some(1) && later.networks.is_some_and(|held| held.len() == 1), "{limit:?}");
    engine.stop(&id).await?;
    let ended = engine.statistics(&id, Some(&first), Instant::now() + ENDING).await;
    assert_matches!((ended.sample, ended.container), (Ok(None), Ok(held)) if held.exit_code.is_some() && held.finished.is_some());
    engine.remove(&id).await?;
    let gone = engine.statistics(&id, None, Instant::now() + ENDING).await;
    assert_matches!(
        (gone.sample, gone.container),
        (Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 404, .. })), Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 404, .. })))
    );
    Ok(())
}
