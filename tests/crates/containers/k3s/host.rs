use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::core::v1::ConfigMap;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{ListParams, PostParams};
use kube::{Api, ResourceExt};
use zirbana_k3s::Members;
use zirbana_k3s::configuration::NodeName;

// --- [MODULES] -------------------------------------------------------------------------

mod recovery;
mod removal;
mod replacement;
mod upgrade;

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn write_mark(members: Members<'_>, name: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
    let labels = BTreeMap::from([("trial".to_owned(), "mark".to_owned())]);
    let mark = ConfigMap { metadata: ObjectMeta { name: Some(name.to_owned()), labels: Some(labels), ..ObjectMeta::default() }, ..ConfigMap::default() };
    Api::<ConfigMap>::default_namespaced(members.connect().await?.api().clone()).create(&PostParams::default(), &mark).await?;
    Ok(())
}

async fn read_marks(members: Members<'_>) -> Result<BTreeSet<String>, Box<dyn Error + Send + Sync>> {
    let marks = Api::<ConfigMap>::default_namespaced(members.connect().await?.api().clone()).list(&ListParams::default().labels("trial=mark")).await?;
    Ok(marks.iter().map(ResourceExt::name_any).collect())
}

async fn voters(members: Members<'_>) -> Result<BTreeSet<NodeName>, Box<dyn Error + Send + Sync>> {
    let control_plane = members.observe().await?.control_plane.map_err(|failure| failure.unwrap_or_else(|| "no server has a database".to_owned()))?;
    Ok(control_plane.voters.into_iter().filter(|(_, voter)| voter.is_ready).map(|(node, _)| node).collect())
}
