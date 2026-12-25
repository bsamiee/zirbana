use core::assert_matches;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;

use bollard::models::HealthStatusEnum;
use jiff::{Timestamp, ToSpan};
use serde_json::json;
use zirbana::names::Name;
use zirbana::project::Project;
use zirbana_deployment::containers::{declared, pinned};
use zirbana_deployment::host::SYSTEM;
use zirbana_deployment::ownership::{labelled, project};
use zirbana_docker::Label;
use zirbana_docker::expiry::Deadline;
use zirbana_docker::projects::plan::Plan;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::resources::resolved;

use crate::support::endpoint::local_docker;
use crate::support::{own_project, unique};

#[tokio::test]
async fn a_replacement_keeps_the_renewed_deadline_of_the_container_before_it() -> Result<(), Box<dyn core::error::Error>> {
    let docker = local_docker().await?;
    let backend = Name::try_new(unique("host-renew"))?;
    let project = project(&backend, &Name::try_new("local")?);
    own_project(&docker, &project.to_string())?;
    let engine = ServiceEngine::Valkey;
    let image = pinned(engine.image());
    let probe = ["valkey-cli", "-e", "ping"];
    let bridge = project.network().name;
    let name = format!("{bridge}.cache");
    let now = Timestamp::now();
    let original = now.checked_add(1.hour())?;
    Box::pin(async {
        let gateway = docker.daemon().await?.gateway;
        let apply = async |revision: &str, instant: Timestamp, records: &BTreeMap<String, Deadline>| {
            let declaration = json!({
                "schema": env!("CARGO_PKG_VERSION"), "backend": backend,
                "local": { "containers": [{
                    "id": "container:cache", "image": image.reference,
                    "env": { "REVISION": revision },
                    "keep": { "ready": { "exec": probe, "within": "30s" } },
                    "lifetime": { "expiring": { "time": "1h", "renew": "activity" } }
                }] }
            });
            let definition = Project::from_json(&serde_json::to_vec(&declaration)?)?;
            let assessed = resolved(definition.document(), SYSTEM, &zirbana_placement::services::NativeNames::default()).map_err(super::diagnostics)?;
            let seen = docker.observe_project(&project, NonZero::<usize>::MIN).await.map_err(super::diagnostics)?;
            let [container] = assessed.containers.as_slice() else { return Err(io::Error::other("expected the declared cache container").into()) };
            let spec = declared(&project, container, gateway, &image, instant, (&seen.containers, records))?;
            let plan = Plan::new(&project, &[spec], &[], &seen)?;
            docker.apply_plan(&project, plan, NonZero::<usize>::MIN).await.map_err(super::diagnostics)?;
            let listed = docker.project_containers(&project).await?;
            let current = listed.into_iter().find(|candidate| project.runs_currently(candidate)).ok_or_else(|| io::Error::other(format!("Docker lists no {name}")))?;
            Ok::<_, Box<dyn core::error::Error>>(current)
        };
        let first = apply("first", now, &BTreeMap::new()).await?;
        let id = first.id.as_ref().ok_or_else(|| io::Error::other("Docker omitted the cache container ID"))?;
        let initial = docker.api().inspect_container(id, None).await?;
        assert_eq!(labelled(first.labels.as_ref(), Label::Deadline).map(str::parse).transpose()?, Some(original));
        assert_matches!(initial.state.as_ref(), Some(state) if state.running == Some(true) && state.health.as_ref().is_some_and(|health| health.status == Some(HealthStatusEnum::HEALTHY)), "the declared exec is Docker's own health check");
        let extended = now.checked_add(100.minutes())?;
        let renewed = Deadline { at: extended, accepted: 1, .. };
        let second = apply("second", now.checked_add(45.minutes())?, &BTreeMap::from([(id.clone(), renewed)])).await?;
        assert_ne!(second.id.as_ref(), Some(id), "the changed environment recreates the container");
        assert_eq!(labelled(second.labels.as_ref(), Label::Deadline).map(str::parse).transpose()?, Some(extended), "replacement keeps the renewed deadline instead of extending it");
        Ok::<_, Box<dyn core::error::Error>>(())
    })
    .await
}
