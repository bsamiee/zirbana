use core::net::{IpAddr, Ipv4Addr};
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use core::{assert_matches, error::Error, mem::discriminant, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, sync::Arc};

use async_trait::async_trait;
use futures::TryStreamExt;
use google_cloud_compute_v1::{model, model::firewall::Denied};
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::{Method, StatusCode, Url};
use rstest::rstest;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::google::compute_engine::{self, Native, Path};
use zirbana_accounts::{Observation, Provider, ProviderError, Refusal, Scope, Supplier, azure, http};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Loss, Objects, Outcome, Reply, Request, Shelf, bought, converges, keeps_the_contract, online, reply, swept};
use zirbana_faults::{Failpoint, Fault};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{
    Firewall, FirewallRequest, IngressRule, Ipv6Access, Ipv6Assignment, NatGateway, NatGatewayRequest, Network, Peering, PeeringRequest, Protocol, Reach, Subnet, SubnetRequest, TimeoutSeconds,
};
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Observed, Part, ResourceKey, SubnetSpec, Topology};

use super::accounts::{nat_spec, project, spec, subscription, team};

// --- [FIXTURES] ------------------------------------------------------------------------

const RECONCILE_TIMEOUT: Duration = Duration::from_mins(5);
const DENIED: [(&str, &[&str]); 2] = [("22", &["0.0.0.0/1", "128.0.0.0/1"]), ("443", &["198.51.100.9/32"])];

fn rule(port: u16, source: &str) -> Outcome<IngressRule> { Ok(IngressRule { protocol: Protocol::Tcp(port.into()), source: source.parse()? }) }

fn shop(networks: Arc<dyn Networks>, subnets: &[&str]) -> Outcome<impl Fn(Option<&[IngressRule]>) -> Result<Topology, ProviderError> + use<>> {
    let subnets = subnets.iter().map(|range| Ok::<_, Box<dyn Error>>((range.parse::<IpNet>()?, SubnetSpec::default()))).collect::<Result<_, _>>()?;
    let shop = NetworkSpec { subnets, ..spec("10.20.0.0/16")? };
    Ok(move |ingress: Option<&[IngressRule]>| {
        let ingress = ingress.map(|rules| rules.iter().copied().collect());
        Topology::new([("shop".to_owned(), Arc::clone(&networks), NetworkSpec { ingress, ..shop.clone() })], BTreeMap::new())
    })
}

fn subnet_topology(networks: Arc<dyn Networks>, subnet: SubnetSpec) -> Outcome<impl Fn(&str) -> Outcome<Topology>> {
    let shop = NetworkSpec { ingress: Some(BTreeSet::from([rule(22, "203.0.113.7/32")?])), ..spec("10.20.0.0/16")? };
    Ok(move |range: &str| {
        let subnets = BTreeMap::from([("10.20.1.0/24".parse()?, SubnetSpec::default()), (range.parse()?, subnet.clone())]);
        Ok(Topology::new([("shop".to_owned(), Arc::clone(&networks), NetworkSpec { subnets, ..shop.clone() })], BTreeMap::new())?)
    })
}

fn firewall(observed: &Observed) -> Outcome<&Firewall> { Ok(observed.values().find_map(|found| found.observed.try_as_firewall_ref()).ok_or("the network has no firewall")?) }

async fn network(networks: &dyn Networks, range: &str) -> Outcome<Observation<Network>> { bought::<Network>(networks, &spec(range)?, Uuid::new_v4()).await }

async fn keep_the_contract(internet: &Internet, networks: &dyn Networks) -> Outcome {
    let prefix = "10.20.1.0/24".parse::<IpNet>()?;
    keeps_the_contract::<Network, _>(internet, networks, async || spec("10.20.0.0/16"), |spec| spec).await?;
    keeps_the_contract::<Subnet, _>(
        internet,
        networks,
        async || network(networks, "10.20.0.0/16").await,
        |held| SubnetRequest { network: &held.identity.id, prefix, ipv6: Ipv6Assignment::Absent, location: None },
    )
    .await?;
    let ends = async || Ok((network(networks, "10.20.0.0/16").await?, network(networks, "10.30.0.0/16").await?));
    keeps_the_contract::<Peering, _>(internet, networks, ends, |(near, far)| PeeringRequest { network: &near.identity.id, remote: &far.identity.id, peer: &far.observed, accepts: false }).await
}

async fn gateways_keep_the_contract(internet: &Internet, networks: &dyn Networks, size: Option<NonZero<u64>>, addresses: &BTreeSet<Ipv4Addr>) -> Outcome {
    let place = async || {
        let network = network(networks, "10.20.0.0/16").await?;
        let subnet = bought::<Subnet>(networks, SubnetRequest { network: &network.identity.id, prefix: "10.20.1.0/24".parse()?, ipv6: Ipv6Assignment::Absent, location: None }, Uuid::new_v4()).await?;
        Ok((network, subnet, addresses.clone()))
    };
    let timeouts = TimeoutSeconds::default();
    keeps_the_contract::<NatGateway, _>(internet, networks, place, |(network, subnet, held)| NatGatewayRequest {
        network: &network.identity.id,
        subnet: &subnet.identity.id,
        zone: None,
        uplink: None,
        size,
        addresses: held,
        timeouts,
    })
    .await
}

