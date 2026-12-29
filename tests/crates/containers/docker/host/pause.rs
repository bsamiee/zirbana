use bollard::models::ContainerStateStatusEnum::{self, EXITED, PAUSED, RUNNING};
use futures::future::join_all;
use rstest::rstest;
use zirbana_docker::Docker;
use zirbana_docker::containers::pause::Paused;

use super::{Outcome, echoing, engine, project, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn states(engine: &Docker, containers: &[String]) -> Outcome<Vec<Option<ContainerStateStatusEnum>>> {
    let held = join_all(containers.iter().map(|id| engine.container(id))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    Ok(held.into_iter().map(|held| held?.state?.status).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::resumed(async |paused: Paused| paused.resume().await.map_err(shown))]
#[case::dropped(async |paused: Paused| {
    drop(paused);
    Ok(())
})]
#[tokio::test]
async fn a_pause_wakes_the_containers_it_paused_and_no_other(#[case] end: impl AsyncFnOnce(Paused) -> Outcome<()>) -> Outcome<()> {
    let (engine, project) = (engine()?, project("pause")?);
    let mut containers = Vec::new();
    for name in ["web", "earlier", "ended"] {
        containers.push(engine.converge(&echoing(&project, name)).await.map_err(shown)?);
    }
    let [_, earlier, ended] = containers.as_array().ok_or("three containers were started")?;
    engine.api().pause_container(earlier).await?;
    engine.stop(ended).await?;
    let paused = engine.pause(containers.iter().cloned().collect()).await.map_err(shown)?;
    assert_eq!(states(&engine, &containers).await?, [Some(PAUSED), Some(PAUSED), Some(EXITED)], "while the pause lasts");
    end(paused).await?;
    engine.finished().await;
    assert_eq!(states(&engine, &containers).await?, [Some(RUNNING), Some(PAUSED), Some(EXITED)], "after the pause");
    Ok(())
}
