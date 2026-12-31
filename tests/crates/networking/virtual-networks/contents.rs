use std::collections::BTreeSet;
use std::sync::Arc;

use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::google::compute_engine;
use zirbana_accounts::{Identity, Location, Lookup, ProviderError, Supplier};
use zirbana_accounts_tests::{Internet, Objects, Outcome, Shelf, accounts, bought, online, swept};
use zirbana_faults::Failpoint;
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{IpForwarding, IpForwardingRequest, Machine, Network, Occupant};
use zirbana_virtual_networks::topology::{NetworkSpec, Observed, Source, Topology};

use super::fixtures::{WITHIN, azure, digitalocean, google, spec, topology};

// --- [FIXTURES] ------------------------------------------------------------------------

fn with(native: &Value, fields: &Value) -> Value { [native, fields].into_iter().filter_map(Value::as_object).flatten().map(|(name, value)| (name.clone(), value.clone())).collect() }

fn stock(objects: &mut Objects, root: &str, path: &str, native: &Value) {
    let mut place = path.rsplit('/');
    let (name, kind) = (place.next(), place.next().unwrap_or_default());
    objects.stock(kind, &format!("{root}{path}"), &with(native, &json!({ "name": name })));
}

fn occupy_digitalocean(objects: &mut Objects) {
    let mut stock = |path: &str, native: Value| stock(objects, "", path, &with(&native, &json!({ "id": path.rsplit('/').next(), "region": "fra1" })));
    for network in ["shop", "depot"] {
        stock(&format!("vpcs/{network}"), json!({}));
        stock(&format!("vpcs/{network}/subnets/{network}-default"), json!({ "default": true }));
        stock(&format!("vpcs/{network}/subnets/{network}-apps"), json!({ "default": false }));
    }
    for [near, far] in [["shop", "depot"], ["yard", "shop"], ["depot", "yard"]] {
        stock(&format!("vpc_peerings/{near}-{far}"), json!({ "vpc_ids": [near, far] }));
    }
    for (name, served) in [("shared-gateway", ["yard", "shop"]), ("other-gateway", ["yard", "depot"])] {
        let vpcs = served.map(|network| json!({ "vpc_uuid": network, "subnet_uuid": format!("{network}-default"), "default_gateway": false }));
        stock(&format!("vpc_nat_gateways/{name}"), json!({ "vpcs": vpcs }));
    }
    for (subnet, member) in [
        ("shop/subnets/shop-apps", "nat_gateway:shared-gateway"),
        ("shop/subnets/shop-apps", "droplet:7"),
        ("shop/subnets/shop-apps", "loadbalancer:7"),
        ("shop/subnets/shop-default", "nat_gateway:shared-gateway"),
        ("shop/subnets/shop-default", "droplet:5"),
        ("depot/subnets/depot-default", "droplet:9"),
    ] {
        stock(&format!("vpcs/{subnet}/members/{member}"), json!({ "urn": format!("do:{member}") }));
    }
}

fn occupy_azure(objects: &mut Objects) {
    let id = |path: &str| format!("/subscriptions/prod/resourceGroups/shop/providers/{path}");
    let mut stock = |path: &str, properties: Value| {
        let native = json!({ "id": id(path), "location": "westus", "etag": "1", "properties": properties });
        stock(objects, "", &id(path).trim_start_matches('/').to_ascii_lowercase(), &native);
    };
    for [network, remote] in [["shop", "depot"], ["depot", "shop"]] {
        let place = |name: &str| format!("Microsoft.Network/virtualNetworks/{name}");
        stock(&place(network), json!({ "resourceGuid": network }));
        stock(&format!("{}/virtualNetworkPeerings/{network}-{remote}", place(network)), json!({ "remoteVirtualNetwork": { "id": id(&place(remote)) } }));
    }
    let used = [
        "Microsoft.Network/networkInterfaces/web/ipConfigurations/primary",
        "Microsoft.Network/networkInterfaces/spare/ipConfigurations/primary",
        "Microsoft.Network/loadBalancers/front/frontendIPConfigurations/public",
        "Microsoft.Network/virtualNetworkGateways/office/ipConfigurations/gateway",
        "Microsoft.Compute/virtualMachineScaleSets/workers/virtualMachines/0/networkInterfaces/card/ipConfigurations/member",
    ];
    let used = used.map(|path| json!({ "id": id(path) }));
    let gateway = json!({ "id": id("Microsoft.Network/natGateways/exit") });
    stock("Microsoft.Network/virtualNetworks/shop/subnets/shop-apps", json!({ "addressPrefix": "10.20.1.0/24", "ipConfigurations": used, "natGateway": gateway }));
    stock("Microsoft.Network/virtualNetworks/depot/subnets/depot-apps", json!({ "addressPrefix": "10.20.1.0/24" }));
    stock("Microsoft.Network/natGateways/exit", json!({}));
    stock("Microsoft.Network/networkInterfaces/web", json!({ "virtualMachine": { "id": id("Microsoft.Compute/virtualMachines/web") } }));
    stock("Microsoft.Network/networkInterfaces/spare", json!({}));
    stock("Microsoft.Compute/virtualMachines/web", json!({ "vmId": "5f0c" }));
}