async fn converge(internet: &Internet, networks: Arc<dyn Networks>) -> Outcome {
    let place = |range: &str, outward: Option<NatSpec>, ingress| {
        Ok::<_, Box<dyn Error>>(NetworkSpec { subnets: BTreeMap::from([(range.replace("0.0/16", "1.0/24").parse()?, SubnetSpec { nat: outward, ..SubnetSpec::default() })]), ingress, ..spec(range)? })
    };
    let shop = NetworkSpec {
        peers: BTreeSet::from(["warehouse".to_owned()]),
        ..place("10.20.0.0/16", Some(nat_spec(&*networks)), Some(BTreeSet::from([rule(443, "0.0.0.0/0")?, rule(22, "203.0.113.7/32")?])))?
    };
    let specs = [("shop", shop), ("warehouse", place("10.30.0.0/16", None, None)?)];
    let declared = Topology::new(specs.clone().map(|(name, spec)| (name.to_owned(), Arc::clone(&networks), spec)), BTreeMap::new())?;
    let nothing = Topology::new([], BTreeMap::new())?;
    let held = async || {
        Ok(networks.discover().map_ok(|found| found.map(|observed| format!("{:?}", discriminant(&observed)))).map_ok(|found| found.observed).try_collect::<Vec<_>>().await?.into_iter().counts())
    };
    let settle = async |wanted: &Topology, previous| wanted.reconcile(previous, RECONCILE_TIMEOUT).await;
    let left = async |(): &()| {
        let observed = declared.observe(declared.keys()).await?;
        let changes = ["shop", "warehouse"].map(|network| declared.changes(network, &observed).map_err(|error| error.to_string()));
        Ok((changes, held().await?))
    };
    converges(internet, async || Ok(()), async |()| Ok(settle(&declared, None).await.map(drop)?), left).await?;
    let built = async || Ok(settle(&declared, None).await.map(drop)?);
    let bare = Topology::new(specs.clone().map(|(name, spec)| (name.to_owned(), Arc::clone(&networks), NetworkSpec { ingress: None, ..spec })), BTreeMap::new())?;
    let ssh = rule(22, "203.0.113.7/32")?;
    let stays_reachable = async |point: &Arc<Failpoint>| {
        internet.reset().await?;
        settle(&bare, None).await?;
        let cut = internet.losing_writes(point, Loss::Closed, settle(&declared, Some(&bare))).await;
        let owned = networks.discover().try_collect::<Vec<_>>().await?.into_iter().filter(|found| found.owner.is_some()).filter_map(|found| found.observed.try_as_firewall());
        let closed = owned.filter(|firewall| !firewall.exposes_machines && firewall.subnets.as_ref().is_none_or(|behind| !behind.is_empty()) && !firewall.admits(&ssh)).collect::<Vec<_>>();
        assert_eq!(closed, [], "{point}: a firewall stands in front of machines before it admits their operators, after {:?}", cut.err());
        Ok(())
    };
    if Scope::provider(&*networks) != Provider::Google {
        swept(Fault::LostReply, stays_reachable).await?;
    }
    settle(&declared, Some(&bare)).await?;
    let observed = declared.observe(declared.keys()).await?;
    let inside = ["10.20.0.0/16", "10.30.0.0/16"].map(|range| range.parse().map(|source| IngressRule { protocol: Protocol::Any, source }));
    let firewall = firewall(&observed)?;
    for (traffic, reach) in inside.into_iter().zip([Reach::Network, Reach::Peers]) {
        assert!(Supplier::<Network>::capabilities(&*networks).admits >= reach || firewall.admits(&traffic?), "machines of a network and of its peers reach each other: {firewall:?}");
    }
    let wide = NetworkSpec { ingress: Some(BTreeSet::from([rule(443, "0.0.0.0/0")?, rule(22, "203.0.113.0/24")?])), ..specs[0].1.clone() };
    let wide = Topology::new([("shop".to_owned(), Arc::clone(&networks), wide), ("warehouse".to_owned(), Arc::clone(&networks), specs[1].1.clone())], BTreeMap::new())?;
    let widened = async || Ok(settle(&wide, None).await.map(drop)?);
    converges(internet, widened, async |()| Ok(settle(&declared, Some(&wide)).await.map(drop)?), left).await?;
    let closed = async |(): &()| {
        let firewalls = networks.discover().try_collect::<Vec<_>>().await?.into_iter().filter_map(|found| found.observed.try_as_firewall());
        let open = firewalls.flat_map(|found| found.ingress).filter(|admitted| admitted.protocol != Protocol::Any).collect::<Vec<_>>();
        assert_eq!(open, [], "withdrawn ingress rules close");
        held().await
    };
    converges(internet, built, async |()| Ok(settle(&bare, Some(&declared)).await.map(drop)?), closed).await?;
    internet.written();
    settle(&bare, Some(&bare)).await?;
    assert_eq!(internet.written(), 0, "a firewall nobody declares any more is left alone");
    internet.reset().await?;
    converges(internet, built, async |()| Ok(settle(&nothing, Some(&declared)).await.map(drop)?), async |()| held().await).await?;
    moves_a_range(internet, Arc::clone(&networks)).await
}

