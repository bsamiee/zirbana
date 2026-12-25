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
async fn a_container_is_a_member_of_its_network_before_it_starts_and_of_no_other_with_its_name() -> Result<(), Box<dyn core::error::Error>> {
    let (home, project) = (TempDir::new_in("/tmp")?, Project::new(Namespace::new("networks"), "shop"));
    let socket = home.path().join("docker.sock");
    let listed = |id: &str, joined: &str| json!({ "Id": id, "Names": [format!("/{id}")], "NetworkSettings": { "Networks": { "shop": { "NetworkID": joined } } } });
    let bridge = json!({ "Id": "bridge", "Name": "shop", "Labels": project.labels() });
    let answers = [("/containers/json", json!([listed("web", "bridge"), listed("created", ""), listed("elsewhere", "other")])), ("/networks", json!([bridge])), ("/volumes", json!({ "Volumes": [] }))];
    let routes = answers.into_iter().fold(Router::new(), |routes, (path, answer)| routes.route(&format!("/{{version}}{path}"), get(async move || Json(answer))));
    let listener = UnixListener::bind(&socket)?;
    let _serving = AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, routes).await }));
    let observed = Docker::connect(Host::socket(&socket))?.observe_project(&project, NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!(observed.network_members, BTreeMap::from([("bridge".to_owned(), BTreeSet::from(["created", "web"].map(str::to_owned)))]));
    Ok(())
}
