use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::Itertools;
use reqwest::Method;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::google::compute_engine;
use zirbana_accounts::{Lookup, ProviderError, Refusal, Supplier};
use zirbana_accounts_tests::{Internet, Objects, Outcome, Shelf, bought, online, swept};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{IngressRule, IpForwarding, IpForwardingRequest, Ipv6Assignment, Network, Occupant, Protocol, Subnet, SubnetRequest};
use zirbana_virtual_networks::topology::{NetworkSpec, Observed, Source, SubnetSpec, Topology};

use super::accounts::{project, spec, subscription, team};

// --- [FIXTURES] ------------------------------------------------------------------------

const SETTLES: Duration = Duration::from_mins(5);

fn regional(objects: &mut Objects) { ["vpcs", "subnets"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" }))); }

async fn inside(networks: &dyn Networks, network: &str) -> Result<Vec<String>, ProviderError> {
    let named = |id: &str| id.rsplit('/').next().unwrap_or_default().to_owned();
    let occupants = networks.contents(network).await?.into_iter().map(|occupant| match occupant {
        Occupant::Subnet(id) => Occupant::Subnet(named(&id)),
        Occupant::NatGateway(id) => Occupant::NatGateway(named(&id)),
        Occupant::Peering(id) => Occupant::Peering(named(&id)),
        Occupant::Machine(_) | Occupant::Other(_) => occupant,
    });
    Ok(occupants.map(|occupant| occupant.to_string()).sorted().collect())
}

async fn tells_all(internet: &Internet, place: &str, want: &[&str], read: impl AsyncFn() -> Result<Vec<String>, ProviderError>) -> Outcome {
    let whole = read().await?;
    assert_eq!(whole, want, "inside {place}");
    for &(fault, loss) in internet.misreads() {
        let failed = async |line: &Arc<_>| {
            let answer = internet.losing(line, loss, read()).await;
            assert_eq!(answer.unwrap_or_else(|_| whole.clone()), whole, "{line} {loss}, and {place} answers without all it holds");
            Ok(())
        };
        swept(fault, failed).await?;
    }
    Ok(())
}

async fn names_all_inside(internet: &Internet, networks: &dyn Networks, want: &[&str], occupants: &[(&str, &[&str])]) -> Outcome {
    let fresh = bought::<Network>(networks, &spec("10.40.0.0/16")?, Uuid::new_v4()).await?;
    assert_eq!(inside(networks, &fresh.identity.id).await?, [""; 0], "a network nobody used holds nothing of anybody");
    let supplier: &dyn Supplier<Network> = networks;
    let shop = supplier.read(Lookup::Id("shop")).await?.ok_or("the account lost its network")?.identity.id;
    tells_all(internet, &shop, want, async || inside(networks, &shop).await).await?;
    let parts = networks.contents(&shop).await?;
    for &(name, others) in occupants {
        let subnet = parts.iter().find_map(|part| if let Occupant::Subnet(id) = part { id.ends_with(name).then_some(id) } else { None }).ok_or(name)?;
        tells_all(internet, name, others, async || Ok(networks.occupants(&shop, subnet).await?.into_iter().map(|found| found.to_string()).sorted().collect())).await?;
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OWNERSHIP]

#[test]
fn adoption_preserves_an_unmarked_network_observation() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        objects.stock("vpcs", "vpcs/shop", &json!({ "id": "shop", "name": "shop", "region": "fra1", "ip_range": "10.20.0.0/16" }));
    });
    online(shelf, async |internet| {
        let network = NetworkSpec { source: Source::Adopt { id: "shop".to_owned(), mark: None }, ..spec("10.20.0.0/16")? };
        let account: Arc<dyn Networks> = Arc::new(team()?);
        let topology = Topology::new([("shop".to_owned(), account, network)], BTreeMap::new())?;
        let observed = topology.reconcile(None, SETTLES).await?;
        let native = observed.values().exactly_one().map_err(|_| "expected one network")?;
        assert_eq!((&native.owner, internet.written()), (&None, 0), "adoption by native ID leaves the supplier's mark alone");
        assert_eq!(Topology::default().removals(&topology, &Observed::default()).await?, observed, "the recorded adoption permits removal");
        Ok(())
    })
}

