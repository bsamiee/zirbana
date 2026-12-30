use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use aws_sdk_ec2::Client;
use ipnet::IpNet;
use uuid::Uuid;
use zirbana_accounts::Identity;
use zirbana_accounts_tests::{Moto, Outcome, converges, online};
use zirbana_docker_tests::Service;
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{Machine, NextHop};
use zirbana_virtual_networks::topology::{NetworkSpec, Part, ResourceKey, Source, SubnetSpec, Topology};

use super::{RECONCILE_TIMEOUT, ec2::account_at};

// --- [FIXTURES] ------------------------------------------------------------------------

const ROUTER: &str = "router";

fn key(part: Part) -> ResourceKey { ResourceKey { part, network: "shop".to_owned() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_subnet_routes_through_a_machine_until_the_route_is_withdrawn() -> Outcome {
    online(Moto::ec2(Service::moto()?.url()), async |internet| {
        let account = account_at(&internet.address).await;
        let (client, networks) = (Client::new(account.config()), Arc::new(account) as Arc<dyn Networks>);
        let (used, office) = ("10.20.1.0/24".parse::<IpNet>()?, "192.168.0.0/16".parse::<IpNet>()?);
        let edge = "10.20.2.0/24".parse::<IpNet>()?;
        let owner = Uuid::from_u128(4);
        let declared = |routes: BTreeMap<IpNet, Option<String>>, router: Option<&Machine>| {
            let subnet = |routes, machines| SubnetSpec { location: Some("us-west-2a".to_owned()), routes, machines, ..SubnetSpec::default() };
            let spec = NetworkSpec {
                owner,
                source: Source::Create,
                prefixes: BTreeSet::from(["10.20.0.0/16".parse()?]),
                ipv6: false,
                subnets: BTreeMap::from([(used, subnet(routes, BTreeSet::new())), (edge, subnet(BTreeMap::new(), BTreeSet::from([ROUTER.to_owned()])))]),
                peers: BTreeSet::new(),
                ingress: None,
            };
            Outcome::Ok(Topology::new([("shop".to_owned(), Arc::clone(&networks), spec)], router.map(|machine| (ROUTER.to_owned(), machine.clone())).into_iter().collect())?)
        };
        let bare = |router: Option<&Machine>| declared(BTreeMap::new(), router);
        let routed = |router: &Machine| declared(BTreeMap::from([(office, Some(ROUTER.to_owned()))]), Some(router));
        let launched = async || {
            let observed = bare(None)?.reconcile(None, RECONCILE_TIMEOUT).await?;
            let subnet = observed.get(&key(Part::Subnet(edge))).ok_or("the network has no subnet")?;
            let images = client.describe_images().send().await?;
            let image = images.images().first().and_then(|image| image.image_id()).ok_or("the cloud has no image")?;
            let launch = client.run_instances().image_id(image).instance_type("t3.micro".into()).subnet_id(&subnet.identity.id).min_count(1).max_count(1).send().await?;
            let id = launch.instances().first().and_then(|instance| instance.instance_id()).ok_or("no machine started")?.to_owned();
            Ok(Machine { identity: Identity { id: id.clone(), immutable: id }, owner: Some(Uuid::from_u128(9)), zone: Some("us-west-2a".to_owned()) })
        };
        let world = async |router: &Machine| {
            let topology = routed(router)?;
            let observed = topology.observe(topology.keys()).await?;
            let forwarding = observed.get(&key(Part::IpForwarding(ROUTER.to_owned()))).ok_or("the machine has no interface in its subnet")?;
            let table = observed.get(&key(Part::RouteTable(used))).and_then(|found| found.observed.try_as_route_table_ref());
            let hop = table.and_then(|table| table.at(office)).and_then(|route| route.next_hop.clone());
            let is_through_it = hop.map(|hop| hop == NextHop::Interface(forwarding.identity.id.clone()));
            Outcome::Ok((forwarding.observed.try_as_ip_forwarding_ref().map(|forwarding| (forwarding.enabled, forwarding.marked)), is_through_it))
        };
        let leads_there = async |router: &Machine| {
            let world = world(router).await?;
            assert_eq!(world, (Some((true, true)), Some(true)), "the office is reached through the machine, which forwards");
            Ok(world)
        };
        converges(internet, launched, async |router| Ok(routed(router)?.reconcile(Some(&bare(None)?), RECONCILE_TIMEOUT).await.map(drop)?), leads_there).await?;
        let opened = async || {
            let router = launched().await?;
            routed(&router)?.reconcile(None, RECONCILE_TIMEOUT).await?;
            Ok(router)
        };
        let leads_nowhere = async |router: &Machine| {
            let world = world(router).await?;
            assert_eq!(world, (Some((false, false)), None), "the route leaves, and the machine checks its traffic again without a mark");
            Ok(world)
        };
        converges(internet, opened, async |router| Ok(bare(Some(router))?.reconcile(Some(&routed(router)?), RECONCILE_TIMEOUT).await.map(drop)?), leads_nowhere).await
    })
}
