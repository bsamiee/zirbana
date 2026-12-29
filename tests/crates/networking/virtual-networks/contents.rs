use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::firewall::Denied;
use itertools::Itertools;
use reqwest::Method;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{self, Native, Path};
use zirbana_accounts::{Difference, Location, Lookup, ProviderError, Refusal, Supplier, azure, digitalocean, google};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, bought, google_key, online, swept};
use zirbana_virtual_networks::group::{Goal, Members};
use zirbana_virtual_networks::resources::{IngressRule, Network, Protocol};
use zirbana_virtual_networks::topology::{NetworkSpec, Observed, Source};
use zirbana_virtual_networks::{Group, Networks, Topology};

// --- [FIXTURES] ------------------------------------------------------------------------

fn spec(range: &str) -> Outcome<NetworkSpec> {
    Ok(NetworkSpec { owner: Uuid::from_u128(4), source: Source::Create, prefixes: BTreeSet::from([range.parse()?]), ipv6: false, subnets: BTreeMap::new(), peers: BTreeSet::new(), ingress: None })
}

fn team() -> Result<digitalocean::Team, ProviderError> { digitalocean::Client::connect("token").map(|client| digitalocean::Team::new(client, Some("fra1".to_owned()))) }

fn subscription() -> Result<azure::Subscription, ProviderError> {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } })
}

fn project() -> Outcome<google::Project> {
    let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("prod")?))?;
    Ok(google::Project { client, id: "prod".to_owned(), location: Location { region: Some("europe-west1".to_owned()), zone: None } })
}

async fn inside(networks: &dyn Networks, network: &str) -> Result<Vec<String>, ProviderError> {
    Ok(networks.contents(network).await?.into_iter().map(|found| found.name.unwrap_or(found.identity.id)).sorted().collect())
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
        let subnet = &parts.iter().find(|part| part.name.as_deref() == Some(name)).ok_or(name)?.identity.id;
        tells_all(internet, name, others, async || Ok(networks.occupants(&shop, subnet).await?.into_iter().map(|found| found.to_string()).sorted().collect())).await?;
    }
    Ok(())
}

async fn refuses_another_range(internet: &Internet, networks: Arc<dyn Networks>) -> Outcome {
    let ordered = |range: &str| Ok::<_, Box<dyn Error>>(Topology::new([("shop".to_owned(), Arc::clone(&networks), spec(range)?)], BTreeMap::new())?);
    let settle = async |topology: Topology| topology.reconcile(None, Duration::from_mins(5)).await;
    settle(ordered("10.20.0.0/16")?).await?;
    internet.written();
    let answer = settle(ordered("10.30.0.0/16")?).await;
    let refusal = answer.as_ref().err().and_then(ProviderError::refusal);
    assert_matches!((refusal, internet.written()), (Some(Refusal::Unsupported(_)), 0), "10.30.0.0/16 ordered by the owner of 10.20.0.0/16 answered {answer:?}");
    Ok(())
}

async fn closes_behind_a_denial(networks: Arc<dyn Networks>, deny: impl AsyncFn(&str) -> Outcome) -> Outcome {
    let settles = Duration::from_mins(5);
    let [ssh, inside] = [(Protocol::Tcp(22.into()), "203.0.113.7/32"), (Protocol::Any, "10.20.0.0/16")].map(|(protocol, source)| source.parse().map(|source| IngressRule { protocol, source }));
    let ordered = |ingress| Ok::<_, Box<dyn Error>>(Topology::new([("shop".to_owned(), Arc::clone(&networks), NetworkSpec { ingress, ..spec("10.20.0.0/16")? })], BTreeMap::new())?);
    let (open, withdrawn) = (ordered(Some(BTreeSet::from([ssh?])))?, ordered(None)?);
    let settled = open.reconcile(None, settles).await?;
    deny(&settled.values().find(|found| found.observed.try_as_network_ref().is_some()).ok_or("the shop has no network")?.identity.id).await?;
    let refused = open.reconcile(None, settles).await.map(drop);
    assert_matches!(refused, Err(ProviderError::Sdk { .. }), "a stated rule that somebody else shuts out");
    let closed = withdrawn.reconcile(Some(&open), settles).await?;
    let ingress = closed.values().find_map(|found| found.observed.try_as_firewall_ref()).map(|firewall| &firewall.ingress);
    assert_eq!(ingress, Some(&BTreeSet::from([inside?])), "the stated rule closes, and machines of the network keep reaching each other");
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
        let observed = topology.reconcile(None, Duration::from_mins(1)).await?;
        let native = observed.values().exactly_one().map_err(|_| "expected one network")?;
        assert_eq!((&native.owner, internet.written()), (&None, 0), "adoption by native ID leaves the supplier's mark alone");
        assert_eq!(Topology::default().removals(&topology, &Observed::default()).await?, observed, "the recorded adoption permits removal");
        Ok(())
    })
}

