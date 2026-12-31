use std::collections::BTreeMap;
use std::sync::Arc;

use aws_sdk_ec2::Client;
use ipnet::IpNet;
use itertools::Itertools;
use zirbana_accounts::Identity;
use zirbana_accounts_tests::{Outcome, converges};
use zirbana_virtual_networks::resources::{Machine, NextHop};
use zirbana_virtual_networks::topology::{NetworkSpec, Part, Topology};

use super::{WITHIN, ZONE, in_zone, moto, on_aws};
use crate::fixtures::{MACHINE_OWNER, key, routed, spec, topology, with_subnet};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn launched(client: &Client, subnet: &str) -> Outcome<String> {
    let images = client.describe_images().send().await?;
    let image = images.images().first().and_then(|image| image.image_id()).ok_or("the cloud has no image")?;
    let launch = client.run_instances().image_id(image).instance_type("t3.micro".into()).subnet_id(subnet).min_count(1).max_count(1).send().await?;
    Ok(launch.instances().first().and_then(|instance| instance.instance_id()).ok_or("no machine started")?.to_owned())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_subnet_names_the_machines_and_the_interfaces_of_others_in_it() -> Outcome {
    on_aws(moto()?, async |_, client, networks| {
        let ranges = ["10.40.1.0/24", "10.40.2.0/24"];
        let shop = ranges.iter().try_fold(spec("10.40.0.0/16", &[])?, |shop, range| with_subnet(&shop, range, in_zone(ZONE)))?;
        let observed = topology(networks, [("shop", shop)])?.reconcile(None, WITHIN).await?;
        let made = |part| observed.get(&key(part)).map(|found| found.identity.id.as_str()).ok_or("a part of the network is missing");
        let [used, free] = ranges.map(|range| range.parse().map(Part::Subnet));
        let (network, used, free) = (made(Part::Network)?, made(used?)?, made(free?)?);

        let machine = launched(client, used).await?;
        let share = client.create_network_interface().subnet_id(used).description("a share of files").send().await?;
        let interface = share.network_interface().and_then(|interface| interface.network_interface_id()).ok_or("no interface was made")?;

        let inside = networks.occupants(network, used).await?.into_iter().map(|found| found.to_string()).sorted().collect_vec();
        assert_eq!(inside, [format!("{interface} (a share of files)"), format!("machine {machine}")]);
        assert_eq!(networks.occupants(network, free).await?, [], "the subnet beside it");
        Ok(())
    })
}

#[test]
fn a_subnet_routes_through_a_machine_until_the_route_is_withdrawn() -> Outcome {
    on_aws(moto()?, async |internet, client, networks| {
        let [edge, used] = [Part::Subnet("10.20.1.0/24".parse()?), Part::RouteTable("10.20.2.0/24".parse()?)].map(key);
        let (shop, office) = (spec("10.20.0.0/16", &["10.20.1.0/24", "10.20.2.0/24"])?, "192.168.0.0/16".parse::<IpNet>()?);
        let led = routed(&shop)?;
        let declared = |shop: &NetworkSpec, router: &Machine| Topology::new([("shop".to_owned(), Arc::clone(networks), shop.clone())], BTreeMap::from([("router".to_owned(), router.clone())]));
        let started = async || {
            let subnet = topology(networks, [("shop", shop.clone())])?.reconcile(None, WITHIN).await?.remove(&edge).ok_or("the network has no subnet")?.identity.id;
            let id = launched(client, &subnet).await?;
            Ok(Machine { identity: Identity { id: id.clone(), immutable: id }, owner: Some(MACHINE_OWNER), zone: None })
        };
        let forwards = async |router: &Machine, is_routed: bool| {
            let topology = declared(&led, router)?;
            let observed = topology.observe(topology.keys()).await?;
            let forwarding = observed.get(&key(Part::IpForwarding("router".to_owned()))).ok_or("the machine has no interface in its subnet")?;
            let hop = observed.get(&used).and_then(|found| found.observed.try_as_route_table_ref()?.at(office)?.next_hop.clone());
            let held = forwarding.observed.try_as_ip_forwarding_ref().map(|forwarding| (forwarding.enabled, forwarding.marked));
            let through = is_routed.then(|| NextHop::Interface(forwarding.identity.id.clone()));
            assert_eq!((held, hop), (Some((is_routed, is_routed)), through), "the machine forwards with our mark while a route leads through it, and no longer");
            Ok(())
        };
        let opening = async |router: &Machine| Ok(declared(&led, router)?.reconcile(Some(&declared(&shop, router)?), WITHIN).await.map(drop)?);
        converges(internet, started, opening, async |router| forwards(router, true).await).await?;
        let opened = async || {
            let router = started().await?;
            declared(&led, &router)?.reconcile(None, WITHIN).await?;
            Ok(router)
        };
        let closing = async |router: &Machine| Ok(declared(&shop, router)?.reconcile(Some(&declared(&led, router)?), WITHIN).await.map(drop)?);
        converges(internet, opened, closing, async |router| forwards(router, false).await).await
    })
}
