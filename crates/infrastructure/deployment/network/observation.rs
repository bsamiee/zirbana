use core::fmt;
use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::join_all;
use futures::{StreamExt, stream};
use ipnet::IpNet;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::provider::ProviderName;
use zirbana::reference::{Address, Origin};
use zirbana_accounts::{Comparison, Condition, Identity, ObjectReference};
use zirbana_compute::machines;
use zirbana_machine::{forwarding, sysctl};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{Action, DataEffect, Interruption};
use zirbana_virtual_networks::resources::{ExplicitRoutes, InternetAccess, Ipv6Access, NetworkRanges, Resource, RouteTable};
use zirbana_virtual_networks::topology::{self, NetworkSpec, Observed, Part, PartSpec, ResourceKey, RouteTarget};

use super::{Topology, specification};
use crate::DeploymentError;
use crate::accounts::providers::network_capabilities;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::ResourceObservation;
use crate::state::work::networks::NetworkPart;
use crate::state::work::steps::StepKind;
use crate::state::{Identities, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    pub observed: Observed,
    pub changes: Vec<(ResourceKey, Action)>,
    #[serde(skip)]
    comparisons: BTreeMap<ResourceKey, Comparison>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internet_access: Option<InternetAccess>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(with = "BTreeMap<Name, Vec<String>>")]
    pub guarded: BTreeMap<Name, Vec<ProviderName>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Topology<'_> {
    // --- [NETWORKS]

    pub(crate) async fn observe(&self) -> Result<BTreeMap<Name, Result<Network, DeploymentError>>, DeploymentError> {
        let networks = self.operator.environment.networks.iter().filter(|network| network.provider.is_some() || network.subnets.iter().any(|subnet| !subnet.routes.is_empty()));
        let clients = join_all(networks.map(async |network| (network, self.client(network).await))).await;
        let (opened, unavailable): (Vec<_>, Vec<_>) = clients.into_iter().partition_map(|(network, client)| match client {
            Ok(client) => Either::Left((network, client)),
            Err(error) => Either::Right((network.id.name().clone(), Err(error))),
        });
        let is_unknown = |host: &&Machine| matches!(host.origin, Origin::Existing(_)) && self.state.server(&host.id).is_none() && self.forwards(host.id.name());
        let borrowed = self.operator.environment.machines.iter().filter(is_unknown);
        let borrowed = borrowed.map(async |host| Some((&host.id, ObjectReference::new::<machines::Machine>(self.operator.server(host, self.state.into()).await.ok()??.identity, None))));
        let borrowed = join_all(borrowed).await.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let native = self.native(&opened, |host| Identities::from(self.state).server(host).ok()?.or_else(|| borrowed.get(&host.id).cloned()))?;
        let observed = stream::iter(&opened).map(async |(network, _)| (network.id.name().clone(), self.observe_network(&native, network).await));
        Ok(observed.buffer_unordered(self.operator.run.parallel.get()).chain(stream::iter(unavailable)).collect().await)
    }

    async fn observe_network(&self, native: &topology::Topology, network: &Vpc) -> Result<Network, DeploymentError> {
        let name = network.id.name().as_ref();
        let replaced = self.replaced(network).await?;
        let observed = native.observe(native.keys_of(name)).await?;
        native.check_gateways(name, &observed).await?;
        let removals = replaced.iter().flat_map(|address| self.operator.network_keys(address)).map(|key| (key, Action::Remove));
        let parts = native.compare(native.keys_of(name), &observed).filter(|(_, action, comparison)| action.is_some() || comparison.refusal.is_some()).collect_vec();
        let changes = parts.iter().filter_map(|(key, action, _)| Some((key.clone(), (*action)?))).chain(removals).collect();
        let comparisons = parts.into_iter().map(|(key, _, comparison)| (key, comparison)).collect();
        let internet_access = native.internet_access(name, &observed, self.operator.operator_rules(network));
        let members = self.operator.environment.members(network, None).filter(|_| network.provider.is_some() && network.origin == Origin::Create);
        let guarded = members.map(|member| (member.id.name().clone(), member.capacity.security_groups().to_vec())).filter(|(_, groups)| !groups.is_empty());
        Ok(Network { observed, changes, comparisons, internet_access, guarded: guarded.collect() })
    }

    // --- [ADDRESSES]

    pub(crate) async fn observations<'login>(&self, networks: &BTreeMap<Name, Network>, login: impl Fn(&Name) -> Option<&'login zirbana_ssh::Client>) -> BTreeMap<Address, ResourceObservation> {
        let gateways = self.next_hops().map(|(host, _)| host).unique().map(|host| (host, login(host)));
        let guests = stream::iter(gateways).map(async |(host, login)| (host, self.guest(host, login).await));
        let guests = guests.buffer_unordered(self.operator.run.parallel.get()).collect::<BTreeMap<_, _>>().await;
        let obsolete = self.obsolete();
        let observed = self.parts.keys().chain(&obsolete).filter_map(|address| {
            let guest = if let Some(StepKind::Forwarding(host)) = StepKind::of(address) { guests.get(host) } else { None };
            Some((address.clone(), self.observation(address, networks, guest)?))
        });
        observed.collect()
    }

    fn observation(&self, address: &Address, networks: &BTreeMap<Name, Network>, guest: Option<&Result<Vec<Field>, String>>) -> Option<ResourceObservation> {
        let (state, keys) = (self.state, self.operator.network_keys(address));
        let read = keys.iter().map(|key| Some((key, networks.get(key.network.as_str())?))).collect::<Option<Vec<_>>>()?;
        let guest = match guest {
            Some(Err(reason)) => return Some(ResourceObservation::unread(reason.clone())),
            Some(Ok(fields)) => fields.as_slice(),
            None => &[],
        };
        let (part, is_recorded) = (self.parts.get(address), state.work(address).is_some());
        let is_lost = is_recorded && part.is_some_and(|part| !part.is_empty_table()) && read.iter().any(|(key, network)| !network.observed.contains_key(key));
        let compared = read.iter().filter_map(|(key, network)| network.comparisons.get(key));
        let refusal = compared.clone().find_map(|Comparison { refusal, differences, .. }| {
            let told = differences.iter().format_with(", ", |difference, out| out(&format_args!("{}: {}", difference.field, difference.observed)));
            Some(format!("{} ({told})", (*refusal)?))
        });
        let native = compared.flat_map(|comparison| &comparison.differences).map(|difference| difference.field.to_string());
        let differing = native.chain(guest.iter().map(|field| field.name.clone())).chain(is_lost.then(|| "resource".to_owned())).collect::<BTreeSet<_>>();
        let interruption = read.iter().filter_map(|(key, network)| self.interruption(network, key)).chain(is_lost.then_some(Interruption::None)).max();
        let effects = interruption.map(|interruption| (interruption, DataEffect::None));
        let evidence = read.iter().filter_map(|(key, network)| {
            let subject = matches!(key.part, Part::Peering(_) | Part::IpForwarding(_)).then(|| key.network.clone());
            let identity = state.outputs::<NetworkPart>(address).map(|outputs| &outputs.object.identity);
            let fields = self.evidence(key, network, part?, state.work_of::<NetworkPart>(address), identity);
            Some(fields.into_iter().map(move |field| Field { subject: subject.clone(), ..field }))
        });
        let fields = evidence.flatten().chain(guest.iter().cloned()).collect();
        let state = if is_recorded { ObservedState::from(differing) } else { ObservedState::Absent };
        Some(ResourceObservation { state, effects, fields, .. }.refused(refusal))
    }

    fn interruption(&self, network: &Network, key: &ResourceKey) -> Option<Interruption> {
        let closing = (key.part == Part::Firewall).then(|| ResourceKey { part: Part::Ingress, network: key.network.clone() });
        let changes = network.changes.iter().filter(|(changed, _)| changed == key || closing.as_ref() == Some(changed));
        changes.map(|(changed, action)| self.outline.interruption(changed, *action, &network.observed)).max()
    }

    async fn guest(&self, host: &Name, login: Option<&zirbana_ssh::Client>) -> Result<Vec<Field>, String> {
        let client = login.ok_or("nobody reached it, so whether its system forwards is unknown")?;
        let Some((owner, destinations)) = self.forwarding(host) else { return Ok(Vec::new()) };
        let settings = forwarding::settings(&destinations);
        let machine = zirbana_machine::Machine::from(client.clone());
        let kernel = sysctl::observe(&machine, &owner, settings.keys().copied()).await.map_err(|error| Report::new(error).to_string())?;
        let is_recorded = self.state.work(&StepKind::Forwarding(host).into()).is_some();
        let compared = |field: String, declared: Value, live: Option<Value>| Field::compared(field, [declared.clone().into(), Reading::known(is_recorded.then_some(declared)), live.into()]);
        let text = |profile: Vec<u8>| json!(String::from_utf8_lossy(&profile));
        let live = settings.iter().map(|(key, value)| compared(format!("settings.{key}"), json!(value), kernel.live.get(key).map(|value| json!(value))));
        let profile = compared("profile".to_owned(), sysctl::profile(&settings).map_or(Value::Null, text), kernel.profile.clone().map(text));
        Ok(live.chain([profile]).flatten().collect())
    }

    fn evidence(&self, key: &ResourceKey, network: &Network, part: &NetworkPart, recorded: Option<&NetworkPart>, identity: Option<&Identity>) -> Vec<Field> {
        let Some(observation) = network.observed.get(key) else {
            let lost = Field::compared("resource", [json!(true).into(), recorded.map(|_| json!(true)).into(), Reading::Absent]);
            return Vec::from_iter(lost.filter(|_| !part.is_empty_table()));
        };
        let former = recorded.map(|recorded| &recorded.spec);
        let fields = match (&part.spec, &observation.observed) {
            (PartSpec::Network { prefixes, ipv6 }, Resource::Network(space)) => {
                let former = if let Some(PartSpec::Network { prefixes, ipv6 }) = former { Some((prefixes, *ipv6)) } else { None };
                let ranges = self.outline.capabilities(&key.network).unwrap_or_default().ranges;
                let covering = former.into_iter().chain([(prefixes, *ipv6)]).find(|(prefixes, ipv6)| space.covers(prefixes, *ipv6, ranges));
                let own = || ((ranges != NetworkRanges::OfSubnets).then_some(&space.prefixes), space.prefixes.iter().any(|range| range.addr().is_ipv6()));
                let (ranges, is_dual) = covering.map_or_else(own, |(prefixes, ipv6)| (Some(prefixes), ipv6));
                let (known, was_dual) = former.unzip();
                vec![Field::of("prefixes", prefixes, known, ranges), Field::of("ipv6", ipv6, was_dual, is_dual)]
            }
            (PartSpec::Subnet { ipv6, .. }, Resource::Subnet(live)) => {
                let is_borrowed = matches!(part.origin, Some(Origin::Existing(_)));
                let reading = |ipv6: Option<Ipv6Access>| if ipv6.is_none() && is_borrowed { Reading::Unknown } else { json!(ipv6).into() };
                let former = if let Some(PartSpec::Subnet { ipv6, .. }) = former { reading(*ipv6) } else { Reading::Unknown };
                vec![Field::compared("ipv6", [reading(*ipv6), former, json!(live.ipv6).into()])]
            }
            (PartSpec::Firewall { ingress }, Resource::Firewall(firewall)) => {
                let former = if let Some(PartSpec::Firewall { ingress }) = former { Some(ingress) } else { None };
                let open = network.internet_access.as_ref().map_or_else(|| firewall.ingress.clone(), |access| access.effective(former));
                vec![Field::of("ingress", ingress, former, open)]
            }
            (PartSpec::NatGateway { uplink, size, addresses, .. }, Resource::NatGateway(gateway)) => {
                let former = if let Some(PartSpec::NatGateway { uplink, size, addresses, .. }) = former { Some((*uplink, *size, addresses)) } else { None };
                let is_made = matches!(part.origin, Some(Origin::Create));
                let reading = |uplink: Option<IpNet>| if uplink.is_none() && !is_made { Reading::Unknown } else { uplink.map(|range| json!(range)).into() };
                let live = gateway.uplink.as_ref().map(|id| {
                    let subnet = |range: &IpNet| network.observed.get(&ResourceKey { part: Part::Subnet(*range), network: key.network.clone() });
                    let mut stated = former.and_then(|(uplink, ..)| uplink).into_iter().chain(*uplink);
                    stated.find(|range| subnet(range).is_some_and(|subnet| subnet.identity.id == *id)).map_or_else(|| json!(id), |range| json!(range))
                });
                let stated = |addresses: &BTreeSet<Ipv4Addr>| (!addresses.is_empty()).then(|| addresses.clone());
                vec![
                    Field::compared("uplink", [reading(*uplink), former.map_or(Reading::Unknown, |(uplink, ..)| reading(uplink)), live.into()]),
                    Field::of("size", size, former.and_then(|(_, size, _)| size), gateway.size),
                    Field::of("addresses", stated(addresses), former.and_then(|(.., addresses)| stated(addresses)), &gateway.addresses),
                ]
            }
            (PartSpec::RouteTable { routes }, Resource::RouteTable(table)) => {
                let former = if let Some(PartSpec::RouteTable { routes }) = former { Some(routes) } else { None };
                routes_of(key, &network.observed, table, routes, former)
            }
            (PartSpec::Peering, Resource::Peering(_)) => vec![Field::of("condition", Condition::Ready, former.map(|_| Condition::Ready), &observation.condition)],
            (PartSpec::IpForwarding, Resource::IpForwarding(forwarding)) => vec![Field::of("enabled", true, former.map(|_| true), forwarding.enabled)],
            _ => Vec::new(),
        };
        let identity = identity.filter(|_| part.origin.is_some()).and_then(|recorded| Field::of("identity", (), recorded, &observation.identity));
        fields.into_iter().flatten().chain(identity).collect()
    }
}