async fn moves_a_range(internet: &Internet, networks: Arc<dyn Networks>) -> Outcome {
    let declared = subnet_topology(Arc::clone(&networks), SubnetSpec { nat: Some(nat_spec(&*networks)), ..SubnetSpec::default() })?;
    let (former, moved, ssh) = (declared("10.20.2.0/24")?, declared("10.20.2.0/23")?, rule(22, "203.0.113.7/32")?);
    let gives_way = async |point: &Arc<Failpoint>| {
        internet.reset().await?;
        former.reconcile(None, RECONCILE_TIMEOUT).await?;
        let leaving = moved.removals(&former, &moved.observe(moved.keys()).await?).await?;
        assert!(leaving.keys().any(|key| key.to_string() == "subnet 10.20.2.0/24 of shop"), "the plan names the subnet that leaves: {leaving:?}");
        let cut = internet.losing_writes(point, Loss::Closed, moved.reconcile(Some(&former), RECONCILE_TIMEOUT)).await;
        let held = networks.discover().try_filter(|found| core::future::ready(found.owner.is_some())).map_ok(|found| found.observed).try_collect::<Vec<_>>().await?;
        let ranges = held.iter().filter_map(|held| held.try_as_subnet_ref()).flat_map(|subnet| &subnet.prefixes);
        let shared = ranges.array_combinations().filter(|[one, other]| one.contains(*other) || other.contains(*one)).collect::<Vec<_>>();
        let closed = held.iter().filter_map(|held| held.try_as_firewall_ref()).filter(|firewall| !firewall.admits(&ssh)).collect::<Vec<_>>();
        assert_eq!((shared, closed), (Vec::new(), Vec::new()), "{point}: subnets share a range, or operators are shut out, after {:?}", cut.err());
        let settled = moved.reconcile(Some(&former), RECONCILE_TIMEOUT).await?;
        let left = moved.removals(&former, &settled).await?;
        assert_eq!((moved.changes("shop", &settled)?, left), (Vec::new(), Observed::default()), "{point}: the next run finishes the move");
        Ok(())
    };
    swept(Fault::LostReply, gives_way).await
}

async fn tells_a_denial(internet: &Internet, networks: Arc<dyn Networks>, deny: impl AsyncFn(&str) -> Outcome) -> Outcome {
    let (ssh, web) = (rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?);
    let declared = shop(networks, &["10.20.0.0/20"])?;
    let (both, narrowed) = (declared(Some(&[ssh, web]))?, declared(Some(&[web]))?);
    let settled = both.reconcile(None, RECONCILE_TIMEOUT).await?;
    deny(&settled.values().find(|found| found.observed.try_as_network_ref().is_some()).ok_or("the shop has no network")?.identity.id).await?;
    let observed = both.observe(both.keys()).await?;
    let held = firewall(&observed)?;
    assert_eq!([ssh, web].map(|rule| held.admits(&rule)), [false, true], "a denial shuts out what it covers, and nothing it leaves a part of: {held:?}");
    refuses(internet, &both, None, "by-hand").await?;
    narrowed.reconcile(Some(&both), RECONCILE_TIMEOUT).await?;
    refuses(internet, &both, None, "by-hand").await
}

async fn refuses(internet: &Internet, declared: &Topology, previous: Option<&Topology>, reason: &str) -> Outcome {
    internet.written();
    let refused = Report::new(declared.reconcile(previous, RECONCILE_TIMEOUT).await.err().ok_or("a run settled what somebody else decides")?).to_string();
    assert!(refused.contains(reason), "the refusal names {reason}: {refused}");
    assert_eq!(internet.written(), 0, "nothing is written before the refusal");
    Ok(())
}

