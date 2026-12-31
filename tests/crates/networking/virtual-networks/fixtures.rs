use core::{future::ready, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::{error::Report, sync::Arc};

use futures::{FutureExt, TryStreamExt, future::BoxFuture};
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Identity, Location, Provider, ProviderError, Scope, Supplier};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Objects, Outcome, Reply, Request, Shelf, accounts, converges, online, reply};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{ExplicitRoutes, Firewall, IngressRule, Ipv6Access, Machine, Network, NetworkCapabilities, NextHop, Protocol, Reach, Resource};
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Observed, Part, ResourceKey, SubnetSpec, Topology};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Account {
    pub(crate) networks: fn() -> Outcome<Arc<dyn Networks>>,
    pub(crate) shelf: fn() -> Shelf,
    pub(crate) machines: fn() -> BTreeMap<String, Machine>,
    pub(crate) interposed: for<'call> fn(&'call Arc<Shelf>, &'call Request<Bytes>) -> Option<BoxFuture<'call, Reply>>,
}

impl Account {
    pub(crate) fn opened(self, case: impl AsyncFnOnce(&World<'_>) -> Outcome) -> Outcome {
        let shelf = Arc::new((self.shelf)());
        online(Arc::clone(&shelf).interposed(1, self.interposed), async |internet| {
            let world = World { internet, networks: (self.networks)()?, machines: (self.machines)(), before: shelf.change(|objects| objects.counts()), shelf };
            case(&world).await
        })
    }
}

pub(crate) struct World<'internet> {
    pub(crate) internet: &'internet Internet,
    pub(crate) networks: Arc<dyn Networks>,
    machines: BTreeMap<String, Machine>,
    before: HashMap<String, usize>,
    pub(crate) shelf: Arc<Shelf>,
}

