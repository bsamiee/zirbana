use core::error::Error;
use std::collections::BTreeSet;

use aws_sdk_ec2::types::{IpPermission, IpRange};
use uuid::Uuid;
use zirbana_virtual_networks::internet_access::{IngressRule, Protocol};
use zirbana_virtual_networks::networks::{Lookup, NetworkSpec, Networks, SubnetSpec, aws};

use crate::cloud::{Cloud, ready};

// --- [FIXTURES] ------------------------------------------------------------------------

const OWNER: &str = "shop";

fn rule(port: u16, source: &str) -> Result<IngressRule, ipnet::AddrParseError> { Ok(IngressRule { protocol: Protocol::Tcp, port, source: source.parse()? }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_created_network_admits_the_stated_rules_and_keeps_those_of_another_owner() -> Result<(), Box<dyn Error>> {
    let (_cloud, config) = Cloud::start().await?;
    let client = aws_sdk_ec2::Client::new(&config);
    let networks = Networks::from(aws::Networks::new(config));
    let spec = NetworkSpec { prefixes: vec!["10.20.0.0/16".parse()?], subnets: vec!["10.20.1.0/24".parse()?] };
    let network = ready(networks.create(&spec, OWNER, Uuid::new_v4()).await?)?;
    let subnet_spec = SubnetSpec { parent: &network, prefix: "10.20.1.0/24".parse()?, location: Some("us-west-2a") };
    let subnet = ready(networks.create_subnet(&subnet_spec, "shop-1", Uuid::new_v4()).await?)?;
    let access = async || networks.internet_access(Some(&network), &spec, OWNER).await.map(Option::unwrap_or_default);
    let open = async |ingress: &BTreeSet<IngressRule>| networks.enable_internet_access(&network, &spec, ingress, OWNER, Uuid::new_v4()).await;

    let first = BTreeSet::from([rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?]);
    assert!(!access().await?.matches(&first), "a new network refuses the internet");
    open(&first).await?;
    assert!(access().await?.matches(&first), "every stated rule is admitted");

    let by_hand = rule(5432, "198.51.100.0/24")?;
    let groups = client.describe_security_groups().send().await?;
    let group = groups.security_groups().iter().find(|group| group.vpc_id() == Some(&network.id)).and_then(|group| group.group_id());
    let permission = IpPermission::builder().ip_protocol("tcp").from_port(5432).to_port(5432).ip_ranges(IpRange::builder().cidr_ip(by_hand.source.to_string()).build()).build();
    client.authorize_security_group_ingress().set_group_id(group.map(str::to_owned)).ip_permissions(permission).send().await?;
    let moved = BTreeSet::from([rule(22, "203.0.113.9/32")?]);
    open(&moved).await?;
    let changed = access().await?;
    assert_eq!((&changed.ingress, &changed.unmanaged), (&moved, &BTreeSet::from([by_hand])), "rules without a reason close, and another owner's stay");

    networks.delete_subnet(&subnet_spec, &subnet, "shop-1", Uuid::new_v4()).await?;
    networks.delete(&network, OWNER, Uuid::new_v4()).await?;
    assert_eq!(networks.read(Lookup::Owner(OWNER)).await?, None, "the network leaves with its gateway");
    Ok(())
}
