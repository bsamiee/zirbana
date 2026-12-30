use ipnet::IpNet;
use itertools::Itertools;

use crate::cluster::K3s;
use crate::errors::{Refusal, repeated};
use crate::network::{Mesh, Wireguard, overlap};
use crate::rules::Scope;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { document, environment, site, .. } = scope;
    let clusters = site.rows("clusters", &environment.clusters);
    let installed = clusters.clone().filter_map(|(at, cluster)| Some((at.keys(&["distribution", "k3s"]), cluster.k3s()?)));
    let members = installed.clone().flat_map(|(at, K3s { servers, agents, .. })| at.rows("servers", servers).chain(at.rows("agents", agents)).collect_vec());
    let absent = members.clone().filter_map(|(at, machine)| Some(at.refuse(scope.undeployable(machine)?)));
    let twice = repeated(members.map(|(at, machine)| (machine, at)), |machine| format!("`{machine}` is a member already. One machine takes one role in one cluster"));
    let blocks = site.rows("networks", &environment.networks).flat_map(|(at, network)| at.rows("blocks", &network.blocks));
    let mesh = match document.mesh(environment) {
        Some(Mesh::Wireguard(Wireguard { range: Some(range), .. })) => Some((None, IpNet::from(*range))),
        Some(Mesh::Wireguard(_) | Mesh::Tailscale(_) | Mesh::Netbird(_)) | None => None,
    };
    let blocks = blocks.map(|(at, block)| (Some(at), *block)).chain(mesh).collect_vec();
    let taken = installed.flat_map(|(at, k3s)| k3s.ranges().into_iter().cartesian_product(&blocks).map(move |((field, range), (other, block))| (at.key(field), range, other, block)));
    let taken = taken.filter(|(_, range, _, block)| overlap(block, range)).map(|(at, range, other, block)| {
        let refusal = at.refuse(format!("`{range}` overlaps `{block}`, which members reach outside the cluster"));
        other.iter().cloned().fold(refusal, Refusal::beside)
    });
    clusters.flat_map(|(at, cluster)| cluster.check(&at)).chain(absent).chain(twice).chain(taken).collect()
}
