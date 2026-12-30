use futures::{StreamExt, TryStreamExt, future};
use jiff::Timestamp;
use serde_json::json;
use tokio::time::timeout;
use zirbana_docker::containers::Exit;
use zirbana_docker::containers::events::Action;
use zirbana_docker::containers::logs::Selection;
use zirbana_docker::output::{self, Stream};

use super::{ENDING, Outcome, echoing, engine, project, with_settings};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn events_and_logs_follow_a_container_through_each_of_its_runs() -> Outcome<()> {
    let (docker, project, since) = (engine()?, project("runs")?, Timestamp::now());
    let long = "a".repeat(40_000);
    let body = json!({
        "Entrypoint": ["sh", "-c", "head -c \"$1\" /dev/zero | tr '\\0' a; echo; echo failed >&2; exit 3", "command", long.len().to_string()],
        "HostConfig": { "RestartPolicy": { "Name": "on-failure", "MaximumRetryCount": 1 } }
    });
    let id = docker.create(&with_settings(echoing(&project, "run"), body)?).await?;
    docker.launch(&id).await?;
    let failed = |restarts| Action::Exited { exit: Exit { status: 3, cause: None }, restarts };
    let expected = [Action::Created, Action::Started, failed(true), Action::Started, failed(false)];
    let events = docker.events(&project, since).take(expected.len()).try_collect::<Vec<_>>();
    let lines = docker.logs(&id, Selection { follow: true, .. }).try_collect::<Vec<_>>();
    let (events, lines) = timeout(ENDING, future::join(events, lines)).await?;
    docker.remove(&id).await?;
    assert_eq!(events?.into_iter().map(|event| event.action).collect::<Vec<_>>(), expected, "events of {id}");
    let mut printed = lines?.iter().map(|line| (line.stream, output::text(&line.bytes))).collect::<Vec<_>>();
    printed.sort_unstable();
    let expected = [(Stream::Stdout, long.as_str()), (Stream::Stdout, &long), (Stream::Stderr, "failed"), (Stream::Stderr, "failed")];
    assert_eq!(printed, expected.map(|(stream, line)| (stream, line.to_owned())), "lines of {id}");
    Ok(())
}
