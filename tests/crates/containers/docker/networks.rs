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
    let (socket, name, labels) = (home.path().join("docker.sock"), project.container_name("web"), project.labels());
    let endpoints = json!({ "ep-1f": { "Name": name }, "ep-2e": { "Name": "stranger" } });
    let joined = json!({ "Networks": { project.network().name: { "NetworkID": "bridge" } } });
    let answers = [
        ("/containers/json", json!([{ "Id": "web", "Names": [format!("/{name}")], "Labels": labels, "NetworkSettings": joined }])),
        ("/containers/web/json", json!({ "Id": "web", "Name": format!("/{name}") })),
        ("/networks", json!([{ "Id": "bridge", "Name": project.network().name, "Labels": labels }])),
        ("/networks/bridge", json!({ "Id": "bridge", "Name": project.network().name, "Containers": endpoints })),
        ("/volumes", json!({ "Volumes": [] })),
    ];
    let routes = answers.into_iter().fold(Router::new(), |routes, (path, answer)| routes.route(&format!("/{{version}}{path}"), get(async move || Json(answer))));
    let listener = UnixListener::bind(&socket)?;
    let _serving = AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, routes).await }));
    let observed = Docker::connect(Host::socket(&socket))?.observe_project(&project, NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!(observed.network_members, BTreeMap::from([("bridge".to_owned(), BTreeSet::from(["ep-2e", "web"].map(str::to_owned)))]));
    Ok(())
}
