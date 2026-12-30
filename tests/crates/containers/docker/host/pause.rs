use core::{assert_matches, slice, time::Duration};
use std::collections::BTreeSet;

use futures::future::join_all;
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use zirbana_docker::{Docker, Host, containers::State};
use zirbana_docker_tests::engine_socket;
use zirbana_faults::{Failpoint, Fault, wire};

use super::{ENDING, Outcome, cut, echoing, engine, project, run_program, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn states(engine: &Docker, containers: &[String]) -> Outcome<Vec<Option<State>>> {
    let held = join_all(containers.iter().map(|id| engine.container(id))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    Ok(held.into_iter().map(|held| held.map(|held| held.state)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_pause_wakes_the_containers_it_paused_and_no_other() -> Outcome<()> {
    let (engine, project) = (engine()?, project("pause")?);
    let mut containers = Vec::new();
    for name in ["web", "earlier", "ended"] {
        containers.push(engine.converge(&echoing(&project, name)).await.map_err(shown)?);
    }
    let [_, earlier, ended] = containers.as_array().ok_or("three containers were started")?;
    engine.api().pause_container(earlier).await?;
    engine.stop(ended).await?;
    let stopped = engine.container(ended).await?.map(|held| held.state);
    assert_matches!(stopped, Some(State::Exited(_)));
    for is_resumed in [true, false] {
        let docker = engine.clone();
        let paused = docker.pause(&project.namespace, containers.iter().cloned().collect(), None).await.map_err(shown)?;
        assert_eq!(states(&engine, &containers).await?, [Some(State::Paused), Some(State::Paused), stopped.clone()], "while the pause lasts");
        if is_resumed {
            assert_eq!(paused.resume().await.map_err(shown)?, BTreeSet::new(), "containers that ran while they were paused");
        } else {
            drop(paused);
            engine.finished().await;
        }
        assert_eq!(states(&engine, &containers).await?, [Some(State::Running), Some(State::Paused), stopped.clone()], "after the pause, resumed by its owner: {is_resumed}");
    }
    Ok(())
}

#[tokio::test]
async fn a_pause_that_outlasts_its_limit_or_a_restart_says_which_containers_ran() -> Outcome<()> {
    const LIMIT: Duration = Duration::from_secs(2);
    let (engine, project, home) = (engine()?, project("pause")?, TempDir::new_in("/tmp")?);
    let web = engine.converge(&echoing(&project, "web")).await.map_err(shown)?;
    let ids = BTreeSet::from([web.clone()]);
    let woken = async || {
        while states(&engine, slice::from_ref(&web)).await? != [Some(State::Running)] {
            sleep(Duration::from_millis(100)).await;
        }
        Outcome::Ok(())
    };
    let pause = async |docker: &Docker, limit| docker.pause(&project.namespace, ids.clone(), limit).await.map_err(shown);

    let in_time = pause(&engine, Some(ENDING)).await?;
    assert_eq!(states(&engine, slice::from_ref(&web)).await?, [Some(State::Paused)]);
    assert_eq!(in_time.resume().await.map_err(shown)?, BTreeSet::new(), "a pause that ended before its limit");

    let late = pause(&engine, Some(LIMIT)).await?;
    timeout(ENDING, woken()).await.map_err(|_| "the limit passed and the container stays paused")??;
    assert_eq!(late.resume().await.map_err(shown)?, ids, "the limit woke it first");

    let restarted = pause(&engine, None).await?;
    engine.restart(&web).await?;
    assert_eq!(restarted.resume().await.map_err(shown)?, ids, "it runs since a restart");

    let (point, socket) = (Fault::CrashAfter.at(0), home.path().join("engine"));
    let _wire = wire::http(&socket, engine_socket()?, &point, |_, uri| uri.path().ends_with("/pause"))?;
    let docker = Docker::connect(Host::socket(&socket))?;
    let ended = run_program(&point, pause(&docker, Some(LIMIT))).await?;
    assert_eq!((ended.is_none(), point.is_reached()), (true, true), "the program died once the container was paused");
    timeout(ENDING, woken()).await.map_err(|_| "a program that died leaves the container paused")??;

    let (docker, wire) = cut(home.path(), &Failpoint::off())?;
    let unreachable = pause(&docker, None).await?;
    drop(wire);
    assert!(unreachable.resume().await.is_err(), "a program without an engine learns what ran");
    engine.resume(&ids).await.map_err(shown)?;
    woken().await
}
