use core::{assert_matches, pin::pin, time::Duration};
use std::{collections::BTreeSet, io, os::fd::AsRawFd, path::Path};

use futures::{TryStreamExt, future::join_all};
use rustix::io::fcntl_dupfd_cloexec;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::timeout;
use tokio_util::task::AbortOnDropHandle;
use zirbana_docker::{Docker, DockerError, Host, Label, Owner, Project, projects::removal::Scope};
use zirbana_docker_tests::{Object, docker, own};
use zirbana_faults::wire;

use super::{BOUND, ENDING, Outcome, changes, echoing, engine, mounted_web, project, removed, with_settings};

// --- [VALUES] --------------------------------------------------------------------------

const RECONNECTION: Duration = Duration::from_secs(3);

// --- [FIXTURES] ------------------------------------------------------------------------

async fn started(engine: &Docker, session: &Project) -> Outcome<BTreeSet<String>> {
    let engine = engine.project(session, BOUND);
    engine.install(&mounted_web(session)?).await?;
    let worker = with_settings(echoing(session, "worker"), json!({ "Labels": { (session.namespace.key(Label::Manager)): "worker" } }))?;
    engine.install(&worker).await?;
    Ok(held(session)?)
}

fn held(session: &Project) -> io::Result<BTreeSet<String>> {
    let label = format!("label={}={session}", session.namespace.key(Label::Project));
    let kinds = [["ps", "--no-trunc", "--all"].as_slice(), &["network", "ls", "--no-trunc"], &["volume", "ls"]];
    let listed = kinds.map(|kind| docker(&[kind, &["--quiet", "--filter", &label]].concat(), ""));
    Ok(listed.into_iter().collect::<io::Result<Vec<_>>>()?.iter().flat_map(|ids| ids.lines()).map(str::to_owned).collect())
}

async fn disconnect(relay: AbortOnDropHandle<io::Result<()>>, socket: &Path) -> Outcome<()> {
    relay.abort();
    match relay.await {
        Err(ended) if ended.is_cancelled() => Ok(fs_err::remove_file(socket)?),
        ended => Err(format!("the relay ended by itself: {ended:?}").into()),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_session_goes_with_its_process_and_the_others_with_their_scope() -> Outcome<()> {
    let (engine, shop) = (engine()?, project("scopes")?.project);
    let [of_home, of_engine] = [(Label::Home, "home"), (Label::Engine, "engine")].map(|(label, value)| format!("--label={}={value}", shop.namespace.key(label)));
    own(None, &[Object::Labelled(&shop.namespace.key(Label::Home), "home")])?;
    let durable = shop.container_name("durable");
    docker(&["volume", "create", &of_home, &of_engine, &durable], "")?;
    let [one, other] = ["one", "other"].map(|name| {
        let owner = Owner { home: "home".to_owned(), session: name.to_owned(), engine: "engine".to_owned() };
        Project { name: format!("shop-{name}"), ..shop.clone() }.owned_by(owner)
    });
    let (first, second) = (started(&engine, &one).await?, started(&engine, &other).await?);
    assert_eq!((first.len(), second.len()), (4, 4), "two containers, a network and a volume of each session");
    let client = engine.project(&one, BOUND);
    let refused = client.remove_owned(first.iter().map(String::as_str)).await.map_err(|refused| refused.failures().count());
    assert_eq!(refused, Err(2), "only its scope removes the containers of a session");
    let networks = join_all(first.iter().map(|id| client.remove_owned_network(id))).await;
    assert_eq!(networks.iter().filter(|removed| removed.is_err()).count(), 1, "only its scope removes the network of a session: {networks:?}");
    let scope = |session| Scope { namespace: &shop.namespace, home: "home", engine: "engine", session };
    let folder = fcntl_dupfd_cloexec(fs_err::File::open("/var/run")?, 1 << 10)?;
    let caller = Docker::connect(Host::socket(Path::new(&format!("/proc/self/fd/{}/docker.sock", folder.as_raw_fd()))))?;
    let reaper = caller.reaper(scope(Some("one")), RECONNECTION).await?;
    let id = docker(&["ps", "--quiet", "--filter", &format!("name=^/{}.reaper.", shop.namespace)], "")?;
    assert_eq!((held(&one)?, held(&other)?), (first, second.clone()), "all stay while the caller lives");
    drop((reaper, caller));
    removed(&engine, &id).await?;
    assert_eq!((held(&one)?, held(&other)?), (BTreeSet::new(), second), "after the end of the caller");
    engine.remove_scope(scope(None), BOUND).await?;
    assert_eq!(held(&other)?, BTreeSet::new(), "after the removal of all sessions");
    assert!(engine.volume(&durable).await?.is_some(), "a volume that no session holds");
    Ok(())
}

#[tokio::test]
async fn a_session_outlasts_a_lost_connection_and_ends_when_its_owner_stays_away() -> Outcome<()> {
    let (engine, shop, folder) = (engine()?, project("reconnection")?.project, TempDir::new_in("/tmp")?);
    own(None, &[Object::Labelled(&shop.namespace.key(Label::Home), "home")])?;
    let scope = Scope { namespace: &shop.namespace, home: "home", engine: "engine", session: Some("session") };
    let session = shop.clone().owned_by(Owner { home: "home".to_owned(), session: "session".to_owned(), engine: "engine".to_owned() });
    let settings = json!({ "Entrypoint": ["sh", "-c", "trap '' TERM; exec tail -f /dev/null"], "StopTimeout": 2 * ENDING.as_secs() });
    let client = engine.project(&session, BOUND);
    client.install(&with_settings(echoing(&session, "web"), settings)?).await?;
    let objects = held(&session)?;

    let (upstream, socket) = (engine.host().local_socket().ok_or("the engine has no local socket")?, folder.path().join("docker.sock"));
    let first = wire::relay(&socket, upstream)?;
    let caller = Docker::connect(Host::virtual_machine(&socket))?;
    let mut reaper = caller.reaper(scope, RECONNECTION).await?;
    disconnect(first, &socket).await?;
    let second = wire::relay(&socket, upstream)?;
    assert_matches!(timeout(2 * RECONNECTION, reaper.lost()).await, Err(_), "the owner is back in time");
    assert_eq!(held(&session)?, objects, "all stay for an owner who is back in time");

    let mut kills = pin!(changes(&client, &["kill"]));
    disconnect(second, &socket).await?;
    timeout(ENDING, kills.try_next()).await??.ok_or("Docker ended its events")?;
    let _late = wire::relay(&socket, upstream)?;
    assert_matches!(timeout(ENDING, reaper.lost()).await?, DockerError::OwnerTimeout, "the owner is back during the removal");
    assert_matches!(reaper.lost().await, DockerError::OwnerTimeout, "whoever asks again hears the same");
    assert_eq!(held(&session)?, objects, "the container has not stopped yet");
    Ok(())
}
