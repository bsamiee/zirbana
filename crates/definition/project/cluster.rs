use core::net::Ipv4Addr;
use std::collections::BTreeMap;

use ipnet::{IpNet, Ipv4Net};
use nonempty_collections::NEVec;

use crate::errors::{Refusal, Site};
use crate::names::{Name, text};
use crate::network::{host_bits, overlap};
use crate::reference::{Id, Kind, ResourceOptions};
use crate::schema::{builder, record};
use crate::values::SettingValue;

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Kubernetes cluster that can run apps of this environment, with their tasks and volumes. Select it with a placement rule.", transform = builder(&["id", "distribution"]))]
pub struct Cluster {
    pub id: Id<{ Kind::Cluster }>,
    #[schemars(description = "Cluster your team runs, or K3s that the engine installs on machines of this environment.")]
    pub distribution: Distribution,
    #[schemars(description = "Existing namespace for the objects of this environment. Omit to create one named after the backend and the environment.")]
    pub namespace: Option<Name> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl Cluster {
    #[must_use]
    pub const fn k3s(&self) -> Option<&K3s> {
        match &self.distribution {
            Distribution::K3s(k3s) => Some(k3s),
            Distribution::Kubernetes(_) => None,
        }
    }

    pub fn members(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> { self.k3s().into_iter().flat_map(K3s::members) }

    pub(crate) fn check(&self, at: &Site) -> Vec<Refusal> {
        match &self.distribution {
            Distribution::Kubernetes(Kubernetes { egress, .. }) =>
                at.keys(&["distribution", "kubernetes"]).rows("egress", egress).filter_map(|(at, range)| Some(at.refuse(host_bits(range)?))).collect(),
            Distribution::K3s(k3s @ K3s { servers, pods, services, .. }) => {
                let at = at.keys(&["distribution", "k3s"]);
                let count = servers.len().get();
                let even = count.is_multiple_of(2).then(|| format!("{count} servers keep their quorum through no more losses than {} do. State an odd number", count - 1));
                let [(_, pod_range), (_, service_range)] = k3s.ranges();
                let shared = overlap(&pod_range, &service_range).then(|| format!("`{services}` overlaps `{pods}` of the pods"));
                let spelled = k3s.ranges().into_iter().filter_map(|(field, range)| Some(at.key(field).refuse(host_bits(&range)?)));
                at.faults([(&["servers"], even), (&["services"], shared)]).chain(spelled).collect()
            }
        }
    }
}

#[record(derive_more::From)]
#[schemars(rename = "ClusterDistribution", description = "Cluster your team runs, or K3s that the engine installs.")]
pub enum Distribution {
    #[schemars(transform = builder(&[]))]
    Kubernetes(Kubernetes),
    #[schemars(transform = builder(&["version", "servers"]))]
    K3s(K3s),
}

#[record(Default)]
#[schemars(description = "Cluster your team runs. The engine changes its own objects there and leaves nodes, add-ons and other workloads alone. \
    Supply its kubeconfig as `ZIRBANA_CLUSTER_<NAME>_KUBECONFIG`.")]
pub struct Kubernetes {
    #[schemars(description = "Context of the kubeconfig. Omit to use its current context.")]
    pub context: Option<ContextName> = None,
    #[schemars(description = "Source ranges of connections that leave the cluster. Databases and firewalls outside it admit these ranges. \
        With a range of a declared network, its programs reach the machines there at private addresses.")]
    pub egress: Vec<IpNet> = Vec::new(),
}

#[record]
#[schemars(description = "K3s on machines of this environment. The engine installs its members, upgrades and replaces them one at a time and keeps the quorum of its control plane.")]
pub struct K3s {
    #[schemars(description = "Release to run, such as `v1.37.4+k3s1`. Change it to upgrade, by one minor version at a time.")]
    pub version: Version,
    #[schemars(description = "Machines of the control plane, each with a copy of the cluster's state. Three keep it available after losing one, five after losing two.")]
    #[schemars(with = "Vec<Id<{ Kind::Machine }>>", length(min = 1))]
    pub servers: NEVec<Id<{ Kind::Machine }>>,
    #[schemars(description = "Machines that run workloads alone.")]
    pub agents: Vec<Id<{ Kind::Machine }>> = Vec::new(),
    #[schemars(description = "IPv4 range of the pods, of which each member takes a `/24`. It overlaps no network that the members reach. A cluster keeps the range it started with.")]
    pub pods: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(10, 42, 0, 0), 16),
    #[schemars(description = "IPv4 range of the services. It overlaps no network that the members reach. A cluster keeps the range it started with.")]
    pub services: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(10, 43, 0, 0), 16),
    #[schemars(description = "Further options of K3s for every member, by their names in its configuration file, such as `kube-apiserver-arg`. \
        K3s checks their values when a member starts, and only logs a warning for a name it does not know. The engine refuses the options it sets itself. \
        By default, `disable` leaves out Traefik and the load balancer of K3s.")]
    pub settings: BTreeMap<String, K3sSetting> = BTreeMap::new(),
}

#[record(derive_more::From)]
#[schemars(description = "Value of a K3s option, or a list for an option that repeats.")]
#[serde(untagged, expecting = "expected text, a whole number, a boolean, or a list of these")]
pub enum K3sSetting {
    Value(SettingValue),
    List(Vec<SettingValue>),
}

impl K3s {
    pub fn members(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> { self.servers.iter().chain(&self.agents) }

    pub(crate) fn ranges(&self) -> [(&'static str, IpNet); 2] { [("pods", self.pods.into()), ("services", self.services.into())] }
}

text! {
    ContextName(withheld "the name of a context in a kubeconfig", r"[^\x00-\x1F\x7F]+");
    Version(named "a K3s release such as `v1.37.4+k3s1`", r"v[0-9]+\.[0-9]+\.[0-9]+\+k3s[0-9]+") like "v1.37.4+k3s1";
}

crate::Rewrite! { ContextName, Version }