async fn edit_azure_fixture(id: &str, field: &str, change: impl FnOnce(Value) -> Value) -> Outcome {
    let account = subscription()?;
    let url = Url::parse(&format!("https://management.azure.com{id}?api-version={}", azure::NETWORK_API))?;
    let mut native = account.client.resource::<Map<String, Value>>(&url).await?.map_or_else(|| http::parse(br#"{"location":"westus"}"#), Ok)?;
    let properties = native.properties.get_or_insert_default();
    let held = properties.remove(field).unwrap_or_default();
    properties.insert(field.to_owned(), change(held));
    Ok(account.client.change(Method::PUT, &url, None, Uuid::new_v4(), Some(&native)).await.map(drop)?)
}

async fn edit_azure_rules(change: impl FnOnce(Value) -> Value) -> Outcome {
    let groups = subscription()?.resources::<Value>(azure::ResourceType { namespace: "Microsoft.Network", name: "networkSecurityGroups", version: azure::NETWORK_API }).try_collect::<Vec<_>>().await?;
    let group = groups.iter().find_map(|group| group.id.as_deref()).ok_or("no group stands in front of the network")?;
    edit_azure_fixture(group, "securityRules", change).await
}

async fn rules_at_azure(access: &str, first: u64, stated: &[(&str, &[&str])]) -> Outcome {
    let added = (first..).zip(stated).map(|(priority, (port, sources))| {
        json!({ "name": format!("by-hand-{port}"), "properties": {
            "priority": priority, "direction": "Inbound", "access": access, "protocol": "Tcp", "sourceAddressPrefixes": sources, "sourcePortRange": "*",
            "destinationAddressPrefix": "*", "destinationPortRange": port
        } })
    });
    let behind = |mut rules: Value| {
        let priorities = rules.as_array_mut().into_iter().flatten().filter_map(|rule| rule.pointer_mut("/properties/priority"));
        priorities.filter(|priority| priority.as_u64() >= Some(first)).for_each(|priority| *priority = json!(priority.as_u64().map(|held| held + 100)));
        rules.as_array().into_iter().flatten().cloned().chain(added).collect()
    };
    edit_azure_rules(behind).await
}

fn govern(objects: &mut Objects, order: &str) {
    let rule = |priority: u32, action: &str, port: &str, source: &str| {
        let traffic = json!({ "srcIpRanges": [source], "layer4Configs": [{ "ipProtocol": "tcp", "ports": [port] }] });
        json!({ "priority": priority, "action": action, "direction": "INGRESS", "match": traffic })
    };
    let passed = rule(1, "goto_next", "443", "0.0.0.0/0");
    let baseline = [passed, rule(2, "deny", "443", "0.0.0.0/0"), rule(3, "deny", "22", "0.0.0.0/0"), rule(4, "allow", "9100", "198.51.100.0/24")];
    let team = [rule(1, "deny", "9100", "0.0.0.0/0"), rule(2, "deny", "8443", "0.0.0.0/0")];
    let policies = json!([
        { "type": "NETWORK_REGIONAL", "name": "edge", "rules": [rule(1, "deny", "5432", "0.0.0.0/0")] },
        { "type": "NETWORK", "name": "team", "rules": team },
        { "type": "HIERARCHY", "displayName": "baseline", "rules": baseline }
    ]);
    objects.publish("getEffectiveFirewalls", &json!({ "firewallPolicys": policies }));
    objects.publish("networks", &json!({ "networkFirewallPolicyEnforcementOrder": order }));
}

#[derive(Debug)]
struct Busy {
    shelf: Shelf,
    call: (Method, &'static str),
    answer: (StatusCode, &'static str),
    is_met: AtomicBool,
}

#[async_trait]
impl Cloud for Busy {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (method, place) = &self.call;
        if request.method() == method && request.uri().path().contains(place) && !self.is_met.swap(true, Ordering::Relaxed) {
            reply(self.answer.0, self.answer.1)
        } else {
            self.shelf.answer(request).await
        }
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn digitalocean_keeps_the_contract() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        ["vpcs", "subnets", "vpc_nat_gateways"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" })));
        ["vpcs", "vpc_peerings", "vpc_nat_gateways"].into_iter().for_each(|kind| objects.stock(kind, &format!("{kind}/other"), &json!({ "id": "other" })));
    });
    online(shelf, async |internet| {
        let team = &team()?;
        keep_the_contract(internet, team).await?;
        converge(internet, Arc::new(team.clone())).await?;
        gateways_keep_the_contract(internet, team, NonZero::new(1), &BTreeSet::new()).await
    })
}

#[test]
fn a_missing_machine_leaves_the_nat_route_in_place() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        ["vpcs", "subnets", "vpc_nat_gateways"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" })));
        objects.publish("routes", &json!({ "modifiable": true }));
    });
    online(shelf, async |_| {
        let account: Arc<dyn Networks> = Arc::new(team()?);
        let subnet = SubnetSpec {
            nat: Some(nat_spec(&*account)),
            machines: BTreeSet::from(["router".to_owned()]),
            routes: BTreeMap::from([("192.168.0.0/16".parse()?, Some("router".to_owned()))]),
            ..SubnetSpec::default()
        };
        let declared = subnet_topology(account, subnet)?("10.20.2.0/24")?;
        let observed = declared.reconcile(None, RECONCILE_TIMEOUT).await?;
        let gateway = observed.values().find(|found| found.observed.try_as_nat_gateway_ref().is_some()).ok_or("missing NAT gateway")?;
        let tables = observed.values().filter_map(|found| found.observed.try_as_route_table_ref());
        let routes = tables.flat_map(|table| &table.routes).map(|route| (route.destination, route.next_hop.clone())).collect_vec();
        let target = zirbana_virtual_networks::resources::NextHop::NatGateway(gateway.identity.id.clone());
        assert_eq!(routes, [("0.0.0.0/0".parse()?, Some(target))]);
        Ok(())
    })
}

#[test]
fn every_droplet_stands_behind_the_firewall_and_a_rule_for_one_opens_nothing_for_all() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        ["vpcs", "subnets"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" })));
        for (id, size) in [(8, "s-1vcpu-1gb"), (9, "gpu-h100x1-80gb")] {
            objects.stock("droplets", &format!("droplets/{id}"), &json!({ "id": id, "vpc_uuid": Uuid::from_u128(1), "size_slug": size, "tags": [] }));
        }
        let stated = |action: &str, port: &str| json!({ "action": action, "protocol": "tcp", "ports": port, "sources": { "addresses": ["0.0.0.0/0"] } });
        let one = json!({ "id": "one", "name": "one", "droplet_ids": [8], "inbound_rules": [stated("allow", "5432")] });
        let every = json!({ "id": "every", "name": "every", "tags": [format!("vpc:{}", Uuid::from_u128(1))], "inbound_rules": [stated("allow", "8080"), stated("deny", "25")] });
        [("firewalls/one", one), ("firewalls/every", every)].into_iter().for_each(|(place, held)| objects.stock("firewalls", place, &held));
    });
    online(shelf, async |_| {
        let team = team()?;
        let shared = rule(8080, "203.0.113.7/32")?;
        let declared = shop(Arc::new(team.clone()), &["10.20.0.0/16"])?(Some(&[rule(22, "203.0.113.7/32")?, shared]))?;
        let observed = declared.reconcile(None, RECONCILE_TIMEOUT).await?;
        let held = firewall(&observed)?;
        let told = (&held.unmanaged, held.undecoded.len());
        assert_eq!(told, (&BTreeSet::from([rule(8080, "0.0.0.0/0")?]), 2), "a rule for one Droplet is none of the network, and a denial of one port hides no other: {held:?}");
        team.client.delete(["firewalls", "every"]).await?;
        let changed = declared.observe(declared.keys()).await?;
        assert!(!firewall(&changed)?.admits(&shared), "opening SSH copied another owner's rule");
        for (query, kind) in [([].as_slice(), "a Droplet"), ([("type", "gpus")].as_slice(), "a GPU Droplet")] {
            let droplets = team.client.list::<Value>(["droplets"], query.iter().copied()).await?;
            let tagged = droplets.iter().filter(|droplet| droplet["tags"].as_array().is_some_and(|tags| tags.contains(&json!(format!("vpc:{}", Uuid::from_u128(1)))))).count();
            assert_eq!((droplets.len(), tagged), (1, 1), "{kind} of the network stands behind its firewall");
        }
        Ok(())
    })
}