impl World<'_> {
    pub(crate) fn shop(&self) -> Outcome<NetworkSpec> {
        let shop = opening(&spec("10.20.0.0/16", &["10.20.1.0/24"])?, &[rule(443, "0.0.0.0/0")?, rule(22, "203.0.113.7/32")?]);
        let way_out = SubnetSpec { nat: Some(outward(&*self.networks)), ..SubnetSpec::default() };
        Ok(NetworkSpec { peers: BTreeSet::from(["warehouse".to_owned()]), ..with_subnet(&shop, "10.20.2.0/24", way_out)? })
    }

    pub(crate) fn declare(&self, name: &str, shop: Option<NetworkSpec>) -> Outcome<Topology> {
        let warehouse = spec("10.30.0.0/16", &["10.30.1.0/24"])?;
        let networks = shop.map(|shop| [(name, shop), ("warehouse", warehouse)]).into_iter().flatten();
        Ok(Topology::new(networks.map(|(name, spec)| (name.to_owned(), Arc::clone(&self.networks), spec)), self.machines.clone())?)
    }

    fn capabilities(&self) -> NetworkCapabilities { Supplier::<Network>::capabilities(&*self.networks) }

    pub(crate) async fn reaches(&self, [former, next]: [Option<NetworkSpec>; 2], by_hand: impl Fn(&mut Objects, &str)) -> Outcome {
        let ssh = rule(22, "203.0.113.7/32")?;
        let admits = |rules: Option<&BTreeSet<IngressRule>>| rules.is_some_and(|rules| rules.iter().any(|rule| rule.covers(&ssh)));
        let [held, stated] = [&former, &next].map(|shop| shop.as_ref()?.ingress.as_ref());
        let is_open = former.is_some() && held.is_none() && self.capabilities().firewall.denies_unlisted;
        let keeps_operators = admits(stated) && (is_open || admits(held));
        let closes = held.zip(stated).is_some_and(|(held, stated)| !held.is_subset(stated));
        let has_routes = former.iter().flat_map(|shop| shop.subnets.values()).any(|subnet| !subnet.routes.is_empty());
        let empty = former.clone().map(|shop| each_subnet(shop, |subnet| SubnetSpec { routes: BTreeMap::new(), ..subnet }));
        let (empty, earlier, declared) = (self.declare("stall", empty)?, self.declare("stall", former)?, self.declare("shop", next)?);

        let built = async || {
            let observed = empty.reconcile(None, WITHIN).await?;
            let network = observed.iter().find(|(key, _)| key.part == Part::Network && key.network == "stall");
            network.into_iter().for_each(|(_, network)| self.shelf.change(|objects| by_hand(objects, &network.identity.id)));
            if has_routes {
                earlier.reconcile(Some(&empty), WITHIN).await?;
            }
            let planned = declared.changes("shop", &declared.observe(declared.keys()).await?)?;
            assert_eq!(planned.iter().any(|(key, _)| key.part == Part::Ingress), closes, "the plan closes what nobody declares any more, and names that alone: {planned:?}");
            Ok(())
        };
        let run = async |(): &()| {
            let owned = self.networks.discover().try_filter(|found| ready(found.owner.is_some())).map_ok(|found| found.observed).try_collect::<Vec<_>>().await?;
            let ranges = owned.iter().filter_map(Resource::try_as_subnet_ref).flat_map(|subnet| &subnet.prefixes);
            let shared = ranges.array_combinations().filter(|[one, other]| one.contains(*other) || other.contains(*one)).collect_vec();
            let is_guarding = |firewall: &&Firewall| !firewall.exposes_machines && firewall.subnets.as_ref().is_none_or(|behind| !behind.is_empty());
            let closed = owned.iter().filter_map(Resource::try_as_firewall_ref).filter(is_guarding).filter(|firewall| keeps_operators && !firewall.admits(&ssh)).collect_vec();
            (shared.is_empty() && closed.is_empty()).ok_or_else(|| format!("subnets share {shared:?}, or operators are shut out by {closed:?}"))?;
            Ok(declared.reconcile(Some(&earlier), WITHIN).await.map(drop)?)
        };
        converges(self.internet, built, run, async |(): &()| self.ends(&declared, &earlier).await).await
    }

    pub(crate) async fn ends(&self, declared: &Topology, former: &Topology) -> Outcome<HashMap<String, usize>> {
        let (shop, capabilities, counts) = (declared.spec("shop"), self.capabilities(), self.shelf.change(|objects| objects.counts()));
        assert!(shop.is_some() || counts == self.before, "what stood before the networks is left: {counts:?}");
        let observed = declared.observe(declared.keys().into_iter().chain([key(Part::Firewall)])).await?;
        for network in ["shop", "warehouse"] {
            assert_eq!(declared.changes(network, &observed)?, [], "a settled {network} needs no change");
        }
        assert_eq!(declared.removals(former, &observed).await?, Observed::default(), "nothing is left that nobody declares");

        // --- [INGRESS]

        let subnets = || shop.into_iter().flat_map(|shop| &shop.subnets);
        let is_numbered = subnets().any(|(_, subnet)| subnet.ipv6 == Some(Ipv6Access::Internal));
        let inside = [("10.20.0.0/16", capabilities.admits < Reach::Network), ("10.30.0.0/16", capabilities.admits < Reach::Peers), ("fd20::/20", is_numbered)];
        let inside = inside.into_iter().filter(|(_, is_missing)| shop.is_some() && *is_missing).map(|(range, _)| Ok(IngressRule { protocol: Protocol::Any, source: range.parse()? }));
        let (inside, rules) = (inside.collect::<Outcome<BTreeSet<_>>>()?, shop.and_then(|shop| shop.ingress.clone()).unwrap_or_default());
        let firewall = observed.get(&key(Part::Firewall)).and_then(|found| found.observed.try_as_firewall_ref());
        let is_open = |rule: &IngressRule| firewall.is_some_and(|firewall| firewall.admits(rule) || inside.contains(rule) && firewall.ingress.contains(rule));
        let closed = rules.union(&inside).filter(|rule| !is_open(rule)).collect_vec();
        let beyond = firewall.into_iter().flat_map(|firewall| &firewall.ingress).filter(|rule| !rules.contains(*rule) && !inside.contains(*rule)).collect_vec();
        assert_eq!((closed, beyond), (Vec::new(), Vec::new()), "the firewall opens what is declared, and the machines inside reach each other: {firewall:?}");

        // --- [EGRESS]

        let gateways = |counts: &HashMap<String, usize>| ["natgateways", "routers", "vpc_nat_gateways"].iter().filter_map(|kind| counts.get(*kind)).sum::<usize>();
        let translated = subnets().filter(|(_, subnet)| subnet.nat.is_some()).map(|(prefix, _)| *prefix).collect_vec();
        assert_eq!(gateways(&counts) - gateways(&self.before), translated.len(), "each declared gateway is ordered once: {counts:?}");
        for prefix in translated.into_iter().filter(|_| capabilities.explicit_routes >= ExplicitRoutes::NatGateways) {
            assert_eq!(ways_out(&observed, prefix), [("0.0.0.0/0".to_owned(), true)], "{prefix} leads out through its gateway");
        }

        // --- [ROUTES]

        let led = subnets().flat_map(|(prefix, subnet)| subnet.routes.iter().map(move |(destination, machine)| (*prefix, *destination, machine.as_deref().unwrap_or_default())));
        let led = led.filter(|(.., machine)| self.machines.contains_key(*machine)).collect_vec();
        for &(prefix, destination, machine) in &led {
            let hop = observed.get(&key(Part::RouteTable(prefix))).and_then(|found| found.observed.try_as_route_table_ref()?.at(destination)?.next_hop.as_ref());
            let forwarding = observed.get(&key(Part::IpForwarding(machine.to_owned()))).and_then(|found| found.observed.try_as_ip_forwarding_ref());
            assert!(forwarding.is_some_and(|forwarding| hop.is_some_and(|hop| forwarding.next_hops.contains(hop))), "{prefix} reaches {destination} through {machine}: {observed:?}");
        }
        let is_forwarding = |card: &Value| ["/properties/enableIPForwarding", "/canIpForward"].iter().any(|setting| card.pointer(setting) == Some(&Value::Bool(true)));
        let cards = [format!("{MICROSOFT_NETWORK}/networkinterfaces"), GOOGLE_MACHINES.to_owned()];
        let forwarding = self.shelf.change(|objects| cards.iter().flat_map(|cards| objects.rows(cards)).filter(|(_, card)| is_forwarding(card)).count());
        assert_eq!(forwarding, led.iter().map(|(.., machine)| machine).unique().count(), "a machine forwards while a route leads through it, and no longer");
        Ok(counts)
    }

    pub(crate) async fn refuses(&self, declared: &Topology, previous: Option<&Topology>, names: &[&str]) -> Outcome {
        self.internet.written();
        let refused = Report::new(declared.reconcile(previous, WITHIN).await.err().ok_or("a run settled what somebody else decides")?).to_string();
        assert!(names.iter().all(|name| refused.contains(name)), "the refusal names {names:?}: {refused}");
        assert_eq!(self.internet.written(), 0, "nothing is written before the refusal");
        Ok(())
    }
}

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const WITHIN: Duration = Duration::from_mins(5);