fn occupy_google(objects: &mut Objects) {
    let link = |path: &str| format!("https://www.googleapis.com/compute/v1/projects/prod/{path}");
    let mut ids = 7_000..;
    let mut stock = |path: &str, native: Value| stock(objects, "compute/v1/projects/prod/", path, &with(&native, &json!({ "id": ids.next().map(|id| id.to_string()) })));
    for [network, remote] in [["shop", "depot"], ["depot", "shop"]] {
        let peering = json!({ "name": format!("{network}-{remote}"), "network": link(&format!("global/networks/{remote}")) });
        stock(&format!("global/networks/{network}"), json!({ "peerings": [peering] }));
    }
    for (region, name, network) in [("europe-west1", "shop-apps", "shop"), ("us-central1", "shop-far", "shop"), ("europe-west1", "depot-apps", "depot")] {
        stock(&format!("regions/{region}/subnetworks/{name}"), json!({ "network": link(&format!("global/networks/{network}")), "ipCidrRange": "10.20.1.0/24" }));
    }
    for (path, subnet) in [("europe-west1-b/instances/web", "shop-apps"), ("europe-west1-c/instances/worker", "shop-apps"), ("europe-west1-b/instances/stock", "depot-apps")] {
        stock(&format!("zones/{path}"), json!({ "networkInterfaces": [{ "subnetwork": link(&format!("regions/europe-west1/subnetworks/{subnet}")) }] }));
    }
    for (name, network, served) in [("shop-nat", "shop", Some("shop-apps")), ("depot-nat", "depot", Some("depot-apps")), ("vpn", "shop", None)] {
        let served = served.map(|subnet| json!({ "name": name, "subnetworks": [{ "name": link(&format!("regions/europe-west1/subnetworks/{subnet}")) }] }));
        stock(&format!("regions/europe-west1/routers/{name}"), json!({ "network": link(&format!("global/networks/{network}")), "nats": served.as_slice() }));
    }
    let gateway = link("global/gateways/default-internet-gateway");
    stock("global/routes/default-route", json!({ "network": link("global/networks/shop"), "destRange": "0.0.0.0/0", "nextHopGateway": gateway }));
}

fn named(occupants: &[Occupant]) -> Vec<String> {
    let last = |occupant: &Occupant| occupant.to_string().split(' ').map(|word| word.rsplit('/').next().unwrap_or(word)).join(" ");
    occupants.iter().map(last).sorted().collect()
}

async fn tells_all(internet: &Internet, want: &[&str], read: impl AsyncFn() -> Result<Vec<Occupant>, ProviderError>) -> Outcome {
    assert_eq!(named(&read().await?), want, "who is in the subnets");
    for &(fault, loss) in internet.misreads() {
        let failed = async |line: &Arc<Failpoint>| {
            let partial = internet.losing(line, loss, read()).await.map(|occupants| named(&occupants)).ok().filter(|told| told != want);
            assert_eq!(partial, None, "{line} {loss}, and the answer leaves out some of {want:?}");
            Ok(())
        };
        swept(fault, failed).await?;
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTENTS]

#[rstest]
#[case::azure(
    Shelf::azure(occupy_azure),
    azure,
    &["NAT gateway exit", "peering shop-depot", "subnet shop-apps"],
    &[("shop-apps", &["gateway", "machine web", "member", "public", "spare"][..])]
)]
#[case::digitalocean(
    Shelf::digitalocean(occupy_digitalocean),
    digitalocean,
    &["NAT gateway shared-gateway", "machine 5", "peering shop-depot", "peering yard-shop", "subnet shop-apps"],
    &[("shop-apps", &["NAT gateway shared-gateway", "do:loadbalancer:7", "machine 7"][..])]
)]
#[case::google(
    Shelf::google(occupy_google),
    google,
    &["NAT gateway shop-nat", "peering shop-depot", "subnet shop-apps", "subnet shop-far"],
    &[("shop-apps", &["NAT gateway shop-nat", "machine web", "machine worker"][..]), ("shop-far", &[][..])]
)]
fn a_network_names_all_that_is_inside(#[case] shelf: Shelf, #[case] networks: fn() -> Outcome<Arc<dyn Networks>>, #[case] want: &[&str], #[case] occupants: &[(&str, &[&str])]) -> Outcome {
    online(shelf, async |internet| {
        let account = networks()?;
        let networks: &dyn Supplier<Network> = &*account;
        let fresh = bought(networks, &spec("10.40.0.0/16", &[])?, Uuid::new_v4()).await?.identity.id;
        assert_eq!(account.contents(&fresh).await?, [], "a network nobody used holds nothing of anybody");
        let shop = networks.read(Lookup::Id("shop")).await?.ok_or("the account lost its network")?.identity.id;
        tells_all(internet, want, async || account.contents(&shop).await).await?;
        let parts = account.contents(&shop).await?;
        for &(name, others) in occupants {
            let subnet = parts.iter().find_map(|part| if let Occupant::Subnet(id) = part { id.ends_with(name).then_some(id) } else { None }).ok_or(name)?;
            tells_all(internet, others, async || account.occupants(&shop, subnet).await).await?;
        }
        Ok(())
    })
}