#[test]
fn azure_keeps_the_contract() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        let place = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network/virtualnetworks/other";
        objects.stock("virtualNetworks", place, &json!({ "id": format!("/{place}"), "name": "other", "location": "westus", "etag": "1", "properties": { "resourceGuid": "other" } }));
        objects.publish("publicIPAddresses", &json!({ "properties": { "ipAddress": "203.0.113.9" } }));
    });
    online(shelf, async |internet| {
        let subscription = subscription()?;
        keep_the_contract(internet, &subscription).await?;
        gateways_keep_the_contract(internet, &subscription, None, &BTreeSet::new()).await?;
        converge(internet, Arc::new(subscription.clone())).await?;
        let left = subscription.resources::<Value>(azure::PUBLIC_ADDRESSES).map_ok(|native| native.id).try_collect::<BTreeSet<_>>().await?;
        let gateways = subscription.resources::<Value>(azure::ResourceType { name: "natGateways", ..azure::PUBLIC_ADDRESSES }).try_collect::<Vec<_>>().await?;
        let used = gateways.iter().filter_map(|native| native.properties.as_ref()?.get("publicIpAddresses")?.as_array()).flatten();
        let used = used.map(|held| Some(held.get("id")?.as_str()?.to_owned())).collect::<BTreeSet<_>>();
        assert_eq!(left, used, "a public IP address goes with the NAT gateway it was bought for");
        Ok(())
    })
}

#[test]
fn an_azure_subnet_leads_out_through_its_nat_gateway_and_keeps_its_firewall() -> Outcome {
    let shelf = Shelf::azure(|objects| objects.publish("publicIPAddresses", &json!({ "properties": { "ipAddress": "203.0.113.9" } })));
    online(shelf, async |_| {
        let networks: Arc<dyn Networks> = Arc::new(subscription()?);
        let shop = NetworkSpec { ingress: Some(BTreeSet::new()), ..spec("10.20.0.0/16")? };
        let prefix = "10.20.1.0/24".parse::<IpNet>()?;
        let declared = |nat| {
            let subnets = BTreeMap::from([(prefix, SubnetSpec { nat, ..SubnetSpec::default() })]);
            Topology::new([("shop".to_owned(), Arc::clone(&networks), NetworkSpec { subnets, ..shop.clone() })], BTreeMap::new())
        };
        let (translated, bare) = (declared(Some(NatSpec::default()))?, declared(None)?);
        let observed = translated.reconcile(None, RECONCILE_TIMEOUT).await?;
        let id = |part: Part| observed.get(&ResourceKey { part, network: "shop".to_owned() }).map(|found| found.identity.id.clone());
        let (subnet, gateway) = id(Part::Subnet(prefix)).zip(id(Part::NatGateway(prefix))).ok_or("the shop has no subnet or no NAT gateway")?;
        let url = Url::parse(&format!("https://management.azure.com{subnet}?api-version={}", azure::NETWORK_API))?;
        let held = async || {
            let native = subscription()?.client.resource::<Value>(&url).await?.and_then(|native| native.properties).ok_or("the subnet is gone")?;
            Ok::<_, Box<dyn Error>>(["natGateway", "networkSecurityGroup"].map(|field| Some(native.get(field)?.get("id")?.as_str()?.to_owned())))
        };
        let [attached, guard] = held().await?;
        assert_eq!((attached, guard.is_some()), (Some(gateway), true), "the subnet leads out through its gateway, behind its firewall");
        bare.reconcile(Some(&translated), RECONCILE_TIMEOUT).await?;
        assert_eq!(held().await?, [None, guard], "the subnet lets go of its gateway alone");
        Ok(())
    })
}

#[test]
fn google_keeps_the_contract() -> Outcome {
    let shelf = Shelf::google(|objects| {
        objects.stock(
            "networks",
            "compute/v1/projects/prod/global/networks/other",
            &json!({ "name": "other", "id": "7000", "selfLink": "https://www.googleapis.com/compute/v1/projects/prod/global/networks/other" }),
        );
        objects.stock("addresses", "compute/v1/projects/prod/regions/europe-west1/addresses/outward", &json!({ "name": "outward", "id": "7001", "address": "203.0.113.9" }));
    });
    online(shelf, async |internet| {
        let project = project()?;
        keep_the_contract(internet, &project).await?;
        gateways_keep_the_contract(internet, &project, None, &BTreeSet::from([Ipv4Addr::new(203, 0, 113, 9)])).await?;
        converge(internet, Arc::new(project)).await
    })
}