#[test]
fn a_network_keeps_its_parts_under_another_name() -> Outcome {
    online(Shelf::digitalocean(regional), async |internet| {
        let account: Arc<dyn Networks> = Arc::new(team()?);
        let subnets = BTreeMap::from([("10.20.1.0/24".parse()?, SubnetSpec::default())]);
        let network = NetworkSpec { subnets, ingress: Some(BTreeSet::new()), ..spec("10.20.0.0/16")? };
        let named = |name: &str| Topology::new([(name.to_owned(), Arc::clone(&account), network.clone())], BTreeMap::new());
        let (former, renamed) = (named("shop")?, named("store")?);
        former.reconcile(None, SETTLES).await?;
        internet.written();
        renamed.reconcile(Some(&former), SETTLES).await?;
        assert_eq!(internet.written(), 0, "its owner finds it again, and nothing of it is written or removed");
        Ok(())
    })
}

#[test]
fn a_network_stays_while_it_holds_the_subnet_of_somebody_else() -> Outcome {
    online(Shelf::digitalocean(regional), async |internet| {
        let account: Arc<dyn Networks> = Arc::new(team()?);
        let former = Topology::new([("shop".to_owned(), Arc::clone(&account), spec("10.20.0.0/16")?)], BTreeMap::new())?;
        let settled = former.reconcile(None, SETTLES).await?;
        let network = &settled.values().exactly_one().map_err(|_| "expected one network")?.identity.id;
        let order = SubnetRequest { network, prefix: "10.20.9.0/24".parse()?, ipv6: Ipv6Assignment::Absent, location: None };
        let by_hand = bought::<Subnet>(&*account, order, Uuid::new_v4()).await?;
        internet.written();
        let refusal = Topology::default().reconcile(Some(&former), SETTLES).await.err().and_then(|error| error.refusal());
        assert_eq!((refusal, internet.written()), (Some(Refusal::Foreign), 0));
        assert_eq!(account.contents(network).await?, [Occupant::Subnet(by_hand.identity.id)]);
        Ok(())
    })
}

// --- [CONTENTS]

#[test]
fn digitalocean_network_names_all_that_is_inside() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        ["vpcs", "subnets", "vpc_nat_gateways"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" })));
        for network in ["shop", "depot"] {
            objects.stock("vpcs", &format!("vpcs/{network}"), &json!({ "id": network, "name": network }));
            for (part, is_default) in [("default", true), ("apps", false)] {
                let name = format!("{network}-{part}");
                objects.stock("subnets", &format!("vpcs/{network}/subnets/{name}"), &json!({ "id": name, "name": name, "default": is_default }));
            }
        }
        for [near, far] in [["shop", "depot"], ["yard", "shop"], ["depot", "yard"]] {
            let name = format!("{near}-{far}");
            objects.stock("vpc_peerings", &format!("vpc_peerings/{name}"), &json!({ "id": name, "name": name, "vpc_ids": [near, far] }));
        }
        for (name, served) in [("shared-gateway", ["yard", "shop"]), ("other-gateway", ["yard", "depot"])] {
            let vpcs = served.map(|network| json!({ "vpc_uuid": network, "subnet_uuid": format!("{network}-default"), "default_gateway": false }));
            objects.stock("vpc_nat_gateways", &format!("vpc_nat_gateways/{name}"), &json!({ "id": name, "name": name, "vpcs": vpcs }));
        }
        for (network, subnet, member) in [
            ("shop", "shop-apps", "nat_gateway:shared-gateway"),
            ("shop", "shop-apps", "droplet:7"),
            ("shop", "shop-apps", "loadbalancer:7"),
            ("shop", "shop-default", "nat_gateway:shared-gateway"),
            ("shop", "shop-default", "droplet:5"),
            ("depot", "depot-default", "droplet:9"),
        ] {
            objects.stock("members", &format!("vpcs/{network}/subnets/{subnet}/members/{member}"), &json!({ "name": member, "urn": format!("do:{member}") }));
        }
    });
    online(shelf, async |internet| {
        let occupants: &[(&str, &[&str])] = &[("shop-apps", &["NAT gateway shared-gateway", "do:loadbalancer:7", "machine 7"])];
        let networks: &dyn Networks = &team()?;
        names_all_inside(internet, networks, &["NAT gateway shared-gateway", "machine 5", "peering shop-depot", "peering yard-shop", "subnet shop-apps"], occupants).await
    })
}

