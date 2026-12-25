use std::collections::{BTreeSet, HashMap};
use std::os::fd::AsRawFd;
use std::path::Path;

use bollard::models::{NetworkCreateRequest, VolumeCreateRequest};
use rstest::rstest;
use rustix::io::fcntl_dupfd_cloexec;
use zirbana_docker::projects::removal::Scope;
use zirbana_docker::{ContainerSpec, Docker, Host, Label, Owner, Project};
use zirbana_docker_tests::{Object, own};

use crate::{BOUND, Outcome, echoing, engine, project, removed, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Remover {
    Caller,
    Reaper,
}

async fn started(engine: &Docker, session: &Project) -> Outcome<BTreeSet<String>> {
    let (network, volume) = (session.network(), session.container_name("data"));
    engine.ensure_network(&session.namespace, NetworkCreateRequest { labels: Some(session.labels()), ..network.clone() }).await?;
    engine.ensure_volume(&session.namespace, VolumeCreateRequest { name: Some(volume.clone()), labels: Some(session.labels()), ..VolumeCreateRequest::default() }).await?;
    let mut supervised = echoing(session, "worker");
    supervised.body.labels = Some(HashMap::from([(session.namespace.key(Label::Manager), "worker".to_owned())]));
    for spec in [echoing(session, "web"), supervised] {
        engine.converge(&ContainerSpec { project: session.clone(), ..spec }).await.map_err(shown)?;
    }
    held(engine, session).await
}

async fn held(engine: &Docker, session: &Project) -> Outcome<BTreeSet<String>> {
    let observed = engine.observe_project(session, BOUND).await.map_err(shown)?;
    let is_ours = |labels: Option<&HashMap<String, String>>| session.labels().iter().all(|(key, value)| labels.and_then(|held| held.get(key)) == Some(value));
    let containers = observed.listed.into_iter().filter(|held| is_ours(held.labels.as_ref())).filter_map(|held| held.id);
    let networks = observed.networks.into_iter().filter(|held| is_ours(held.labels.as_ref())).filter_map(|held| held.id);
    Ok(containers.chain(networks).chain(observed.volumes.into_iter().filter(|held| is_ours(Some(&held.labels))).map(|held| held.name)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_scope_ends_with_what_its_sessions_hold_and_leaves_what_no_session_holds(
    #[values(Remover::Caller, Remover::Reaper)] remover: Remover,
    #[values(Some("one"), None)] session: Option<&str>,
) -> Outcome<()> {
    let (engine, shop) = (engine()?, project("scopes")?);
    let owner = |name: &str| Owner { home: "home".to_owned(), session: name.to_owned(), engine: "engine".to_owned() };
    let [one, other] = ["one", "other"].map(|name| Project { name: format!("shop-{name}"), ..shop.clone() }.owned_by(owner(name)));
    own(None, &[Object::Labelled(&shop.namespace.key(Label::Home), "home")])?;
    let durable = shop.container_name("durable");
    let mut labels = owner("none").labels(&shop.namespace);
    labels.remove(&shop.namespace.key(Label::Session));
    engine.api().create_volume(VolumeCreateRequest { name: Some(durable.clone()), labels: Some(labels), ..VolumeCreateRequest::default() }).await?;
    let (first, second) = (started(&engine, &one).await?, started(&engine, &other).await?);
    assert_eq!((first.len(), second.len()), (4, 4), "two containers, a network and a volume of each session");
    let scope = Scope { namespace: &shop.namespace, home: "home", engine: "engine", session, project: None };
    match remover {
        Remover::Caller => engine.remove_scope(scope, BOUND).await.map_err(shown)?,
        Remover::Reaper => {
            let folder = fcntl_dupfd_cloexec(fs_err::File::open("/var/run")?, 1 << 10)?;
            let caller = Docker::connect(Host::socket(Path::new(&format!("/proc/self/fd/{}/docker.sock", folder.as_raw_fd()))))?;
            let reaper = caller.reaper(scope).await?;
            let prefix = format!("/{}.reaper.", shop.namespace);
            let listed = engine.api().list_containers(None).await?.into_iter().find(|held| held.names.iter().flatten().any(|name| name.starts_with(&prefix)));
            assert_eq!((held(&engine, &one).await?, held(&engine, &other).await?), (first, second.clone()), "all stay while the caller lives");
            drop((reaper, caller));
            removed(&engine, &listed.and_then(|held| held.id).ok_or("no reaper runs")?).await?;
        }
    }
    let kept = if session.is_some() { second } else { BTreeSet::new() };
    assert_eq!((held(&engine, &one).await?, held(&engine, &other).await?), (BTreeSet::new(), kept));
    assert!(engine.volume(&durable).await?.is_some(), "a volume that no session holds");
    Ok(())
}
