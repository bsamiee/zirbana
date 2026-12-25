use core::error::Error;
use core::future::ready;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use aws_sdk_ec2::types::{IpPermission, IpRange};
use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts_tests::{Moto, converges, online};
use zirbana_docker_tests::cloud;
use zirbana_virtual_networks::resources::{IngressRule, Protocol};
use zirbana_virtual_networks::topology::{NetworkSpec, Observed, Part, ResourceKey, Source, SubnetSpec};
use zirbana_virtual_networks::{Networks, Topology};

use crate::cloud::connected;

// --- [FIXTURES] ------------------------------------------------------------------------

const NETWORK: &str = "shop";
const SETTLES: Duration = Duration::from_secs(30);

fn rule(port: u16, source: &str) -> Result<IngressRule, ipnet::AddrParseError> { Ok(IngressRule { protocol: Protocol::Tcp(port.into()), source: source.parse()? }) }

fn topology(networks: &Arc<dyn Networks>, owner: Uuid, ingress: &BTreeSet<IngressRule>) -> Result<Topology, Box<dyn Error>> {
    let subnet = SubnetSpec { location: Some("us-west-2a".to_owned()), ..SubnetSpec::default() };
    let spec = NetworkSpec {
        owner,
        source: Source::Create,
        prefixes: BTreeSet::from(["10.20.0.0/16".parse()?]),
        subnets: BTreeMap::from([("10.20.1.0/24".parse()?, subnet)]),
        peers: BTreeSet::new(),
        ingress: Some(ingress.clone()),
    };
    Ok(Topology::new([(NETWORK.to_owned(), Arc::clone(networks), spec)], BTreeMap::new())?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn ports_narrow_and_close_across_a_cut_at_any_write_and_those_of_others_stay() -> Result<(), Box<dyn Error>> {
    online(Moto::ec2(cloud()?), async |internet| {
        let account = connected(&internet.address).await;
        let (client, networks) = (aws_sdk_ec2::Client::new(account.config()), Arc::new(account) as Arc<dyn Networks>);
        let (owner, by_hand) = (Uuid::from_u128(4), rule(5432, "198.51.100.0/24")?);
        let within = BTreeSet::from([rule(22, "203.0.113.7/32")?]);
        let wide = topology(&networks, owner, &BTreeSet::from([rule(22, "203.0.113.0/24")?, rule(443, "0.0.0.0/0")?]))?;
        let (narrow, nothing) = (topology(&networks, owner, &within)?, Topology::new([], BTreeMap::new())?);
        let opened = async || {
            let network = wide.reconcile(None, SETTLES).await?.remove(&ResourceKey { part: Part::Network, network: NETWORK.to_owned() }).ok_or("the network is missing")?;
            let groups = client.describe_security_groups().send().await?;
            let group = groups.security_groups().iter().find(|group| group.vpc_id() == Some(&network.identity.id)).and_then(|group| group.group_id());
            let permission = IpPermission::builder().ip_protocol("tcp").from_port(5432).to_port(5432).ip_ranges(IpRange::builder().cidr_ip(by_hand.source.to_string()).build()).build();
            Ok(client.authorize_security_group_ingress().set_group_id(group.map(str::to_owned)).ip_permissions(permission).send().await.map(drop)?)
        };
        let admitted = async |(): &()| {
            let observed = narrow.observe(narrow.keys()).await?;
            let firewall = observed.values().find_map(|found| found.observed.try_as_firewall_ref()).ok_or("the network has no firewall")?;
            assert_eq!((&firewall.ingress, &firewall.unmanaged), (&within, &BTreeSet::from([by_hand])), "ports nobody states any more close, and another owner's stay");
            Ok(())
        };
        converges(internet, opened, async |()| Ok(narrow.reconcile(Some(&wide), SETTLES).await.map(drop)?), admitted).await?;
        nothing.reconcile(Some(&narrow), SETTLES).await?;
        assert_eq!(narrow.observe(narrow.keys()).await?, Observed::default(), "the network leaves with its subnet, firewall and gateway");
        Ok(())
    })
}

#[test]
fn a_network_cut_at_any_write_is_finished_by_the_next_run() -> Result<(), Box<dyn Error>> {
    online(Moto::ec2(cloud()?), async |internet| {
        let networks = Arc::new(connected(&internet.address).await) as Arc<dyn Networks>;
        let wanted = topology(&networks, Uuid::from_u128(4), &BTreeSet::from([rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?]))?;
        let left = async |(): &()| {
            let observed = wanted.observe(wanted.keys()).await?;
            let owned = networks.discover().try_filter(|found| ready(found.owner.is_some())).try_collect::<Vec<_>>().await?;
            Ok((wanted.changes(NETWORK, &observed)?, owned.len()))
        };
        converges(internet, async || Ok(()), async |()| Ok(wanted.reconcile(None, SETTLES).await.map(drop)?), left).await
    })
}
