use core::{error::Error, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use axum::{Json, Router, routing::get};
use serde_json::json;
use tokio_util::task::AbortOnDropHandle;
use zirbana_docker::{Namespace, Project};

use crate::transport::listen;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn network_membership_includes_created_containers_and_excludes_other_networks_with_the_same_name() -> Result<(), Box<dyn Error>> {
    let (_home, listener, docker) = listen()?;
    let project = Project::new(Namespace::new("networks"), "shop");
    let listed = |id: &str, joined: &str| json!({ "Id": id, "Names": [format!("/{id}")], "NetworkSettings": { "Networks": { "shop": { "NetworkID": joined } } } });
    let bridge = json!({ "Id": "bridge", "Name": "shop", "Labels": project.labels() });
    let answers = [("/containers/json", json!([listed("web", "bridge"), listed("created", ""), listed("elsewhere", "other")])), ("/networks", json!([bridge])), ("/volumes", json!({ "Volumes": [] }))];
    let routes = answers.into_iter().fold(Router::new(), |routes, (path, answer)| routes.route(&format!("/{{version}}{path}"), get(async move || Json(answer))));
    let _serving = AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, routes).await }));
    let observed = docker.observe_project(&project, NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!(observed.network_members, BTreeMap::from([("bridge".to_owned(), BTreeSet::from(["created", "web"].map(str::to_owned)))]));
    Ok(())
}