pub(crate) const MICROSOFT_NETWORK: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network";

pub(crate) const GOOGLE_MACHINES: &str = "compute/v1/projects/prod/zones/europe-west1-b/instances";

pub(crate) const MACHINE_OWNER: Uuid = Uuid::from_u128(9);

pub(crate) const MACHINE_NUMBER: &str = "7006";

pub(crate) const AZURE: Account = Account {
    networks: azure,
    shelf: || Shelf::azure(|objects| objects.stock(&format!("{MICROSOFT_NETWORK}/virtualnetworks/other"), &json!({ "location": "westus", "properties": { "resourceGuid": "other" } }))),
    machines: || machines(|name| (format!("/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/virtualMachines/{name}"), None)),
    interposed: |_, _| None,
};

pub(crate) const DIGITALOCEAN: Account = Account {
    networks: digitalocean,
    shelf: || Shelf::digitalocean(|objects| ["vpcs", "vpc_peerings", "vpc_nat_gateways"].iter().for_each(|kind| objects.stock(&format!("{kind}/other"), &json!({ "region": "fra1" })))),
    machines: BTreeMap::new,
    interposed: |_, request| {
        let is_removal = *request.method() == Method::DELETE && request.uri().path().rsplit('/').nth(1) == Some("vpcs");
        is_removal.then(|| ready(reply(StatusCode::FORBIDDEN, r#"{"id":"forbidden","message":"Can not delete VPC with members"}"#)).boxed())
    },
};

pub(crate) const GOOGLE: Account = Account {
    networks: google,
    shelf: || {
        Shelf::google(|objects| {
            objects.stock("compute/v1/projects/prod/global/networks/other", &json!({ "id": "7000" }));
            objects.stock("compute/v1/projects/prod/regions/europe-west1/addresses/outward", &json!({ "id": "7001" }));
        })
    },
    machines: || machines(|name| (name.to_owned(), Some("europe-west1-b".to_owned()))),
    interposed: |_, request| {
        const BUSY: &str = r#"{"error":{"code":400,"message":"There is a peering operation in progress on the local or peer network. Try again later."}}"#;
        request.uri().path().ends_with("/addPeering").then(|| ready(reply(StatusCode::BAD_REQUEST, BUSY)).boxed())
    },
};

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [ACCOUNTS]

pub(crate) fn azure() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(accounts::azure(Some("shop"), Some("westus"))?)) }

pub(crate) fn digitalocean() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(accounts::digitalocean(Some("fra1"))?)) }

