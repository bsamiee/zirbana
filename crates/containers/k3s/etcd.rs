use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;

use http::Request;
use k8s_openapi::api::core::v1::Node;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Api;
use kube::api::{Patch, PatchParams};
use serde::Deserialize;
use tokio::time::Instant;
use zirbana_kubernetes::{Cluster, KubernetesError};
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::supervision::Check;

use crate::configuration::NodeName;
use crate::errors::K3sError;
use crate::observation::EtcdMember;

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
    const METRICS: NonZero<u16> = const { NonZero::new(2381).unwrap() };
    const LIMIT: Duration = Duration::from_secs(5);
    let connect = async |port: NonZero<u16>| {
        let address = SocketAddr::new(loopback, port.get());
        Ok::<_, MachineError>((address, server.connect(address).await?))
    };
    Check::Http { port: METRICS, path: "/readyz".to_owned() }.ask(Instant::now() + LIMIT, connect, async |_| Ok(())).await.is_ok()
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
