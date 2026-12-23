use core::time::Duration;
use std::collections::{BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde::de::IgnoredAny;
use zirbana_registry::{PinnedImage, platforms};

use crate::client::Docker;
use crate::containers::exec::Limits;
use crate::containers::health::{IMAGES, unchecked, unlogged};
use crate::containers::is_running;
use crate::containers::temporary::Temporary;
use crate::errors::{DockerError, decode};
use crate::projects::{Label, Namespace, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Listing {
    nftables: (IgnoredAny, Listed),
}

#[derive(Deserialize)]
struct Listed {
    counter: Counter,
}

#[derive(Deserialize)]
struct Counter {
    packets: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub(crate) async fn accepted_connections(&self, namespace: &Namespace, id: &str) -> Result<Option<u64>, DockerError> {
        const COUNT: &str = r#"for link in /sys/class/net/*; do link=${link##*/}; [ "$link" = lo ] || devices="${devices:+$devices, }\"$link\""; done
{
    echo 'add table netdev activity'
    echo 'add counter netdev activity accepted'
    [ -z "$devices" ] || printf '%s\n' "add chain netdev activity egress { type filter hook egress devices = { $devices } priority 0; policy accept; }" \
        'flush chain netdev activity egress' "$RULES"
    echo 'list counter netdev activity accepted'
} | nft --json --file -"#;
        let target = self.container(id).await?.ok_or_else(|| DockerError::missing(id))?;
        if !is_running(&target) {
            return Ok(None);
        }
        let mode = target.host_config.as_ref().and_then(|host| host.network_mode.as_deref()).unwrap_or_default();
        (mode != "host" && !mode.starts_with("container:")).ok_or_else(|| DockerError::SharedNetwork { container: id.to_owned() })?;
        let platform = self.platform().await?;
        let image = self.acquire(&PinnedImage::parse(IMAGES.kube_proxy)?, Some(&platform)).await?;
        let networks = target.network_settings.and_then(|settings| settings.networks).unwrap_or_default();
        let limits = Limits { within: Duration::from_secs(30), bytes: 64 * 1024 };
        let deadline = Timestamp::now().checked_add(SignedDuration::try_from(limits.within)?)?;
        let mut labels = Project::helper(namespace.clone()).labels();
        labels.insert(namespace.key(Label::Deadline), deadline.to_string());
        let body = ContainerCreateBody {
            image: Some(image.id.to_string()),
            env: Some(vec![format!("RULES={}", rules(id, &networks)?)]),
            entrypoint: Some(["sh", "-c", COUNT].map(str::to_owned).to_vec()),
            healthcheck: Some(unchecked()),
            labels: Some(labels),
            host_config: Some(HostConfig { network_mode: Some(format!("container:{id}")), cap_add: Some(vec!["NET_ADMIN".to_owned()]), log_config: Some(unlogged()), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let helper = Temporary::create(self, body, Some(platforms::display(&platform).to_string())).await?;
        let counted = async {
            let listing = helper.run(limits).await?.success(helper.id(), "nft --json --file -".to_owned())?;
            Ok(decode::<Listing>(&format!("connection counter of container {id}"), &listing)?.nftables.1.counter.packets)
        }
        .await;
        DockerError::cleaned(counted, helper.close().await).map(Some)
    }
}

fn rules(container: &str, networks: &HashMap<String, EndpointSettings>) -> Result<String, DockerError> {
    fn stated(text: Option<&str>) -> Option<&str> { text.filter(|held| !held.is_empty()) }
    let parsed = |address: &str, length: i64| format!("{address}/{length}").parse::<IpNet>().map_err(|_| DockerError::missing(format!("address of container {container}")));
    let held = networks.values().flat_map(|endpoint| {
        [
            (stated(endpoint.ip_address.as_deref()), endpoint.ip_prefix_len, stated(endpoint.gateway.as_deref()), 32),
            (stated(endpoint.global_ipv6_address.as_deref()), endpoint.global_ipv6_prefix_len, stated(endpoint.ipv6_gateway.as_deref()), 128),
        ]
    });
    let (subnets, gateways): (Vec<_>, Vec<_>) =
        held.map(|(address, length, gateway, host)| (address.zip(length).map(|(subnet, bits)| parsed(subnet, bits)), gateway.map(|gateway| parsed(gateway, host)))).unzip();
    let subnets = subnets.into_iter().flatten().map_ok(|subnet| subnet.trunc()).collect::<Result<BTreeSet<_>, _>>()?;
    let gateways = gateways.into_iter().flatten().collect::<Result<BTreeSet<_>, _>>()?;
    let family_of = |network: &IpNet| if matches!(network, IpNet::V4(_)) { "ip" } else { "ip6" };
    let to = gateways.iter().into_group_map_by(|gateway| family_of(gateway)).into_iter().map(|(family, addresses)| (family, "", addresses.into_iter().map(IpNet::addr).join(", ")));
    let inside = subnets.iter().into_group_map_by(|subnet| family_of(subnet)).into_iter().map(|(family, prefixes)| (family, "!= ", prefixes.into_iter().join(", ")));
    let counted = "tcp flags & (syn | ack) == syn | ack counter name accepted";
    Ok(to.chain(inside).sorted().map(|(family, not, set)| format!("add rule netdev activity egress {family} daddr {not}{{ {set} }} {counted}")).join("\n"))
}
