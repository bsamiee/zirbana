use core::{assert_matches, future::ready, pin::pin, time::Duration};
use std::{collections::BTreeSet, io, os::fd::AsRawFd, path::Path};

use bollard::models::HostConfig;
use futures::{TryStreamExt, future::join_all};
use jiff::Timestamp;
use rustix::io::fcntl_dupfd_cloexec;
use tokio::time::timeout;
use zirbana_docker::containers::events::Action;
use zirbana_docker::{Docker, DockerError, Host, Label, Project, projects::removal::Scope};
use zirbana_docker_tests::{Object, Proxy, docker, own};

use super::{BOUND, ENDING, Outcome, Shop};

// --- [VALUES] --------------------------------------------------------------------------

const RECONNECTION: Duration = Duration::from_secs(3);

// --- [OPERATIONS] ----------------------------------------------------------------------

fn held(session: &Shop) -> io::Result<BTreeSet<String>> {
    let label = format!("label={}={}", session.project.namespace.key(Label::Project), session.project);
    let kinds = [["ps", "--no-trunc", "--all"].as_slice(), &["network", "ls", "--no-trunc"], &["volume", "ls"]];
    let listed = kinds.map(|kind| docker(&[kind, &["--quiet", "--filter", &label]].concat(), ""));
    Ok(listed.into_iter().collect::<io::Result<Vec<_>>>()?.iter().flat_map(|ids| ids.lines()).map(str::to_owned).collect())
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn started(session: &Shop) -> Outcome<BTreeSet<String>> {
    session.install(&session.storing("web")).await?;
    let mut worker = session.echoing("worker");
    worker.body.labels = Some([(session.project.namespace.key(Label::Manager), "worker".to_owned())].into());
    session.install(&worker).await?;
    Ok(held(session)?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_session_goes_with_its_process_and_the_others_with_their_scope() -> Outcome<()> {
    let shop = Shop::open("scopes")?;
    let (namespace, durable) = (&shop.project.namespace, shop.project.container_name("durable"));
    let [of_home, of_engine] = [(Label::Home, "home"), (Label::Engine, "engine")].map(|(label, value)| format!("--label={}={value}", namespace.key(label)));
    own(None, &[Object::Labelled(&namespace.key(Label::Home), "home")])?;
    docker(&["volume", "create", &of_home, &of_engine, &durable], "")?;
    let [one, other] = ["one", "other"].map(|name| shop.of(&Project { name: format!("shop-{name}"), ..shop.project.clone() }).in_session("home", name));
    let (first, second) = (started(&one).await?, started(&other).await?);
    assert_eq!((first.len(), second.len()), (4, 4), "two containers, a network and a volume of each session");
    let refused = one.remove_owned(first.iter().map(String::as_str)).await.map_err(|refused| refused.failures().count());
    assert_eq!(refused, Err(2), "only its scope removes the containers of a session");
    let networks = join_all(first.iter().map(|id| one.remove_owned_network(id))).await;
    assert_eq!(networks.iter().filter(|removed| removed.is_err()).count(), 1, "only its scope removes the network of a session: {networks:?}");
    let scope = |session| Scope { namespace, home: "home", engine: "engine", session };
    let folder = fcntl_dupfd_cloexec(fs_err::File::open("/var/run")?, 1 << 10)?;
    let caller = Docker::connect(Host::socket(Path::new(&format!("/proc/self/fd/{}/docker.sock", folder.as_raw_fd()))))?;
    let reaper = caller.reaper(scope(Some("one")), RECONNECTION).await?;
    let id = docker(&["ps", "--quiet", "--filter", &format!("name=^/{namespace}.reaper.")], "")?;
    assert_eq!((held(&one)?, held(&other)?), (first, second.clone()), "all stay while the caller lives");
    drop((reaper, caller));
    shop.removed(&id).await?;
    assert_eq!((held(&one)?, held(&other)?), (BTreeSet::new(), second), "after the end of the caller");
    shop.remove_scope(scope(None), BOUND).await?;
    assert_eq!(held(&other)?, BTreeSet::new(), "after the removal of all sessions");
    assert!(shop.volume(&durable).await?.is_some(), "a volume that no session holds");
    Ok(())
}

#[tokio::test]
async fn a_session_outlasts_a_lost_connection_and_ends_when_its_owner_stays_away() -> Outcome<()> {
    let shop = Shop::open("reconnection")?;
    let (namespace, session) = (&shop.project.namespace, shop.in_session("home", "session"));
    own(None, &[Object::Labelled(&namespace.key(Label::Home), "home")])?;
    let mut stubborn = session.program("web", "trap '' TERM; exec tail -f /dev/null", HostConfig::default());
    stubborn.body.stop_timeout = Some(60);
    session.install(&stubborn).await?;
    let objects = held(&session)?;

    let proxy = Proxy::new(shop.host().local_socket().ok_or("the engine has no local socket")?)?;
    let caller = Docker::connect(Host::virtual_machine(&proxy.socket))?;
    let mut reaper = caller.reaper(Scope { namespace, home: "home", engine: "engine", session: Some("session") }, RECONNECTION).await?;
    drop(proxy.withdraw()?);
    assert_matches!(timeout(2 * RECONNECTION, reaper.lost()).await, Err(_), "the owner is back in time");
    assert_eq!(held(&session)?, objects, "all stay for an owner who is back in time");

    let mut stops = pin!(session.events(Timestamp::now()).try_filter(|event| ready(event.action == Action::Signalled)));
    let absence = proxy.withdraw()?;
    timeout(ENDING, stops.try_next()).await??.ok_or("Docker ended its events")?;
    drop(absence);
    assert_matches!(timeout(ENDING, reaper.lost()).await?, DockerError::OwnerTimeout, "the owner is back during the removal");
    assert_matches!(reaper.lost().await, DockerError::OwnerTimeout, "whoever asks again hears the same");
    assert_eq!(held(&session)?, objects, "the container has not stopped yet");
    Ok(())
}
