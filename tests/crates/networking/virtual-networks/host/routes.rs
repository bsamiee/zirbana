use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ipnet::IpNet;
use uuid::Uuid;
use zirbana_accounts::Identity;
use zirbana_accounts_tests::{Outcome, converges};
use zirbana_virtual_networks::resources::{Machine, NextHop};
use zirbana_virtual_networks::topology::{Part, SubnetSpec, Topology};

use super::{WITHIN, ZONE, in_zone, moto, on_aws};
use crate::fixtures::{key, spec, with_subnet};

// --- [FIXTURES] ------------------------------------------------------------------------

const ROUTER: &str = "router";

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_subnet_routes_through_a_machine_until_the_route_is_withdrawn() -> Outcome {
    on_aws(moto()?, async |internet, client, networks| {
        let [used, edge] = ["10.20.1.0/24", "10.20.2.0/24"];
        let office = "192.168.0.0/16".parse::<IpNet>()?;
        let shop = with_subnet(&spec("10.20.0.0/16", &[])?, edge, SubnetSpec { machines: BTreeSet::from([ROUTER.to_owned()]), ..in_zone(ZONE) })?;
        let declared = |routes, router: Option<&Machine>| {
            let shop = with_subnet(&shop, used, SubnetSpec { routes, ..in_zone(ZONE) })?;
            let machines = router.map(|machine| (ROUTER.to_owned(), machine.clone())).into_iter().collect();
            Outcome::Ok(Topology::new([("shop".to_owned(), Arc::clone(networks), shop)], machines)?)
        };
        let bare = |router: Option<&Machine>| declared(BTreeMap::new(), router);
        let routed = |router: &Machine| declared(BTreeMap::from([(office, Some(ROUTER.to_owned()))]), Some(router));
        let launched = async || {
            let subnet = bare(None)?.reconcile(None, WITHIN).await?.remove(&key(Part::Subnet(edge.parse()?))).ok_or("the network has no subnet")?.identity.id;
            let images = client.describe_images().send().await?;
            let image = images.images().first().and_then(|image| image.image_id()).ok_or("the cloud has no image")?;
            let launch = client.run_instances().image_id(image).instance_type("t3.micro".into()).subnet_id(subnet).min_count(1).max_count(1).send().await?;
            let id = launch.instances().first().and_then(|instance| instance.instance_id()).ok_or("no machine started")?.to_owned();
            Ok(Machine { identity: Identity { id: id.clone(), immutable: id }, owner: Some(Uuid::from_u128(9)), zone: Some(ZONE.to_owned()) })
        };
        let world = async |router: &Machine| {
            let topology = routed(router)?;
            let observed = topology.observe(topology.keys()).await?;
            let forwarding = observed.get(&key(Part::IpForwarding(ROUTER.to_owned()))).ok_or("the machine has no interface in its subnet")?;
            let table = observed.get(&key(Part::RouteTable(used.parse()?))).and_then(|found| found.observed.try_as_route_table_ref());
            let hop = table.and_then(|table| table.at(office)).and_then(|route| route.next_hop.clone());
            let is_through_it = hop.map(|hop| hop == NextHop::Interface(forwarding.identity.id.clone()));
            Outcome::Ok((forwarding.observed.try_as_ip_forwarding_ref().map(|forwarding| (forwarding.enabled, forwarding.marked)), is_through_it))
        };
        let leads_there = async |router: &Machine| {
            assert_eq!(world(router).await?, (Some((true, true)), Some(true)), "the office is reached through the machine, which forwards");
            Ok(())
        };
        converges(internet, launched, async |router| Ok(routed(router)?.reconcile(Some(&bare(None)?), WITHIN).await.map(drop)?), leads_there).await?;
        let opened = async || {
            let router = launched().await?;
            routed(&router)?.reconcile(None, WITHIN).await?;
            Ok(router)
        };
        let leads_nowhere = async |router: &Machine| {
            assert_eq!(world(router).await?, (Some((false, false)), None), "the route leaves, and the machine checks its traffic again without a mark");
            Ok(())
        };
        converges(internet, opened, async |router| Ok(bare(Some(router))?.reconcile(Some(&routed(router)?), WITHIN).await.map(drop)?), leads_nowhere).await
    })
}
