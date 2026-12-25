use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio_util::task::AbortOnDropHandle;
use zirbana_docker::{Docker, Host, Namespace, Project};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_container_that_restarts_stays_a_member_of_its_network_and_a_stranger_is_told_apart() -> Result<(), Box<dyn core::error::Error>> {
    let (home, project) = (TempDir::new_in("/tmp")?, Project::new(Namespace::new("networks"), "shop"));
    let socket = home.path().join("docker.sock");
    let listed = |id: &str, joined: &str| json!({ "Id": id, "Names": [format!("/{id}")], "NetworkSettings": { "Networks": { "shop": { "NetworkID": joined } } } });
    let endpoints = json!({ "ep-1f": { "Name": "web" }, "ep-2e": { "Name": "stranger" } });
    let bridge = json!({ "Id": "bridge", "Name": "shop", "Labels": project.labels(), "Containers": endpoints });
    let answers = [("/containers/json", json!([listed("web", "bridge"), listed("created", "")])), ("/networks", json!([bridge])), ("/networks/bridge", bridge), ("/volumes", json!({ "Volumes": [] }))];
    let routes = answers.into_iter().fold(Router::new(), |routes, (path, answer)| routes.route(&format!("/{{version}}{path}"), get(async move || Json(answer))));
    let listener = UnixListener::bind(&socket)?;
    let _serving = AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, routes).await }));
    let observed = Docker::connect(Host::socket(&socket))?.observe_project(&project, NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!(observed.network_members, BTreeMap::from([("bridge".to_owned(), BTreeSet::from(["ep-2e", "web"].map(str::to_owned)))]));
    Ok(())
}