#[test]
fn digitalocean_tells_a_rule_that_somebody_else_denies() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| ["vpcs", "subnets"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" }))));
    online(shelf, async |internet| {
        let deny = async |network: &str| {
            let rules = DENIED.map(|(port, sources)| json!({ "action": "deny", "protocol": "tcp", "ports": port, "sources": { "addresses": sources } }));
            Ok(team()?.client.submit(Method::POST, ["firewalls"], Some(&json!({ "name": "by-hand", "tags": [format!("vpc:{network}")], "inbound_rules": rules }))).await?)
        };
        tells_a_denial(internet, Arc::new(team()?), deny).await
    })
}

#[test]
fn azure_tells_a_rule_that_somebody_else_denies() -> Outcome {
    online(Shelf::azure(|_| ()), async |internet| tells_a_denial(internet, Arc::new(subscription()?), async |_| rules_at_azure("Deny", 100, &DENIED).await).await)
}

#[test]
fn a_rule_azure_admits_stays_before_a_denial_when_another_opens() -> Outcome {
    online(Shelf::azure(|_| ()), async |internet| {
        let declared = shop(Arc::new(subscription()?), &["10.20.0.0/20"])?;
        let (ssh, web) = (rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?);
        for (held, port, added) in [(ssh, "22", web), (web, "443", ssh)] {
            internet.reset().await?;
            declared(Some(&[held]))?.reconcile(None, RECONCILE_TIMEOUT).await?;
            rules_at_azure("Deny", 101, &[(port, &["0.0.0.0/0"])]).await?;
            let observed = declared(Some(&[held, added]))?.reconcile(None, RECONCILE_TIMEOUT).await?;
            assert!(firewall(&observed)?.admits(&held), "{held} went behind a denial that stood after it: {observed:?}");
        }
        Ok(())
    })
}

#[rstest]
#[case::only_through_a_rule_that_closes("203.0.113.7", None)]
#[case::through_a_rule_that_stays("198.51.100.4", None)]
#[case::through_no_rule("192.0.2.1", None)]
#[case::through_the_rule_of_another_owner("203.0.113.7", Some("Allow"))]
#[case::behind_the_denial_of_another_owner("203.0.113.7", Some("Deny"))]
fn a_change_shuts_out_a_caller_who_enters_before_it_and_not_after(#[case] caller: IpAddr, #[case] by_hand: Option<&str>) -> Outcome {
    online(Shelf::azure(|_| ()), async |_| {
        let declared = shop(Arc::new(subscription()?), &["10.20.0.0/20"])?;
        let (kept, closing) = (rule(22, "198.51.100.0/24")?, rule(22, "203.0.113.0/28")?);
        let (former, next) = (declared(Some(&[kept, closing]))?, declared(Some(&[kept]))?);
        former.reconcile(None, RECONCILE_TIMEOUT).await?;
        if let Some(access) = by_hand {
            rules_at_azure(access, 100, &[("22", &["203.0.113.0/24"])]).await?;
        }
        let before = next.observe(next.keys()).await?;
        let access = next.internet_access("shop", &before, BTreeSet::from([kept])).ok_or("the network has no firewall")?;
        let after = next.reconcile(Some(&former), RECONCILE_TIMEOUT).await?;
        let login = IngressRule { protocol: Protocol::Tcp(22.into()), source: caller.into() };
        let is_shut_out = firewall(&before)?.admits(&login) && !firewall(&after)?.admits(&login);
        assert_eq!(access.shuts_out(caller, NonZero::new(22).ok_or("no port")?), is_shut_out);
        Ok(())
    })
}

#[test]
fn azure_leaves_shared_access_with_its_owner_when_opening_another_port() -> Outcome {
    online(Shelf::azure(|_| ()), async |internet| {
        let account = subscription()?;
        let declared = shop(Arc::new(account.clone()), &["10.20.0.0/20"])?;
        let initial = declared(Some(&[]))?.reconcile(None, RECONCILE_TIMEOUT).await?;
        let subnet = initial.values().find(|found| found.observed.try_as_subnet_ref().is_some()).ok_or("the network has no subnet")?;
        let before = Supplier::<Firewall>::list(&account).try_next().await?.ok_or("the network has no firewall")?;
        edit_azure_fixture(&subnet.identity.id, "networkSecurityGroup", |_| Value::Null).await?;
        edit_azure_rules(|_| {
            json!([{ "name": "office", "properties": {
            "priority": 150, "direction": "Inbound", "access": "Allow", "protocol": "Tcp", "sourceAddressPrefix": "203.0.113.0/24",
            "sourcePortRange": "*", "destinationAddressPrefix": "*", "destinationPortRange": "22"
        } }])
        })
        .await?;
        rules_at_azure("Deny", 101, &[("443", &["0.0.0.0/0"])]).await?;
        let (ssh, web) = (rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?);
        let wanted = FirewallRequest {
            owner: before.owning_request().ok_or("missing firewall owner")?,
            network: &before.identity.id,
            subnets: BTreeMap::new(),
            private: BTreeSet::new(),
            ingress: BTreeSet::from([ssh]),
            internet: false,
            closes: false,
        };
        internet.written();
        let pending = account.apply(&before, &wanted, Uuid::new_v4()).await?;
        assert_eq!((pending, internet.written()), (None, 0), "the office rule appeared after discovery and already covers SSH");
        let observed = declared(Some(&[ssh, web]))?.reconcile(None, RECONCILE_TIMEOUT).await?;
        let held = firewall(&observed)?;
        assert_eq!((held.admits(&ssh), &held.ingress), (true, &BTreeSet::from([web])));
        edit_azure_fixture(&subnet.identity.id, "networkSecurityGroup", |_| Value::Null).await?;
        let wanted = FirewallRequest { subnets: BTreeMap::from([("10.20.0.0/20".parse()?, subnet.identity.id.as_str())]), ..wanted };
        internet.written();
        drop(account.apply(&before, &wanted, Uuid::new_v4()).await?);
        let attached = Supplier::<Firewall>::list(&account).try_next().await?.ok_or("the network has no firewall")?;
        assert_eq!((attached.observed.covers(wanted.subnets.keys()), internet.written()), (true, 1), "the subnet lost its group after discovery");
        Ok(())
    })
}

