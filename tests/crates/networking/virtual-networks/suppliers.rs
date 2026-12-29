use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use core::{error::Error, mem::discriminant, net::Ipv4Addr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, sync::Arc};

use async_trait::async_trait;
use futures::TryStreamExt;
use google_cloud_compute_v1::{model, model::firewall::Denied};
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::{Method, StatusCode, Url};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{self, Native, Path};
use zirbana_accounts::{Location, Observation, Provider, ProviderError, Scope, Supplier, azure, digitalocean, google, http};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Loss, Outcome, Reply, Request, Shelf, bought, converges, google_key, keeps_the_contract, online, reply, swept};
use zirbana_faults::{Fault, Line};
use zirbana_virtual_networks::resources::{
    Firewall, FirewallRequest, IngressRule, NatGateway, NatGatewayRequest, Network, NetworkRanges, Peering, PeeringRequest, Ports, Protocol, Reach, Subnet, SubnetRequest, TimeoutSeconds,
};
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Observed, Part, ResourceKey, Source, SubnetSpec};
use zirbana_virtual_networks::{Networks, Topology};

// --- [FIXTURES] ------------------------------------------------------------------------

const RECONCILE_TIMEOUT: Duration = Duration::from_mins(5);
const DENIED: [(&str, &[&str]); 4] = [("22", &["0.0.0.0/1", "128.0.0.0/1"]), ("443", &["198.51.100.9/32"]), ("8000-8050", &["0.0.0.0/0"]), ("8051-8100", &["0.0.0.0/0"])];

fn spec(range: &str) -> Outcome<NetworkSpec> {
    Ok(NetworkSpec { owner: Uuid::new_v4(), source: Source::Create, prefixes: BTreeSet::from([range.parse()?]), ipv6: false, subnets: BTreeMap::new(), peers: BTreeSet::new(), ingress: None })
}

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

fn team() -> Outcome<digitalocean::Team> { Ok(digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()))) }

fn subscription() -> Outcome<azure::Subscription> {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } })
}

fn project() -> Outcome<google::Project> {
    let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
    Ok(google::Project { client, id: "shop".to_owned(), location: Location { region: Some("europe-west1".to_owned()), zone: None } })
}

fn nat_spec(networks: &dyn Networks) -> NatSpec { NatSpec { size: (Scope::provider(networks) == Provider::Digitalocean).then_some(NonZero::<u64>::MIN), ..NatSpec::default() } }

async fn network(networks: &dyn Networks, range: &str) -> Outcome<Observation<Network>> { bought::<Network>(networks, &spec(range)?, Uuid::new_v4()).await }

async fn keep_the_contract(internet: &Internet, networks: &dyn Networks) -> Outcome {
    let prefix = "10.20.1.0/24".parse::<IpNet>()?;
    keeps_the_contract::<Network, _>(internet, networks, async || spec("10.20.0.0/16"), |spec| spec).await?;
    keeps_the_contract::<Subnet, _>(internet, networks, async || network(networks, "10.20.0.0/16").await, |held| SubnetRequest { network: &held.identity.id, prefix, ipv6: false, location: None })
        .await?;
    let ends = async || Ok((network(networks, "10.20.0.0/16").await?, network(networks, "10.30.0.0/16").await?));
    keeps_the_contract::<Peering, _>(internet, networks, ends, |(near, far)| PeeringRequest { network: &near.identity.id, remote: &far.identity.id, peer: &far.observed, accepts: false }).await
}