#[test]
fn azure_network_names_all_that_is_inside() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        objects.publish("virtualNetworks", &json!({ "location": "westus" }));
        for [network, remote] in [["shop", "depot"], ["depot", "shop"]] {
            let place = |name: &str| format!("/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Network/virtualNetworks/{name}");
            let (subnet, peering) = (format!("{network}-apps"), format!("{network}-{remote}"));
            for (kind, id, name, properties) in [
                ("virtualNetworks", place(network), network, json!({ "resourceGuid": network })),
                ("subnets", format!("{}/subnets/{subnet}", place(network)), &*subnet, json!({ "addressPrefix": "10.20.1.0/24" })),
                ("virtualNetworkPeerings", format!("{}/virtualNetworkPeerings/{peering}", place(network)), &*peering, json!({ "remoteVirtualNetwork": { "id": place(remote) } })),
            ] {
                objects.stock(kind, &id.trim_start_matches('/').to_ascii_lowercase(), &json!({ "id": id, "name": name, "etag": "1", "properties": properties }));
            }
        }
        let group = "/subscriptions/prod/resourceGroups/shop/providers";
        let interface = |name: &str| format!("{group}/Microsoft.Network/networkInterfaces/{name}");
        let (machine, front) = (format!("{group}/Microsoft.Compute/virtualMachines/web"), format!("{group}/Microsoft.Network/loadBalancers/front/frontendIPConfigurations/public"));
        let used = [format!("{}/ipConfigurations/primary", interface("web")), format!("{}/ipConfigurations/primary", interface("spare")), front].map(|id| json!({ "id": id }));
        for (kind, id, name, properties) in [
            (
                "subnets",
                format!("{group}/Microsoft.Network/virtualNetworks/shop/subnets/shop-apps"),
                "shop-apps",
                json!({ "addressPrefix": "10.20.1.0/24", "ipConfigurations": used, "natGateway": { "id": format!("{group}/Microsoft.Network/natGateways/exit") } }),
            ),
            ("natGateways", format!("{group}/Microsoft.Network/natGateways/exit"), "exit", json!({})),
            ("networkInterfaces", interface("web"), "web", json!({ "virtualMachine": { "id": machine } })),
            ("networkInterfaces", interface("spare"), "spare", json!({})),
            ("virtualMachines", machine, "web", json!({ "vmId": "5f0c" })),
        ] {
            objects.stock(kind, &id.trim_start_matches('/').to_ascii_lowercase(), &json!({ "id": id, "name": name, "etag": "1", "properties": properties }));
        }
    });
    online(shelf, async |internet| {
        let occupants: &[(&str, &[&str])] = &[("shop-apps", &[
            "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Network/loadBalancers/front/frontendIPConfigurations/public",
            "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Network/networkInterfaces/spare",
            "machine /subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/virtualMachines/web",
        ])];
        names_all_inside(internet, &subscription()?, &["NAT gateway exit", "peering shop-depot", "subnet shop-apps"], occupants).await
    })
}

#[test]
fn forwarding_keeps_the_mark_read_from_the_machine() -> Outcome {
    const OWNER: Uuid = Uuid::from_u128(22);
    const SUBNET: &str = "projects/prod/regions/europe-west1/subnetworks/shop-apps";
    const NETWORK: &str = "projects/prod/global/networks/shop";
    const ZONE: &str = "europe-west1-b";
    let caller = Uuid::from_u128(23);
    let shelf = Shelf::google(|objects| {
        let labels = compute_engine::marks(OWNER).into_iter().collect::<BTreeMap<_, _>>();
        let interface = json!({ "subnetwork": SUBNET, "network": NETWORK, "networkIP": "10.20.1.15" });
        let machine = json!({ "id": "7006", "name": "web", "zone": ZONE, "status": "RUNNING", "labels": labels, "networkInterfaces": [interface] });
        objects.stock("instances", &format!("compute/v1/projects/prod/zones/{ZONE}/instances/web"), &machine);
    });
    online(shelf, async |_| {
        let machine = serde::Deserialize::deserialize(json!({ "identity": { "id": "web", "immutable": "7006" }, "zone": ZONE, "owner": caller }))?;
        let order = IpForwardingRequest { network: NETWORK, subnet: SUBNET, machine: &machine };
        let found = Supplier::<IpForwarding>::find_order(&project()?, &order, caller).await?.ok_or("missing interface")?;
        assert_eq!(found.owning_request(), Some(OWNER), "asking about an interface cannot transfer the machine");
        Ok(())
    })
}