pub(crate) fn google() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(accounts::google("prod", Location { region: Some("europe-west1".to_owned()), zone: None })?)) }

fn machines(place: impl Fn(&str) -> (String, Option<String>)) -> BTreeMap<String, Machine> {
    let known = ["router", "web"].map(|name| {
        let (id, zone) = place(name);
        (name.to_owned(), Machine { identity: Identity { id, immutable: MACHINE_NUMBER.to_owned() }, owner: Some(MACHINE_OWNER), zone })
    });
    known.into()
}

// --- [DECLARATIONS]

pub(crate) fn rule(port: u16, source: &str) -> Outcome<IngressRule> { Ok(IngressRule { protocol: Protocol::Tcp(port.into()), source: source.parse()? }) }

pub(crate) fn outward(networks: &dyn Networks) -> NatSpec { NatSpec { size: (Scope::provider(networks) == Provider::Digitalocean).then_some(NonZero::<u64>::MIN), ..NatSpec::default() } }

pub(crate) fn spec(range: &str, subnets: &[&str]) -> Outcome<NetworkSpec> {
    let subnets = subnets.iter().map(|range| Ok((range.parse::<IpNet>()?, SubnetSpec::default()))).collect::<Result<BTreeMap<_, _>, ipnet::AddrParseError>>()?;
    Ok(NetworkSpec { owner: Uuid::new_v5(&Uuid::NAMESPACE_URL, range.as_bytes()), prefixes: BTreeSet::from([range.parse()?]), subnets, .. })
}

pub(crate) fn with_subnet(network: &NetworkSpec, range: &str, subnet: SubnetSpec) -> Outcome<NetworkSpec> {
    let mut network = network.clone();
    network.subnets.insert(range.parse()?, subnet);
    Ok(network)
}

pub(crate) fn each_subnet(network: NetworkSpec, change: impl Fn(SubnetSpec) -> SubnetSpec) -> NetworkSpec {
    NetworkSpec { subnets: network.subnets.into_iter().map(|(range, subnet)| (range, change(subnet))).collect(), ..network }
}

pub(crate) fn routed(shop: &NetworkSpec) -> Outcome<NetworkSpec> {
    let machines = |name: &str| BTreeSet::from([name.to_owned()]);
    let (routes, nat) = (BTreeMap::from([("192.168.0.0/16".parse::<IpNet>()?, Some("router".to_owned()))]), shop.subnets.values().find_map(|subnet| subnet.nat.clone()));
    let behind = with_subnet(shop, "10.20.2.0/24", SubnetSpec { machines: machines("web"), routes, nat, ..SubnetSpec::default() })?;
    with_subnet(&behind, "10.20.1.0/24", SubnetSpec { machines: machines("router"), ..SubnetSpec::default() })
}

pub(crate) fn opening(network: &NetworkSpec, rules: &[IngressRule]) -> NetworkSpec { NetworkSpec { ingress: Some(rules.iter().copied().collect()), ..network.clone() } }

pub(crate) fn topology<'name>(networks: &Arc<dyn Networks>, specs: impl IntoIterator<Item = (&'name str, NetworkSpec)>) -> Result<Topology, ProviderError> {
    Topology::new(specs.into_iter().map(|(name, spec)| (name.to_owned(), Arc::clone(networks), spec)), BTreeMap::new())
}

pub(crate) fn key(part: Part) -> ResourceKey { ResourceKey { part, network: "shop".to_owned() } }

// --- [OBSERVATIONS]

pub(crate) fn ways_out(observed: &Observed, subnet: IpNet) -> Vec<(String, bool)> {
    let gateway = observed.get(&key(Part::NatGateway(subnet))).map(|found| NextHop::NatGateway(found.identity.id.clone()));
    let table = observed.get(&key(Part::RouteTable(subnet))).and_then(|found| found.observed.try_as_route_table_ref());
    table.into_iter().flat_map(|table| &table.routes).map(|route| (route.destination.to_string(), route.next_hop.is_some() && route.next_hop == gateway)).collect()
}
