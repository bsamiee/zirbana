use core::sync::atomic::{AtomicBool, Ordering};
use core::{error::Error, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use tokio_util::task::AbortOnDropHandle;
use zirbana_docker::{Label, Namespace, Project};

use crate::pulls::daemon;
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
    let members = observed.network_members.into_iter().map(|(network, members)| (network, members.into_keys().collect())).collect::<BTreeMap<_, BTreeSet<_>>>();
    assert_eq!(members, BTreeMap::from([("bridge".to_owned(), BTreeSet::from(["created", "web"].map(str::to_owned)))]));
    Ok(())
}

#[tokio::test]
async fn an_observation_waits_for_a_container_docker_is_removing_and_leaves_it_out() -> Result<(), Box<dyn Error>> {
    let project = Project::new(Namespace::new("removals"), "shop");
    let labels = project.labels().into_iter().chain([(project.namespace.key(Label::Contents), "{}".to_owned())]).collect::<BTreeMap<_, _>>();
    let refused = |status: StatusCode, message: &str| (status, Json(json!({ "message": message })));
    let removed = Arc::new(AtomicBool::new(false));
    let removing = Arc::clone(&removed);
    let removal = async move || {
        removing.store(true, Ordering::Relaxed);
        Json(json!({ "StatusCode": 0 }))
    };
    let inspected = async move || {
        let is_held = !removed.load(Ordering::Relaxed);
        is_held.then(|| Json(json!({ "Id": "web", "State": { "Status": "removing" } }))).ok_or_else(|| refused(StatusCode::NOT_FOUND, "No such container: web"))
    };
    let routes = Router::new()
        .route("/{version}/containers/json", get(async move || Json(json!([{ "Id": "web", "Names": ["/web"], "Labels": labels }]))))
        .route("/{version}/containers/web/archive", get(async move || refused(StatusCode::INTERNAL_SERVER_ERROR, "RWLayer of container web is unexpectedly nil")))
        .route("/{version}/containers/web/wait", post(removal))
        .route("/{version}/containers/web/json", get(inspected))
        .route("/{version}/networks", get(async || Json(json!([]))))
        .route("/{version}/volumes", get(async || Json(json!({ "Volumes": [] }))));
    let served = daemon(routes)?;
    let observed = served.docker.observe_project(&project, NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!((observed.containers, observed.listed), (Vec::new(), Vec::new()));
    Ok(())
}
