use itertools::Itertools;
use rstest::rstest;
use serde_json::json;
use zirbana_accounts::{Observation, ProviderError};
use zirbana_accounts_tests::{Internet, Objects, Outcome};
use zirbana_virtual_networks::resources::{Occupant, Resource};
use zirbana_virtual_networks::topology::{Part, ResourceKey};

use super::fixtures::{AZURE, Account, DIGITALOCEAN, GOOGLE, WITHIN};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn part(found: &Observation<Resource>) -> Option<Occupant> {
    let id = found.identity.id.clone();
    match &found.observed {
        Resource::Subnet(subnet) if !subnet.default => Some(Occupant::Subnet(id)),
        Resource::NatGateway(_) => Some(Occupant::NatGateway(id)),
        Resource::Peering(_) => Some(Occupant::Peering(id)),
        Resource::Network(_) | Resource::Subnet(_) | Resource::Firewall(_) | Resource::IpForwarding(_) | Resource::RouteTable(_) => None,
    }
}

fn named(occupants: &[Occupant]) -> Vec<String> {
    let last = |occupant: &Occupant| occupant.to_string().split(' ').map(|word| word.rsplit('/').next().unwrap_or(word)).join(" ");
    occupants.iter().map(last).sorted().collect()
}

async fn tells_all(internet: &Internet, want: &[String], read: impl AsyncFn() -> Result<Vec<Occupant>, ProviderError>) -> Outcome {
    assert_eq!(named(&read().await?), want, "who is inside");
    let reading = internet.sweep(async |line| {
        let partial = line.during(read()).await.map(|occupants| named(&occupants)).ok().filter(|told| told != want);
        assert_eq!(partial, None, "{line}, and the answer leaves out some of {want:?}");
        Ok(())
    });
    reading.await
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn occupy_azure(objects: &mut Objects, _: &str, [near, _]: [&str; 2]) {
    let id = |path: &str| format!("/subscriptions/prod/resourceGroups/shop/providers/{path}");
    let used = [
        "Microsoft.Network/networkInterfaces/web/ipConfigurations/primary",
        "Microsoft.Network/networkInterfaces/spare/ipConfigurations/primary",
        "Microsoft.Network/loadBalancers/front/frontendIPConfigurations/public",
        "Microsoft.Network/virtualNetworkGateways/office/ipConfigurations/gateway",
        "Microsoft.Compute/virtualMachineScaleSets/workers/virtualMachines/0/networkInterfaces/card/ipConfigurations/member",
    ];
    objects.edit(near, &json!({ "properties": { "ipConfigurations": used.map(|path| json!({ "id": id(path) })) } }));
    for (path, properties) in [
        ("Microsoft.Network/networkInterfaces/web", json!({ "virtualMachine": { "id": id("Microsoft.Compute/virtualMachines/web") } })),
        ("Microsoft.Network/networkInterfaces/spare", json!({})),
        ("Microsoft.Compute/virtualMachines/web", json!({ "vmId": "5f0c" })),
    ] {
        objects.stock(&id(path), &json!({ "location": "westus", "properties": properties }));
    }
}

fn occupy_digitalocean(objects: &mut Objects, network: &str, [near, _]: [&str; 2]) {
    for member in ["nat_gateway:exit", "droplet:7", "loadbalancer:7"] {
        objects.stock(&format!("vpcs/{network}/subnets/{near}/members/{member}"), &json!({ "urn": format!("do:{member}") }));
    }
}

fn occupy_google(objects: &mut Objects, _: &str, [near, far]: [&str; 2]) {
    for (place, subnet) in [("europe-west1-b/instances/web", near), ("europe-west1-c/instances/worker", near), ("europe-west1-b/instances/stock", far)] {
        let interface = json!({ "subnetwork": format!("https://www.googleapis.com/compute/v1/{subnet}") });
        objects.stock(&format!("compute/v1/projects/prod/zones/{place}"), &json!({ "id": "7002", "networkInterfaces": [interface] }));
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::azure(AZURE, occupy_azure, &["gateway", "machine web", "member", "public", "spare"], &[])]
#[case::digitalocean(DIGITALOCEAN, occupy_digitalocean, &["NAT gateway exit", "do:loadbalancer:7", "machine 7"], &["do:loadbalancer:7", "machine 7"])]
#[case::google(GOOGLE, occupy_google, &["machine web", "machine worker"], &[])]
fn a_network_and_a_subnet_name_all_that_is_inside(
    #[case] account: Account,
    #[case] occupy: fn(&mut Objects, &str, [&str; 2]),
    #[case] occupants: &[&str],
    #[case] in_the_default_subnet: &[&str],
) -> Outcome {
    account.opened(async |world| {
        let observed = world.declare("shop", Some(world.shop()?))?.reconcile(None, WITHIN).await?;
        let id = |network: &str, part: Part| observed.get(&ResourceKey { part, network: network.to_owned() }).map(|found| found.identity.id.as_str()).ok_or("a part is missing");
        let (shop, near) = (id("shop", Part::Network)?, id("shop", Part::Subnet("10.20.1.0/24".parse()?))?);
        let (warehouse, far) = (id("warehouse", Part::Network)?, id("warehouse", Part::Subnet("10.30.1.0/24".parse()?))?);
        world.shelf.change(|objects| occupy(objects, shop, [near, far]));
        let stated = |occupants: &[&str]| occupants.iter().map(|occupant| (*occupant).to_owned()).collect_vec();
        tells_all(world.internet, &stated(occupants), async || world.networks.occupants(shop, near).await).await?;
        for (name, network, others) in [("shop", shop, in_the_default_subnet), ("warehouse", warehouse, Default::default())] {
            let parts = observed.iter().filter(|(key, _)| key.network == name).filter_map(|(_, found)| part(found)).collect_vec();
            let want = named(&parts).into_iter().chain(stated(others)).sorted().collect_vec();
            tells_all(world.internet, &want, async || world.networks.contents(network).await).await?;
        }
        Ok(())
    })
}
