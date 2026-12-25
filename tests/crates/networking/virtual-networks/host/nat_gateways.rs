use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::DomainType;
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts_tests::{Moto, Outcome, converges, keeps_the_contract, online};
use zirbana_docker_tests::cloud;
use zirbana_virtual_networks::resources::{IngressRule, NextHop, Protocol, TimeoutSeconds, Translation};
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Observed, Source, SubnetSpec};
use zirbana_virtual_networks::{Networks, Topology};

use crate::cloud::connected;

// --- [FIXTURES] ------------------------------------------------------------------------

const SETTLES: Duration = Duration::from_secs(30);

async fn reserved(client: &Client) -> Outcome<(String, Ipv4Addr)> {
    let address = client.allocate_address().domain(DomainType::Vpc).send().await?;
    Ok((address.allocation_id.ok_or("the address has no ID")?, address.public_ip.ok_or("the address is missing")?.parse()?))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_nat_gateway_keeps_the_contract_and_leaves_with_the_elastic_ip_reserved_for_it_alone() -> Outcome {
    online(Moto::ec2(cloud()?), async |internet| {
        let account = connected(&internet.address).await;
        let (client, gateways) = (Client::new(account.config()), account.nat_gateways().ok_or("the provider has no NAT gateways")?);
        let beside_another = async || {
            let network = client.create_vpc().cidr_block("10.20.0.0/16").send().await?.vpc.and_then(|vpc| vpc.vpc_id).ok_or("the network has no ID")?;
            let subnet = client.create_subnet().vpc_id(&network).cidr_block("10.20.0.0/24").send().await?.subnet.and_then(|subnet| subnet.subnet_id).ok_or("the subnet has no ID")?;
            let ((other, _), (_, stated)) = (reserved(&client).await?, reserved(&client).await?);
            client.create_nat_gateway().subnet_id(&subnet).allocation_id(other).send().await?;
            Outcome::Ok((network, subnet, BTreeSet::from([stated])))
        };
        for is_stated in [false, true] {
            keeps_the_contract(internet, gateways, &beside_another, |(network, subnet, stated)| Translation {
                network,
                subnet,
                size: None,
                addresses: if is_stated { stated } else { const { &BTreeSet::new() } },
                timeouts: TimeoutSeconds::default(),
            })
            .await?;
            assert_eq!(client.describe_addresses().send().await?.addresses().len(), 2, "addresses of others stay, with a stated one: {is_stated}");
        }
        Ok(())
    })
}

#[test]
fn private_subnets_reach_out_through_their_uplink_and_take_ipv6_ranges_across_a_cut_at_any_write() -> Outcome {
    online(Moto::ec2(cloud()?), async |internet| {
        let account = connected(&internet.address).await;
        let (client, networks) = (Client::new(account.config()), Arc::new(account) as Arc<dyn Networks>);
        let (uplink, private) = ("10.20.0.0/24".parse::<IpNet>()?, "10.20.1.0/24".parse::<IpNet>()?);
        let subnet = |nat| SubnetSpec { location: Some("us-west-2a".to_owned()), ipv6: true, nat, ..SubnetSpec::default() };
        let spec = NetworkSpec {
            owner: Uuid::from_u128(4),
            source: Source::Create,
            prefixes: BTreeSet::from(["10.20.0.0/16".parse()?]),
            ipv6: true,
            subnets: BTreeMap::from([(uplink, subnet(None)), (private, subnet(Some(NatSpec { uplink: Some(uplink), ..NatSpec::default() })))]),
            peers: BTreeSet::new(),
            ingress: Some(BTreeSet::from([IngressRule { protocol: Protocol::Tcp(443.into()), source: "::/0".parse()? }])),
        };
        let declared = Topology::new([("shop".to_owned(), Arc::clone(&networks), spec)], BTreeMap::new())?;
        let left = async |(): &()| {
            let observed = declared.observe(declared.keys()).await?;
            let subnets = observed.values().filter_map(|found| found.observed.try_as_subnet_ref()).map(|subnet| {
                let numbers = subnet.prefixes.iter().filter_map(|range| if let IpNet::V6(range) = range { Some((range.addr().segments()[3] % 256, range.prefix_len())) } else { None });
                numbers.collect_vec()
            });
            let gateway = observed.iter().find(|(_, found)| found.observed.try_as_nat_gateway_ref().is_some()).map(|(_, found)| NextHop::NatGateway(found.identity.id.clone()));
            let tables = observed.values().filter_map(|found| found.observed.try_as_route_table_ref()).flat_map(|table| &table.routes);
            let routes = tables.map(|route| (route.destination, route.next_hop.is_some() && route.next_hop == gateway)).collect_vec();
            let world = (declared.changes("shop", &observed)?, subnets.collect_vec(), routes, client.describe_addresses().send().await?.addresses().len());
            assert_eq!(world, (Vec::new(), vec![vec![(0, 64)], vec![(1, 64)]], vec![("0.0.0.0/0".parse()?, true)], 1));
            Ok(world)
        };
        converges(internet, async || Ok(()), async |()| Ok(declared.reconcile(None, SETTLES).await.map(drop)?), left).await?;
        let built = async || Ok(declared.reconcile(None, SETTLES).await.map(drop)?);
        let nothing = Topology::new([], BTreeMap::new())?;
        let gone = async |(): &()| {
            let left = (declared.observe(declared.keys()).await?, client.describe_addresses().send().await?.addresses().len());
            assert_eq!(left, (Observed::default(), 0), "the gateway leaves with its Elastic IP");
            Ok(left)
        };
        converges(internet, built, async |()| Ok(nothing.reconcile(Some(&declared), SETTLES).await.map(drop)?), gone).await
    })
}