#[test]
fn google_network_names_all_that_is_inside() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let link = |path: &str| format!("https://www.googleapis.com/compute/v1/projects/prod/{path}");
        for (id, [network, remote]) in ["7000", "7001"].into_iter().zip([["shop", "depot"], ["depot", "shop"]]) {
            let path = format!("global/networks/{network}");
            let peering = json!({ "name": format!("{network}-{remote}"), "network": link(&format!("global/networks/{remote}")) });
            objects.stock("networks", &format!("compute/v1/projects/prod/{path}"), &json!({ "id": id, "name": network, "selfLink": link(&path), "peerings": [peering] }));
        }
        for (id, region, name, network) in [("7002", "europe-west1", "shop-apps", "shop"), ("7003", "us-central1", "shop-far", "shop"), ("7004", "europe-west1", "depot-apps", "depot")] {
            let (path, network) = (format!("regions/{region}/subnetworks/{name}"), link(&format!("global/networks/{network}")));
            let subnet = json!({ "id": id, "name": name, "selfLink": link(&path), "region": link(&format!("regions/{region}")), "network": network, "ipCidrRange": "10.20.1.0/24" });
            objects.stock("subnetworks", &format!("compute/v1/projects/prod/{path}"), &subnet);
        }
        for (id, zone, name, region, subnet) in [
            ("7006", "europe-west1-b", "web", "europe-west1", "shop-apps"),
            ("7007", "europe-west1-c", "worker", "europe-west1", "shop-apps"),
            ("7008", "europe-west1-b", "stock", "europe-west1", "depot-apps"),
        ] {
            let interface = json!({ "subnetwork": link(&format!("regions/{region}/subnetworks/{subnet}")) });
            objects.stock("instances", &format!("compute/v1/projects/prod/zones/{zone}/instances/{name}"), &json!({ "id": id, "name": name, "networkInterfaces": [interface] }));
        }
        let routers: [(&str, &str, &str, &[&str]); 3] = [("7009", "shop-nat", "shop", &["shop-apps"]), ("7010", "depot-nat", "depot", &["depot-apps"]), ("7011", "vpn", "shop", &[])];
        for (id, name, network, subnets) in routers {
            let served = subnets.iter().map(|subnet| json!({ "name": name, "subnetworks": [{ "name": link(&format!("regions/europe-west1/subnetworks/{subnet}")) }] }));
            let router = json!({ "id": id, "name": name, "network": link(&format!("global/networks/{network}")), "nats": served.collect::<Vec<_>>() });
            objects.stock("routers", &format!("compute/v1/projects/prod/regions/europe-west1/routers/{name}"), &router);
        }
        let gateway = link("global/gateways/default-internet-gateway");
        let route = json!({ "id": "7005", "name": "default-route", "network": link("global/networks/shop"), "destRange": "0.0.0.0/0", "nextHopGateway": gateway });
        objects.stock("routes", "compute/v1/projects/prod/global/routes/default-route", &route);
    });
    online(shelf, async |internet| {
        let occupants: &[(&str, &[&str])] = &[("shop-apps", &["NAT gateway projects/prod/regions/europe-west1/routers/shop-nat", "machine web", "machine worker"]), ("shop-far", &[])];
        names_all_inside(internet, &project()?, &["NAT gateway shop-nat", "peering shop-depot", "subnet shop-apps", "subnet shop-far"], occupants).await
    })
}

// --- [FIREWALLS]

#[test]
fn a_withdrawn_ingress_closes_behind_a_denial_of_all_traffic() -> Outcome {
    online(Shelf::digitalocean(regional), async |_| {
        let account: Arc<dyn Networks> = Arc::new(team()?);
        let [ssh, inside] = [(Protocol::Tcp(22.into()), "203.0.113.7/32"), (Protocol::Any, "10.20.0.0/16")].map(|(protocol, source)| source.parse().map(|source| IngressRule { protocol, source }));
        let network = spec("10.20.0.0/16")?;
        let declared = |ingress| Topology::new([("shop".to_owned(), Arc::clone(&account), NetworkSpec { ingress, ..network.clone() })], BTreeMap::new());
        let (open, withdrawn) = (declared(Some(BTreeSet::from([ssh?])))?, declared(None)?);
        let settled = open.reconcile(None, SETTLES).await?;
        let id = &settled.values().find(|found| found.observed.try_as_network_ref().is_some()).ok_or("the shop has no network")?.identity.id;
        let rules = ["tcp", "udp", "icmp"].map(|protocol| json!({ "action": "deny", "protocol": protocol, "ports": "0", "sources": { "addresses": ["0.0.0.0/0"] } }));
        team()?.client.submit(Method::POST, ["firewalls"], Some(&json!({ "name": "by-hand", "tags": [format!("vpc:{id}")], "inbound_rules": rules }))).await?;
        let closed = withdrawn.reconcile(Some(&open), SETTLES).await?;
        let ingress = closed.values().find_map(|found| found.observed.try_as_firewall_ref()).map(|firewall| &firewall.ingress);
        assert_eq!(ingress, Some(&BTreeSet::from([inside?])), "the declared rule closes, and machines of the network keep reaching each other");
        Ok(())
    })
}
