use core::{assert_matches, pin::pin, slice, time::Duration};
use std::collections::BTreeSet;

use futures::future::join_all;
use tokio::time::{sleep, timeout};
use zirbana_docker::{Docker, ProjectClient, containers::State};
use zirbana_faults::{Failpoint, Fault, Pause};

use super::{ENDING, Outcome, behind, cut, echoing, on, project, run_program, started};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn states(engine: &Docker, containers: &[String]) -> Outcome<Vec<Option<State>>> {
    let held = join_all(containers.iter().map(|id| engine.container(id))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    Ok(held.into_iter().map(|held| held.map(|held| held.state)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_pause_wakes_the_containers_it_paused_and_no_other() -> Outcome<()> {
    let engine = project("pause")?;
    let mut containers = Vec::new();
    for name in ["web", "earlier", "ended"] {
        containers.push(engine.install(&echoing(&engine.project, name)).await?);
    }
    let [_, earlier, ended] = containers.as_array().ok_or("three containers were started")?;
    engine.api().pause_container(earlier).await?;
    engine.stop(ended).await?;
    let stopped = engine.container(ended).await?.map(|held| held.state);
    assert_matches!(stopped, Some(State::Exited(_)));
    let missed = BTreeSet::from([earlier.clone()]);
    for is_resumed in [true, false] {
        let paused = engine.pause(containers.iter().cloned().collect(), None).await?;
        assert_eq!(paused.missed(), &missed, "somebody else decides when it runs");
        assert_eq!(states(&engine, &containers).await?, [Some(State::Paused), Some(State::Paused), stopped.clone()], "while the pause lasts");
        if is_resumed {
            assert_eq!(paused.resume().await?, missed, "containers that can have run meanwhile");
        } else {
            drop(paused);
            engine.finished().await;
        }
        assert_eq!(states(&engine, &containers).await?, [Some(State::Running), Some(State::Paused), stopped.clone()], "after the pause, resumed by its owner: {is_resumed}");
    }
    Ok(())
}

#[tokio::test]
async fn a_pause_misses_a_container_that_somebody_else_paused_since_it_looked() -> Outcome<()> {
    let (engine, web) = started("pause").await?;
    let (ids, none, pausing) = (BTreeSet::from([web.clone()]), BTreeSet::new(), Pause::before(0));
    let (docker, _wire) = behind(&engine, &pausing.point, on("/pause"))?;
    let mut pausing_late = pin!(docker.pause(ids.clone(), None));
    let held = timeout(ENDING, pausing.during(pausing_late.as_mut())).await??;
    let first = engine.pause(ids.clone(), None).await?;
    held.resume();
    let late = timeout(ENDING, pausing_late).await??;
    assert_eq!((first.missed(), late.missed()), (&none, &ids), "Docker pauses a container once, for whoever comes first");
    assert_eq!(late.resume().await?, ids, "nothing copied meanwhile can be relied on");
    assert_eq!(states(&engine, slice::from_ref(&web)).await?, [Some(State::Paused)], "the pause of the first one goes on");
    assert_eq!(first.resume().await?, none, "nobody woke it before");
    Ok(())
}

#[tokio::test]
async fn a_pause_that_outlasts_its_limit_or_a_restart_says_which_containers_ran() -> Outcome<()> {
    const LIMIT: Duration = Duration::from_secs(2);
    let (engine, web) = started("pause").await?;
    let ids = BTreeSet::from([web.clone()]);
    let woken = async || {
        while states(&engine, slice::from_ref(&web)).await? != [Some(State::Running)] {
            sleep(Duration::from_millis(100)).await;
        }
        Outcome::Ok(())
    };
    let pause = async |docker: &ProjectClient, limit| docker.pause(ids.clone(), limit).await;

    let in_time = pause(&engine, Some(ENDING)).await?;
    assert_eq!(states(&engine, slice::from_ref(&web)).await?, [Some(State::Paused)]);
    assert_eq!(in_time.resume().await?, BTreeSet::new(), "a pause that ended before its limit");

    let late = pause(&engine, Some(LIMIT)).await?;
    timeout(ENDING, woken()).await.map_err(|_| "the limit passed and the container stays paused")??;
    assert_eq!(late.resume().await?, ids, "the limit woke it first");

    let restarted = pause(&engine, None).await?;
    engine.restart(&web).await?;
    assert_eq!(restarted.resume().await?, ids, "it runs since a restart");

    let point = Fault::CrashAfter.at(0);
    let (docker, _wire) = behind(&engine, &point, on("/pause"))?;
    let ended = run_program(&point, pause(&docker, Some(LIMIT))).await?;
    assert_eq!((ended.is_none(), point.is_reached()), (true, true), "the program died once the container was paused");
    timeout(ENDING, woken()).await.map_err(|_| "a program that died leaves the container paused")??;

    let (docker, wire) = cut(&engine, &Failpoint::off())?;
    let unreachable = pause(&docker, None).await?;
    drop(wire);
    assert!(unreachable.resume().await.is_err(), "a program without an engine learns what ran");
    engine.resume(&ids).await?;
    woken().await
}
