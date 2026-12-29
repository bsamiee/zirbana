use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use serde_json::json;
use tokio::time::timeout;
use zirbana_docker::containers::events::State;
use zirbana_docker::containers::exec::Exit;
use zirbana_docker::containers::output::{self, Selection, Stream};

use super::{ENDING, Outcome, echoing, engine, project, with_settings};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_container_that_docker_restarts_reports_each_of_its_runs() -> Outcome<()> {
    let (docker, project, since) = (engine()?, project("events")?, Timestamp::now());
    let failing = json!({ "Entrypoint": ["sh", "-c", "exit 3"], "HostConfig": { "RestartPolicy": { "Name": "on-failure", "MaximumRetryCount": 1 } } });
    let id = docker.create(&with_settings(echoing(&project, "run"), failing)?).await?;
    docker.launch(&id).await?;
    let failed = |restarts| State::Exited { exit: Exit { status: 3, cause: None }, restarts };
    let expected = [State::Created, State::Started, failed(true), State::Started, failed(false)];
    let events = timeout(ENDING, docker.events(&project, since).take(expected.len()).try_collect::<Vec<_>>()).await?;
    docker.remove(&id).await?;
    assert_eq!(events?.into_iter().map(|event| event.state).collect::<Vec<_>>(), expected, "events of {id}");
    Ok(())
}

#[tokio::test]
async fn logs_follow_a_container_through_each_of_its_runs() -> Outcome<()> {
    let (docker, project) = (engine()?, project("logs")?);
    let long = "a".repeat(40_000);
    let body = json!({
        "Entrypoint": ["sh", "-c", "head -c \"$1\" /dev/zero | tr '\\0' a; echo; echo failed >&2; exit 3", "command", long.len().to_string()],
        "HostConfig": { "RestartPolicy": { "Name": "on-failure", "MaximumRetryCount": 1 } }
    });
    let id = docker.create(&with_settings(echoing(&project, "run"), body)?).await?;
    docker.launch(&id).await?;
    let lines = timeout(ENDING, docker.logs(&id, Selection { follow: true, .. }).try_collect::<Vec<_>>()).await?;
    docker.remove(&id).await?;
    let mut printed = lines?.iter().map(|line| (line.stream, output::text(&line.bytes))).collect::<Vec<_>>();
    printed.sort_unstable();
    let expected = [(Stream::Stdout, long.as_str()), (Stream::Stdout, &long), (Stream::Stderr, "failed"), (Stream::Stderr, "failed")];
    assert_eq!(printed, expected.map(|(stream, line)| (stream, line.to_owned())), "lines of {id}");
    Ok(())
}