#[test]
fn google_tells_a_rule_that_somebody_else_denies() -> Outcome {
    online(Shelf::google(|_| ()), async |internet| {
        let deny = async |network: &str| {
            for (port, sources) in DENIED {
                let denied = Denied::new().set_ip_protocol("tcp").set_ports([port]);
                let native = model::Firewall::new().set_network(network).set_priority(100).set_source_ranges(sources.iter().copied()).set_denied([denied]);
                native.insert(&project()?, Path { place: compute_engine::Location::Global, name: &format!("by-hand-{port}") }).await?;
            }
            Ok(())
        };
        tells_a_denial(internet, Arc::new(project()?), deny).await
    })
}

#[test]
fn google_tells_what_a_firewall_policy_decides_before_the_rules_of_the_network() -> Outcome {
    online(Shelf::google(|objects| govern(objects, "AFTER_CLASSIC_FIREWALL")), async |internet| {
        let declared = shop(Arc::new(project()?), &["10.20.0.0/20"])?;
        let [ssh, web, monitor, extra] = [rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?, rule(9100, "198.51.100.4/32")?, rule(8443, "0.0.0.0/0")?];
        let open = declared(Some(&[web, monitor, extra]))?;
        let observed = open.reconcile(None, RECONCILE_TIMEOUT).await?;
        let firewall = firewall(&observed)?;
        assert_eq!([ssh, web, monitor, extra].map(|rule| firewall.admits(&rule)), [false, true, true, true], "{firewall:?}");
        assert!(!firewall.ingress.contains(&monitor), "the policy of the organization admits this traffic already: {firewall:?}");
        refuses(internet, &declared(Some(&[ssh, web]))?, Some(&open), "deny by rule 3 of baseline: tcp 22 from 0.0.0.0/0").await
    })
}

#[rstest]
#[case::of_the_network(8443, "deny by rule 2 of team: tcp 8443 from 0.0.0.0/0")]
#[case::of_its_region(5432, "deny by rule 1 of edge: tcp 5432 from 0.0.0.0/0")]
fn a_policy_that_google_asks_before_the_rules_of_a_network_closes_them(#[case] port: u16, #[case] reason: &str) -> Outcome {
    online(Shelf::google(|objects| govern(objects, "BEFORE_CLASSIC_FIREWALL")), async |internet| {
        let declared = shop(Arc::new(project()?), &["10.20.0.0/20"])?;
        let closed = declared(Some(&[]))?;
        closed.reconcile(None, RECONCILE_TIMEOUT).await?;
        refuses(internet, &declared(Some(&[rule(port, "0.0.0.0/0")?]))?, Some(&closed), reason).await
    })
}

#[test]
fn an_azure_subnet_behind_another_group_is_refused_before_any_is_covered() -> Outcome {
    online(Shelf::azure(|_| ()), async |internet| {
        let declared = shop(Arc::new(subscription()?), &["10.20.1.0/24", "10.20.2.0/24"])?;
        let open = declared(None)?.reconcile(None, RECONCILE_TIMEOUT).await?;
        let last = open.values().rfind(|found| found.observed.try_as_subnet_ref().is_some()).ok_or("the network has no subnet")?;
        let group = "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Network/networkSecurityGroups/by-hand";
        edit_azure_fixture(group, "securityRules", |_| json!([])).await?;
        edit_azure_fixture(&last.identity.id, "networkSecurityGroup", |_| json!({ "id": group })).await?;
        refuses(internet, &declared(Some(&[]))?, None, "by-hand").await
    })
}

#[test]
fn a_subnet_that_somebody_uses_is_named_before_another_takes_its_range() -> Outcome {
    online(Shelf::azure(|_| ()), async |internet| {
        let declared = subnet_topology(Arc::new(subscription()?), SubnetSpec::default())?;
        let (former, moved) = (declared("10.20.2.0/24")?, declared("10.20.2.0/23")?);
        let key = ResourceKey { part: Part::Subnet("10.20.2.0/24".parse()?), network: "shop".to_owned() };
        let subnet = former.reconcile(None, RECONCILE_TIMEOUT).await?.remove(&key).ok_or("the network has no subnet")?.identity.id;
        let endpoint = "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Network/privateEndpoints/by-hand";
        edit_azure_fixture(&subnet, "privateEndpoints", |_| json!([{ "id": endpoint }])).await?;
        refuses(internet, &moved, Some(&former), "by-hand").await
    })
}