// --- [EVIDENCE]

fn routes_of(key: &ResourceKey, observed: &Observed, table: &RouteTable, declared: &BTreeMap<IpNet, RouteTarget>, recorded: Option<&BTreeMap<IpNet, RouteTarget>>) -> Vec<Option<Field>> {
    let Part::RouteTable(subnet) = key.part else { return Vec::new() };
    let owned = table.routes.iter().chain(&table.inherited).filter(|route| route.owned).map(|route| route.destination);
    let destinations = declared.keys().chain(recorded.into_iter().flat_map(BTreeMap::keys)).copied().chain(owned).collect::<BTreeSet<_>>();
    let compared = destinations.into_iter().map(|destination| {
        let [desired, former] = [Some(declared), recorded].map(|routes| routes.and_then(|routes| routes.get(&destination)));
        let live = table.at(destination).filter(|route| route.ready).and_then(|route| route.next_hop.as_ref()).map(|hop| {
            let leads_there = |target: &&RouteTarget| observed.next_hop(&key.network, subnet, destination, target).as_ref() == Some(hop);
            desired.into_iter().chain(former).find(leads_there).map_or_else(|| json!(hop), |target| json!(target))
        });
        let former = recorded.map_or(Reading::Unknown, |_| former.map(|target| json!(target)).into());
        Field::compared(format!("routes.{destination}"), [desired.map(|target| json!(target)).into(), former, live.into()])
    });
    compared.collect()
}