async fn gateways_keep_the_contract(internet: &Internet, networks: &dyn Networks, size: Option<NonZero<u64>>, addresses: &BTreeSet<Ipv4Addr>) -> Outcome {
    let place = async || {
        let network = network(networks, "10.20.0.0/16").await?;
        let subnet = bought::<Subnet>(networks, SubnetRequest { network: &network.identity.id, prefix: "10.20.1.0/24".parse()?, ipv6: false, location: None }, Uuid::new_v4()).await?;
        Ok((network, subnet, addresses.clone()))
    };
    let timeouts = TimeoutSeconds::default();
    keeps_the_contract::<NatGateway, _>(internet, networks, place, |(network, subnet, held)| NatGatewayRequest {
        network: &network.identity.id,
        subnet: &subnet.identity.id,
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
    let stays_reachable = async |line: &Arc<Line>| {
        internet.reset().await?;
        settle(&bare, None).await?;
        let cut = internet.losing_writes(line, Loss::Closed, settle(&declared, Some(&bare))).await;
        let owned = networks.discover().try_collect::<Vec<_>>().await?.into_iter().filter(|found| found.owner.is_some()).filter_map(|found| found.observed.try_as_firewall());
        let closed = owned.filter(|firewall| !firewall.exposes_machines && firewall.subnets.as_ref().is_none_or(|behind| !behind.is_empty()) && !firewall.admits(&ssh)).collect::<Vec<_>>();
        assert_eq!(closed, [], "{line}: a firewall stands in front of machines before it admits their operators, after {:?}", cut.err());
        Ok(())
    };
    if Scope::provider(&*networks) != Provider::Google {
        swept(Fault::Unanswered, stays_reachable).await?;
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
    let renamed = specs.clone().map(|(name, spec)| (format!("old {name}"), Arc::clone(&networks), NetworkSpec { peers: spec.peers.iter().map(|peer| format!("old {peer}")).collect(), ..spec }));
    let renamed = Topology::new(renamed, BTreeMap::new())?;
    settle(&renamed, None).await?;
    internet.written();
    settle(&declared, Some(&renamed)).await?;
    assert_eq!(internet.written(), 0, "a network keeps its owner under another name, and nothing of it is written or removed");
    built().await?;
    let key = ResourceKey { part: Part::Network, network: "shop".to_owned() };
    let shop_id = declared.observe(declared.keys()).await?.get(&key).ok_or("the shop has no network")?.identity.id.clone();
    let by_hand = bought::<Subnet>(&*networks, SubnetRequest { network: &shop_id, prefix: "10.20.9.0/24".parse()?, ipv6: false, location: None }, Uuid::new_v4()).await?;
    internet.written();
    let kept = settle(&nothing, Some(&declared)).await;
    assert!(kept.is_err_and(|error| error.to_string().contains(&by_hand.identity.id)), "the refusal names what somebody else made inside the network");
    assert_eq!(
        (internet.written(), networks.contents(&shop_id).await?.iter().any(|found| found.identity == by_hand.identity)),
        (0, true),
        "nothing goes while the network holds what somebody else made"
    );
    internet.reset().await?;
    converges(internet, built, async |()| Ok(settle(&nothing, Some(&declared)).await.map(drop)?), async |()| held().await).await?;
    moves_a_range(internet, Arc::clone(&networks)).await
}

async fn moves_a_range(internet: &Internet, networks: Arc<dyn Networks>) -> Outcome {
    let declared = subnet_topology(Arc::clone(&networks), SubnetSpec { nat: Some(nat_spec(&*networks)), ..SubnetSpec::default() })?;
    let (former, moved, ssh) = (declared("10.20.2.0/24")?, declared("10.20.2.0/23")?, rule(22, "203.0.113.7/32")?);
    let gives_way = async |line: &Arc<Line>| {
        internet.reset().await?;
        former.reconcile(None, RECONCILE_TIMEOUT).await?;
        let leaving = moved.removals(&former, &moved.observe(moved.keys()).await?).await?;
        assert!(leaving.keys().any(|key| key.to_string() == "subnet 10.20.2.0/24 of shop"), "the plan names the subnet that leaves: {leaving:?}");
        let cut = internet.losing_writes(line, Loss::Closed, moved.reconcile(Some(&former), RECONCILE_TIMEOUT)).await;
        let held = networks.discover().try_filter(|found| core::future::ready(found.owner.is_some())).map_ok(|found| found.observed).try_collect::<Vec<_>>().await?;
        let ranges = held.iter().filter_map(|held| held.try_as_subnet_ref()).flat_map(|subnet| &subnet.prefixes);
        let shared = ranges.array_combinations().filter(|[one, other]| one.contains(*other) || other.contains(*one)).collect::<Vec<_>>();
        let closed = held.iter().filter_map(|held| held.try_as_firewall_ref()).filter(|firewall| !firewall.admits(&ssh)).collect::<Vec<_>>();
        assert_eq!((shared, closed), (Vec::new(), Vec::new()), "{line}: subnets share a range, or operators are shut out, after {:?}", cut.err());
        let settled = moved.reconcile(Some(&former), RECONCILE_TIMEOUT).await?;
        let left = moved.removals(&former, &settled).await?;
        assert_eq!((moved.changes("shop", &settled)?, left), (Vec::new(), Observed::default()), "{line}: the next run finishes the move");
        Ok(())
    };
    swept(Fault::Unanswered, gives_way).await
}

async fn tells_a_denial(internet: &Internet, networks: Arc<dyn Networks>, deny: impl AsyncFn(&str) -> Outcome) -> Outcome {
    let (ssh, web) = (rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?);
    let [range, longer] = [Ports::new(8000, 8100)?, Ports::new(8000, 8101)?].map(|ports| IngressRule { protocol: Protocol::Tcp(ports), ..web });
    let declared = shop(networks, &["10.20.0.0/20"])?;
    let (both, narrowed) = (declared(Some(&[ssh, web, range, longer]))?, declared(Some(&[web, longer]))?);
    let settled = both.reconcile(None, RECONCILE_TIMEOUT).await?;
    deny(&settled.values().find(|found| found.observed.try_as_network_ref().is_some()).ok_or("the shop has no network")?.identity.id).await?;
    let observed = both.observe(both.keys()).await?;
    let held = firewall(&observed)?;
    assert_eq!(
        [ssh, web, range, longer].map(|rule| held.admits(&rule)),
        [false, true, false, true],
        "a rule is shut out by denials that cover it together, and not by those that leave a part: {held:?}"
    );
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
    Ok(account.client.change(azure_core::http::Method::Put, &url, None, Uuid::new_v4(), Some(&native)).await.map(drop)?)
}

async fn edit_azure_rules(change: impl FnOnce(Value) -> Value) -> Outcome {
    let groups = subscription()?.resources::<Value>(azure::ResourceType { namespace: "Microsoft.Network", name: "networkSecurityGroups", version: azure::NETWORK_API }).try_collect::<Vec<_>>().await?;
    let group = groups.iter().find_map(|group| group.id.as_deref()).ok_or("no group stands in front of the network")?;
    edit_azure_fixture(group, "securityRules", change).await
}

async fn deny_at_azure(first: u64, denied: &[(&str, &[&str])]) -> Outcome {
    let denials = (first..).zip(denied).map(|(priority, (port, sources))| {
        json!({ "name": format!("by-hand-{port}"), "properties": {
            "priority": priority, "direction": "Inbound", "access": "Deny", "protocol": "Tcp", "sourceAddressPrefixes": sources, "sourcePortRange": "*",
            "destinationAddressPrefix": "*", "destinationPortRange": port
        } })
    });
    let behind = |mut rules: Value| {
        let priorities = rules.as_array_mut().into_iter().flatten().filter_map(|rule| rule.pointer_mut("/properties/priority"));
        priorities.filter(|priority| priority.as_u64() >= Some(first)).for_each(|priority| *priority = json!(priority.as_u64().map(|held| held + 100)));
        rules.as_array().into_iter().flatten().cloned().chain(denials).collect()
    };
    edit_azure_rules(behind).await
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
fn an_empty_address_space_still_needs_the_declared_blocks_where_networks_hold_them() -> Outcome {
    let wanted = spec("10.20.0.0/16")?;
    let observed = Network::default();
    let covered = [NetworkRanges::Declared, NetworkRanges::Single, NetworkRanges::OfSubnets].map(|ranges| observed.covers(&wanted.prefixes, wanted.ipv6, ranges));
    assert_eq!(covered, [false, false, true]);
    Ok(())
}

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
            "compute/v1/projects/shop/global/networks/other",
            &json!({ "name": "other", "id": "7000", "selfLink": "https://www.googleapis.com/compute/v1/projects/shop/global/networks/other" }),
        );
        objects.stock("addresses", "compute/v1/projects/shop/regions/europe-west1/addresses/outward", &json!({ "name": "outward", "id": "7001", "address": "203.0.113.9" }));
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
    online(Shelf::azure(|_| ()), async |internet| tells_a_denial(internet, Arc::new(subscription()?), async |_| deny_at_azure(100, &DENIED).await).await)
}

#[test]
fn a_rule_azure_admits_stays_before_a_denial_when_another_opens() -> Outcome {
    online(Shelf::azure(|_| ()), async |internet| {
        let declared = shop(Arc::new(subscription()?), &["10.20.0.0/20"])?;
        let (ssh, web) = (rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?);
        for (held, port, added) in [(ssh, "22", web), (web, "443", ssh)] {
            internet.reset().await?;
            declared(Some(&[held]))?.reconcile(None, RECONCILE_TIMEOUT).await?;
            deny_at_azure(101, &[(port, &["0.0.0.0/0"])]).await?;
            let observed = declared(Some(&[held, added]))?.reconcile(None, RECONCILE_TIMEOUT).await?;
            assert!(firewall(&observed)?.admits(&held), "{held} went behind a denial that stood after it: {observed:?}");
        }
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
        deny_at_azure(101, &[("443", &["0.0.0.0/0"])]).await?;
        let (ssh, web) = (rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?);
        let wanted = FirewallRequest {
            owner: before.owning_request().ok_or("missing firewall owner")?,
            network: &before.identity.id,
            subnets: BTreeMap::new(),
            private: BTreeSet::new(),
            ingress: BTreeSet::from([ssh]),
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
