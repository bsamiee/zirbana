use std::{collections::BTreeSet, io, os::fd::AsRawFd, path::Path};

use futures::future::join_all;
use rstest::rstest;
use rustix::io::fcntl_dupfd_cloexec;
use serde_json::json;
use zirbana_docker::{Docker, Host, Label, Owner, Project, projects::removal::Scope};
use zirbana_docker_tests::{Object, docker, own};

use crate::{BOUND, Outcome, echoing, engine, mounted_web, project, removed, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn started(engine: &Docker, session: &Project) -> Outcome<BTreeSet<String>> {
    engine.converge(&mounted_web(session)?).await.map_err(shown)?;
    let worker = with_settings(echoing(session, "worker"), json!({ "Labels": { (session.namespace.key(Label::Manager)): "worker" } }))?;
    engine.converge(&worker).await.map_err(shown)?;
    Ok(held(session)?)
}

fn held(session: &Project) -> io::Result<BTreeSet<String>> {
    let label = format!("label={}={session}", session.namespace.key(Label::Project));
    let kinds = [["ps", "--no-trunc", "--all"].as_slice(), &["network", "ls", "--no-trunc"], &["volume", "ls"]];
    let listed = kinds.map(|kind| docker(&[kind, &["--quiet", "--filter", &label]].concat(), ""));
    Ok(listed.into_iter().collect::<io::Result<Vec<_>>>()?.iter().flat_map(|ids| ids.lines()).map(str::to_owned).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::reap_one_session(Some("one"))]
#[case::remove_all_sessions(None)]
#[tokio::test]
async fn scope_removal_preserves_objects_outside_the_selected_sessions(#[case] session: Option<&str>) -> Outcome<()> {
    let (engine, shop) = (engine()?, project("scopes")?);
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
    let refused = engine.remove_each(&one, first.iter().map(String::as_str), BOUND).await.map_err(|conflicts| conflicts.len().get());
    assert_eq!(refused, Err(2), "only its scope removes the containers of a session");
    let networks = join_all(first.iter().map(|id| engine.remove_owned_network(&one, id))).await;
    assert_eq!(networks.iter().filter(|removed| removed.is_err()).count(), 1, "only its scope removes the network of a session: {networks:?}");
    let scope = Scope { namespace: &shop.namespace, home: "home", engine: "engine", session };
    let kept = match session {
        None => {
            engine.remove_scope(scope, BOUND).await.map_err(shown)?;
            BTreeSet::new()
        }
        Some(_) => {
            let folder = fcntl_dupfd_cloexec(fs_err::File::open("/var/run")?, 1 << 10)?;
            let caller = Docker::connect(Host::socket(Path::new(&format!("/proc/self/fd/{}/docker.sock", folder.as_raw_fd()))))?;
            let reaper = caller.reaper(scope).await?;
            let id = docker(&["ps", "--quiet", "--filter", &format!("name=^/{}.reaper.", shop.namespace)], "")?;
            assert_eq!((held(&one)?, held(&other)?), (first, second.clone()), "all stay while the caller lives");
            drop((reaper, caller));
            removed(&engine, &id).await?;
            second
        }
    };
    assert_eq!((held(&one)?, held(&other)?), (BTreeSet::new(), kept));
    assert!(engine.volume(&durable).await?.is_some(), "a volume that no session holds");
    Ok(())
}