#[test]
fn a_network_stays_while_somebody_stands_in_its_default_subnet() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| ["vpcs", "subnets"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" }))));
    online(shelf, async |internet| {
        let team = team()?;
        let former = shop(Arc::new(team.clone()), &["10.20.1.0/24"])?(None)?;
        let settled = former.reconcile(None, RECONCILE_TIMEOUT).await?;
        let held = settled.values().find_map(|found| Some((&found.identity.id, found.observed.try_as_subnet_ref().filter(|subnet| subnet.default)?)));
        let (id, subnet) = held.ok_or("the network has no default subnet")?;
        team.client.submit(Method::POST, ["vpcs", &subnet.network, "subnets", id, "members"], Some(&json!({ "urn": "do:droplet:7" }))).await?;
        refuses(internet, &Topology::new([], BTreeMap::new())?, Some(&former), "machine 7").await
    })
}

#[test]
fn a_google_gateway_stands_in_the_region_of_its_subnet() -> Outcome {
    online(Shelf::google(|_| ()), async |_| {
        let subnet = SubnetSpec { location: Some("us-central1".to_owned()), nat: Some(NatSpec::default()), ..SubnetSpec::default() };
        let declared = subnet_topology(Arc::new(project()?), subnet)?("10.20.2.0/24")?;
        let settled = declared.reconcile(None, RECONCILE_TIMEOUT).await?;
        assert_eq!(declared.changes("shop", &settled)?, [], "a gateway outside the region of the account is read as its subnet is");
        Ok(())
    })
}

#[rstest]
#[case::for_the_network_alone(Ipv6Access::Internal)]
#[case::for_everybody(Ipv6Access::External)]
fn a_google_subnet_takes_an_ipv6_range_later_and_never_gives_it_back(#[case] access: Ipv6Access) -> Outcome {
    online(Shelf::google(|objects| objects.publish("networks", &json!({ "internalIpv6Range": "fd20:1:2::/48" }))), async |internet| {
        let networks: Arc<dyn Networks> = Arc::new(project()?);
        let prefix = "10.20.1.0/24".parse::<IpNet>()?;
        let shop = NetworkSpec { ipv6: true, ingress: Some(BTreeSet::new()), ..spec("10.20.0.0/16")? };
        let declared = |ipv6| {
            let subnets = BTreeMap::from([(prefix, SubnetSpec { ipv6, ..SubnetSpec::default() })]);
            Topology::new([("shop".to_owned(), Arc::clone(&networks), NetworkSpec { subnets, ..shop.clone() })], BTreeMap::new())
        };
        let (plain, dual) = (declared(None)?, declared(Some(access))?);
        plain.reconcile(None, RECONCILE_TIMEOUT).await?;
        let observed = dual.reconcile(Some(&plain), RECONCILE_TIMEOUT).await?;
        let subnet = observed.values().find_map(|found| found.observed.try_as_subnet_ref()).ok_or("the network has no subnet")?;
        assert_eq!((subnet.ipv6, dual.changes("shop", &observed)?), (Some(access), Vec::new()));
        let inside = IngressRule { protocol: Protocol::Any, source: "fd20::/20".parse()? };
        assert_eq!(firewall(&observed)?.admits(&inside), access == Ipv6Access::Internal, "machines reach each other at the addresses that stay inside");
        internet.written();
        let refusal = plain.reconcile(Some(&dual), RECONCILE_TIMEOUT).await.err().and_then(|error| error.refusal());
        assert_matches!((refusal, internet.written()), (Some(Refusal::Unsupported(_)), 0));
        Ok(())
    })
}

#[test]
fn a_network_waits_for_the_work_a_provider_still_does_on_it() -> Outcome {
    let settles = async |networks: Arc<dyn Networks>| {
        let specs = [("shop", NetworkSpec { peers: BTreeSet::from(["warehouse".to_owned()]), ..spec("10.20.0.0/16")? }), ("warehouse", spec("10.30.0.0/16")?)];
        let declared = Topology::new(specs.map(|(name, spec)| (name.to_owned(), Arc::clone(&networks), spec)), BTreeMap::new())?;
        declared.reconcile(None, RECONCILE_TIMEOUT).await?;
        Topology::new([], BTreeMap::new())?.reconcile(Some(&declared), RECONCILE_TIMEOUT).await?;
        Ok(())
    };
    let in_progress = r#"{"error":{"code":400,"message":"There is a peering operation in progress on the local or peer network. Try again later."}}"#;
    let google = Busy { shelf: Shelf::google(|_| ()), call: (Method::POST, "addPeering"), answer: (StatusCode::BAD_REQUEST, in_progress), is_met: AtomicBool::new(false) };
    online(google, async |_| settles(Arc::new(project()?)).await)?;
    let shelf = Shelf::digitalocean(|objects| ["vpcs", "subnets"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" }))));
    let occupied = r#"{"id":"forbidden","message":"Can not delete VPC with members"}"#;
    let digitalocean = Busy { shelf, call: (Method::DELETE, "/v2/vpcs/"), answer: (StatusCode::FORBIDDEN, occupied), is_met: AtomicBool::new(false) };
    online(digitalocean, async |_| settles(Arc::new(team()?)).await)
}
