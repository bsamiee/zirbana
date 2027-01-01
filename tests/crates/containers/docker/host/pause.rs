use core::{assert_matches, pin::pin, slice, time::Duration};
use std::collections::BTreeSet;

use futures::future::join_all;
use tokio::time::{sleep, timeout};
use zirbana_docker::{ProjectClient, containers::State};
use zirbana_docker_tests::Call;
use zirbana_faults::{Failpoint, Fault, Pause};

use super::{ENDING, Outcome, Shop};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn states(shop: &Shop, containers: &[String]) -> Outcome<Vec<Option<State>>> {
    let held = join_all(containers.iter().map(|id| shop.container(id))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    Ok(held.into_iter().map(|held| held.map(|held| held.state)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_pause_wakes_the_containers_it_paused_and_no_other() -> Outcome<()> {
    let shop = Shop::open("pause")?;
    let mut containers = Vec::new();
    for name in ["web", "earlier", "ended"] {
        containers.push(shop.install(&shop.echoing(name)).await?);
    }
    let [_, earlier, ended] = containers.as_array().ok_or("three containers were started")?;
    shop.api().pause_container(earlier).await?;
    shop.stop(ended).await?;
    let stopped = shop.container(ended).await?.map(|held| held.state);
    assert_matches!(stopped, Some(State::Exited(_)));
    let missed = BTreeSet::from([earlier.clone()]);
    for is_resumed in [true, false] {
        let paused = shop.pause(containers.iter().cloned().collect(), None).await?;
        assert_eq!(paused.missed(), &missed, "somebody else decides when it runs");
        assert_eq!(states(&shop, &containers).await?, [Some(State::Paused), Some(State::Paused), stopped.clone()], "while the pause lasts");
        if is_resumed {
            assert_eq!(paused.resume().await?, missed, "containers that can have run meanwhile");
        } else {
            drop(paused);
            shop.finished().await;
        }
        assert_eq!(states(&shop, &containers).await?, [Some(State::Running), Some(State::Paused), stopped.clone()], "after the pause, resumed by its owner: {is_resumed}");
    }
    Ok(())
}

#[tokio::test]
async fn a_pause_misses_a_container_that_somebody_else_paused_since_it_looked() -> Outcome<()> {
    let (shop, web) = Shop::serving("pause").await?;
    let (ids, none, pausing) = (BTreeSet::from([web.clone()]), BTreeSet::new(), Pause::before(0));
    let docker = shop.cut(&pausing.point, Call::is_pause)?;
    let mut pausing_late = pin!(docker.pause(ids.clone(), None));
    let held = timeout(ENDING, pausing.during(pausing_late.as_mut())).await??;
    let first = shop.pause(ids.clone(), None).await?;
    held.resume();
    let late = timeout(ENDING, pausing_late).await??;
    assert_eq!((first.missed(), late.missed()), (&none, &ids), "Docker pauses a container once, for whoever comes first");
    assert_eq!(late.resume().await?, ids, "nothing copied meanwhile can be relied on");
    assert_eq!(states(&shop, slice::from_ref(&web)).await?, [Some(State::Paused)], "the pause of the first one goes on");
    assert_eq!(first.resume().await?, none, "nobody woke it before");
    Ok(())
}

#[tokio::test]
async fn a_pause_that_outlasts_its_limit_or_a_restart_says_which_containers_ran() -> Outcome<()> {
    const LIMIT: Duration = Duration::from_secs(2);
    let (shop, web) = Shop::serving("pause").await?;
    let ended = shop.install(&shop.echoing("ended")).await?;
    shop.stop(&ended).await?;
    let (ids, called) = (BTreeSet::from([web.clone()]), BTreeSet::from([web.clone(), ended]));
    let woken = async || {
        while states(&shop, slice::from_ref(&web)).await? != [Some(State::Running)] {
            sleep(Duration::from_millis(100)).await;
        }
        Outcome::Ok(())
    };
    let pause = async |docker: &ProjectClient, limit| docker.pause(called.clone(), limit).await;

    let in_time = pause(&shop, Some(ENDING)).await?;
    assert_eq!(states(&shop, slice::from_ref(&web)).await?, [Some(State::Paused)]);
    assert_eq!(in_time.resume().await?, BTreeSet::new(), "a pause that ended before its limit");

    let late = pause(&shop, Some(LIMIT)).await?;
    timeout(ENDING, woken()).await.map_err(|_| "the limit passed and the container stays paused")??;
    let next = pause(&shop, Some(ENDING)).await?;
    assert_eq!(late.resume().await?, ids, "the limit woke it first");
    assert_eq!(next.resume().await?, BTreeSet::new(), "who pauses it after that limit decides when it goes on");

    let restarted = pause(&shop, None).await?;
    shop.restart(&web).await?;
    assert_eq!(restarted.resume().await?, ids, "it runs since a restart");

    let point = Fault::CrashAfter.at(0);
    let docker = shop.cut(&point, Call::is_pause)?;
    let ended = docker.run(pause(&docker, Some(LIMIT))).await?;
    assert_eq!((ended.is_none(), point.is_reached()), (true, true), "the program died once the container was paused");
    timeout(ENDING, woken()).await.map_err(|_| "a program that died leaves the container paused")??;

    let docker = shop.cut(&Failpoint::off(), Call::is_write)?;
    let unreachable = pause(&docker, None).await?;
    drop(docker);
    assert!(unreachable.resume().await.is_err(), "a program without an engine learns what ran");
    shop.resume(&ids).await?;
    woken().await
}