#[test]
fn a_group_reports_the_network_ranges_that_differ() -> Outcome {
    online(Shelf::azure(|objects| objects.publish("virtualNetworks", &json!({ "location": "westus" }))), async |_| {
        let account: Arc<dyn Networks> = Arc::new(subscription()?);
        let original = spec("10.20.0.0/16")?;
        let topology = |network| Topology::new([("shop".to_owned(), Arc::clone(&account), network)], BTreeMap::new());
        topology(original.clone())?.reconcile(None, Duration::from_mins(1)).await?;
        let mut expanded = original.clone();
        expanded.prefixes.insert("10.30.0.0/16".parse()?);
        let declared = topology(expanded.clone())?;
        let group = Group::new(&declared, declared.keys(), Goal::Stated).ok_or("missing network")?;
        let supplier: &dyn Supplier<Members> = &group;
        let current = group.current().await?.ok_or("missing observation")?;
        assert_eq!(supplier.compare(&current, &()).differences, [Difference::new("prefixes", expanded.prefixes, original.prefixes)], "expanding an Azure network");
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
        names_all_inside(internet, networks, &["shared-gateway", "shop-apps", "shop-depot", "yard-shop"], occupants).await?;
        tells_all(internet, "the default subnet of shop", &["machine 5"], async || Ok(networks.default_occupants("shop").await?.into_iter().map(|found| found.to_string()).collect())).await
    })
}

#[test]
fn an_empty_port_range_is_not_traffic() {
    assert_matches!("443-22".parse::<zirbana_virtual_networks::resources::Ports>(), Err(_));
    assert_matches!(<Protocol as serde::Deserialize>::deserialize(json!({ "tcp": { "first": 443, "last": 22 } })), Err(_));
}

#[test]
fn a_spent_deadline_prevents_the_first_network_order() -> Outcome {
    online(Shelf::azure(|_| ()), async |internet| {
        let account: Arc<dyn Networks> = Arc::new(subscription()?);
        let topology = Topology::new([("shop".to_owned(), account, spec("10.20.0.0/16")?)], BTreeMap::new())?;
        let answer = topology.reconcile(None, Duration::ZERO).await;
        assert_matches!(answer, Err(ProviderError::TimedOut));
        assert_eq!(internet.written(), 0);
        Ok(())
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
        names_all_inside(internet, &subscription()?, &["exit", "shop-apps", "shop-depot"], occupants).await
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
        let order = zirbana_virtual_networks::resources::IpForwardingRequest { network: NETWORK, subnet: SUBNET, machine: &machine };
        let found = Supplier::<zirbana_virtual_networks::resources::IpForwarding>::find_order(&project()?, &order, caller).await?.ok_or("missing interface")?;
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
        names_all_inside(internet, &project()?, &["shop-apps", "shop-depot", "shop-far", "shop-nat"], occupants).await
    })
}

// --- [RANGES]

#[test]
fn digitalocean_refuses_another_range_to_the_owner_of_a_network() -> Outcome { online(Shelf::digitalocean(|_| ()), async |internet| refuses_another_range(internet, Arc::new(team()?)).await) }

#[test]
fn azure_refuses_another_range_to_the_owner_of_a_network() -> Outcome { online(Shelf::azure(|_| ()), async |internet| refuses_another_range(internet, Arc::new(subscription()?)).await) }

// --- [FIREWALLS]

#[test]
fn digitalocean_closes_a_withdrawn_ingress_behind_a_denial_of_all_traffic() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| ["vpcs", "subnets"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" }))));
    online(shelf, async |_| {
        let deny = async |network: &str| {
            let rules = ["tcp", "udp", "icmp"].map(|protocol| json!({ "action": "deny", "protocol": protocol, "ports": "0", "sources": { "addresses": ["0.0.0.0/0"] } }));
            Ok(team()?.client.submit(Method::POST, ["firewalls"], Some(&json!({ "name": "by-hand", "tags": [format!("vpc:{network}")], "inbound_rules": rules }))).await?)
        };
        closes_behind_a_denial(Arc::new(team()?), deny).await
    })
}

#[test]
fn google_closes_a_withdrawn_ingress_behind_a_denial_of_all_traffic() -> Outcome {
    online(Shelf::google(|_| ()), async |_| {
        let deny = async |network: &str| {
            let native = model::Firewall::new().set_network(network).set_priority(100).set_source_ranges(["0.0.0.0/0"]).set_denied([Denied::new().set_ip_protocol("all")]);
            Ok(native.insert(&project()?, Path { place: compute_engine::Location::Global, name: "by-hand" }).await.map(drop)?)
        };
        closes_behind_a_denial(Arc::new(project()?), deny).await
    })
}
