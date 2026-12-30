use core::error::Error;
use core::net::{IpAddr, SocketAddr};
use core::pin::pin;
use core::time::Duration;

use futures::future::{Either, select};
use http::{Request, header::HOST};
use http_body_util::Empty;
use hyper::{body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use k8s_openapi::api::core::v1::Node;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Api;
use kube::api::{Patch, PatchParams};
use serde::Deserialize;
use tokio::time::timeout;
use zirbana_kubernetes::{Cluster, KubernetesError};
use zirbana_machine::Machine;

use crate::configuration::NodeName;
use crate::errors::K3sError;
use crate::membership::EtcdMember;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn members(cluster: &Cluster) -> Result<Vec<EtcdMember>, K3sError> {
    #[derive(Deserialize)]
    struct Listing {
        members: Vec<EtcdMember>,
    }
    let request = Request::get("/db/info").body(Vec::new())?;
    let Listing { members } = cluster.api().request(request).await.map_err(KubernetesError::from)?;
    Ok(members)
}

pub(crate) async fn is_ready(server: &Machine, loopback: IpAddr) -> bool {
    const METRICS: u16 = 2381;
    const LIMIT: Duration = Duration::from_secs(5);
    matches!(timeout(LIMIT, readiness(server, SocketAddr::new(loopback, METRICS))).await, Ok(Ok(true)))
}

async fn readiness(server: &Machine, address: SocketAddr) -> Result<bool, Box<dyn Error + Send + Sync>> {
    let request = Request::get("/readyz").header(HOST, address.to_string()).body(Empty::<Bytes>::new())?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(server.connect(address).await?)).await?;
    let answer = match select(pin!(sender.send_request(request)), pin!(connection)).await {
        Either::Left((answer, _)) => answer,
        Either::Right((_, answer)) => answer.await,
    };
    Ok(answer?.status().is_success())
}

pub(crate) async fn remove(cluster: &Cluster, node: &NodeName, EtcdMember { name, address, .. }: &EtcdMember) -> Result<(), K3sError> {
    let annotations = [("node-name", name.clone()), ("node-address", address.to_string()), ("remove", true.to_string())];
    let metadata = ObjectMeta {
        name: Some(node.to_string()),
        labels: Some([("node-role.kubernetes.io/etcd".to_owned(), true.to_string())].into()),
        annotations: Some(annotations.map(|(key, value)| (format!("etcd.k3s.cattle.io/{key}"), value)).into()),
        ..ObjectMeta::default()
    };
    let nodes = Api::<Node>::all(cluster.api().clone());
    let params = PatchParams::apply(env!("CARGO_PKG_NAME")).force();
    nodes.patch(&node.to_string(), &params, &Patch::Apply(Node { metadata, ..Node::default() })).await.map_err(KubernetesError::from)?;
    Ok(())
}