// --- [REPORTS]

pub(crate) fn write_internet_routes(out: &mut fmt::Formatter<'_>, network: &Vpc, observed: Option<&Network>) -> fmt::Result {
    let Some(capabilities) = network.provider.as_ref().map(network_capabilities) else { return Ok(()) };
    let name = network.id.name().to_string();
    let spec = NetworkSpec { peers: BTreeSet::new(), ..specification(network, &Snapshot::default(), |_| BTreeSet::new()) };
    let outline = topology::Topology::outline([(name.clone(), capabilities, spec)]);
    let exits = network.subnets.iter().filter_map(|subnet| {
        let Some(PartSpec::RouteTable { routes }) = outline.part(&ResourceKey { part: Part::RouteTable(subnet.cidr), network: name.clone() }) else { return None };
        let destinations = routes.into_iter().filter(|(_, target)| *target == RouteTarget::InternetGateway).map(|(destination, _)| destination).collect_vec();
        (!destinations.is_empty()).then_some((subnet.cidr, destinations))
    });
    let exits = exits.collect_vec();
    let is_translated = capabilities.explicit_routes == ExplicitRoutes::All && network.subnets.iter().any(|subnet| subnet.nat.is_some());
    if !exits.is_empty() || is_translated && network.origin == Origin::Create {
        match observed.map(|network| network.internet_access.as_ref().and_then(|access| access.observed.internet_gateway.as_deref())) {
            Some(Some(id)) => writeln!(out, "  use internet gateway {id}"),
            Some(None) => writeln!(out, "  create an internet gateway and attach it to the network"),
            None => writeln!(out, "  attach an internet gateway if the network has none"),
        }?;
    }
    exits.iter().try_for_each(|(subnet, destinations)| {
        writeln!(out, "  {subnet} routes {} through the internet gateway", destinations.iter().format(" and "))?;
        if subnet.addr().is_ipv4() { writeln!(out, "  new machines in {subnet} get public IPv4 addresses") } else { Ok(()) }
    })
}