// --- [OWNERSHIP]

#[test]
fn adoption_preserves_an_unmarked_network_observation() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        objects.stock("vpcs", "vpcs/shop", &json!({ "id": "shop", "name": "shop", "region": "fra1", "ip_range": "10.20.0.0/16" }));
    });
    online(shelf, async |internet| {
        let network = NetworkSpec { source: Source::Adopt { id: "shop".to_owned(), mark: None }, ..spec("10.20.0.0/16", &[])? };
        let adopted = topology(&digitalocean()?, [("shop", network)])?;
        let observed = adopted.reconcile(None, WITHIN).await?;
        let owners = observed.values().map(|found| found.owner.clone()).collect_vec();
        assert_eq!((owners, internet.written()), (vec![None], 0), "adoption by native ID leaves the supplier's mark alone");
        assert_eq!(Topology::default().removals(&adopted, &Observed::default()).await?, observed, "the recorded adoption permits removal");
        Ok(())
    })
}

#[test]
fn a_network_keeps_its_parts_under_another_name() -> Outcome {
    online(Shelf::digitalocean(|_| ()), async |internet| {
        let (networks, network) = (digitalocean()?, NetworkSpec { ingress: Some(BTreeSet::new()), ..spec("10.20.0.0/16", &["10.20.1.0/24"])? });
        let (former, renamed) = (topology(&networks, [("shop", network.clone())])?, topology(&networks, [("store", network)])?);
        former.reconcile(None, WITHIN).await?;
        internet.written();
        renamed.reconcile(Some(&former), WITHIN).await?;
        assert_eq!(internet.written(), 0, "its owner finds it again, and nothing of it is written or removed");
        Ok(())
    })
}

#[test]
fn forwarding_keeps_the_mark_read_from_the_machine() -> Outcome {
    const SUBNET: &str = "projects/prod/regions/europe-west1/subnetworks/shop-apps";
    const NETWORK: &str = "projects/prod/global/networks/shop";
    let [owner, caller] = [22, 23].map(Uuid::from_u128);
    let shelf = Shelf::google(move |objects| {
        let interface = json!({ "subnetwork": SUBNET, "network": NETWORK, "networkIP": "10.20.1.15" });
        let labels = compute_engine::marks(owner).into_iter().collect::<Value>();
        let machine = json!({ "id": "7006", "name": "web", "status": "RUNNING", "labels": labels, "networkInterfaces": [interface] });
        objects.stock("instances", "compute/v1/projects/prod/zones/europe-west1-b/instances/web", &machine);
    });
    online(shelf, async |_| {
        let project = accounts::google("prod", Location { region: Some("europe-west1".to_owned()), zone: None })?;
        let machine = Machine { identity: Identity { id: "web".to_owned(), immutable: "7006".to_owned() }, zone: Some("europe-west1-b".to_owned()), owner: Some(caller) };
        let order = IpForwardingRequest { network: NETWORK, subnet: SUBNET, machine: &machine };
        let found = Supplier::<IpForwarding>::find_order(&project, &order, caller).await?.ok_or("missing interface")?;
        assert_eq!(found.owning_request(), Some(owner), "asking about an interface cannot transfer the machine");
        Ok(())
    })
}
