use core::time::Duration;
use std::collections::{BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig};
use ipnet::IpNet;
use itertools::Itertools;
use serde_json::Value;
use zirbana_registry::{PinnedImage, platforms};

use crate::client::Docker;
use crate::containers::connections::IMAGES;
use crate::containers::exec::Limits;
use crate::containers::is_running;
use crate::containers::temporary::Temporary;
use crate::errors::{DockerError, decode};
use crate::expiry::helper_labels;
use crate::projects::Namespace;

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
        let body = ContainerCreateBody {
            image: Some(image.id.to_string()),
            env: Some(vec![format!("RULES={}", rules(id, &networks)?)]),
            entrypoint: Some(["sh", "-c", COUNT].map(str::to_owned).to_vec()),
            labels: Some(helper_labels(namespace, limits.within)?),
            host_config: Some(HostConfig { network_mode: Some(format!("container:{id}")), cap_add: Some(vec!["NET_ADMIN".to_owned()]), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let helper = Temporary::create(self, body, Some(platforms::display(&platform).to_string())).await?;
        let counted = async {
            let listing = helper.run(limits).await?.success(helper.id(), "nft --json --file -".to_owned())?;
            let subject = format!("connection counter of container {id}");
            decode::<Value>(&subject, &listing)?.pointer("/nftables/1/counter/packets").and_then(Value::as_u64).ok_or_else(|| DockerError::missing(subject))
        }
        .await;
        DockerError::cleaned(counted, helper.close().await).map(Some)
    }
}

fn rules(container: &str, networks: &HashMap<String, EndpointSettings>) -> Result<String, DockerError> {
    let destinations = networks.values().flat_map(|endpoint| {
        [
            ("ip daddr", &endpoint.gateway, Some(32)),
            ("ip daddr !=", &endpoint.ip_address, endpoint.ip_prefix_len),
            ("ip6 daddr", &endpoint.ipv6_gateway, Some(128)),
            ("ip6 daddr !=", &endpoint.global_ipv6_address, endpoint.global_ipv6_prefix_len),
        ]
    });
    let parsed = destinations.filter_map(|(destination, address, length)| {
        let network = format!("{}/{}", address.as_deref().filter(|address| !address.is_empty())?, length?).parse::<IpNet>();
        Some(network.map(|network| (destination, network.trunc())).map_err(|source| DockerError::malformed(format!("address of container {container}"), source)))
    });
    let grouped = parsed.collect::<Result<BTreeSet<_>, _>>()?.into_iter().into_group_map().into_iter().sorted();
    let rules = grouped.map(|(destination, set)| format!("add rule netdev activity egress {destination} {{ {} }} tcp flags & (syn | ack) == syn | ack counter name accepted", set.iter().join(", ")));
    Ok(rules.into_iter().join("\n"))
}
