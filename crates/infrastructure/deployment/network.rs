use core::{fmt, iter, net::IpAddr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::{join, join_all};
use futures::{StreamExt, stream};
use ipnet::IpNet;
use itertools::{Either, Itertools};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::network::{INTERNET, Subnet, Vpc, overlap};
use zirbana::provider::ProviderName;
use zirbana::reference::{Address, Adoption, Id, Kind, Origin, Segment};
use zirbana::route::Ingress;
use zirbana::{environment::Environment, errors::grouped, machine::Retirement, names::Name};
use zirbana_accounts::{Comparison, Lookup, ObjectReference, Supplier, is_same};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_machine::sysctl::{self, forwarding_key};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Interruption};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_virtual_networks::Networks;
use zirbana_virtual_networks::group::{Goal, Group, Members};
use zirbana_virtual_networks::resources::{self, Firewall, IngressRule, Machine, NetworkRanges, Occupant, Protocol};
use zirbana_virtual_networks::topology::{self, NatSpec, NetworkSpec, Observed, Part, ResourceKey, Source, SubnetSpec};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::provider;
use crate::accounts::providers::{Place, network_capabilities};
use crate::accounts::suppliers::{Identities, unsupported_by};
use crate::changes::machine_address;
use crate::errors::refused;
use crate::host::ownership;
use crate::retirement::selection::consumer;
use crate::state::{DEFAULT, OBJECT, Snapshot, object};

// --- [MODULES] -------------------------------------------------------------------------

pub mod connectivity;
pub mod ingress;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const INGRESS: &str = "ingress";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    pub observed: Observed,
    pub changes: Vec<(ResourceKey, Action)>,
    #[serde(skip)]
    pub comparisons: BTreeMap<ResourceKey, Comparison>,
    #[serde(skip)]
    pub recorded: BTreeMap<ResourceKey, Comparison>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub internet_access: Option<InternetAccess>,
    #[serde(skip)]
    pub ranges: NetworkRanges,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InternetAccess {
    pub operators: BTreeSet<IngressRule>,
    pub desired: BTreeSet<IngressRule>,
    pub ready: bool,
    pub observed: Firewall,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(with = "BTreeMap<Name, Vec<String>>")]
    pub guarded: BTreeMap<Name, Vec<ProviderName>>,
}

impl InternetAccess {
    pub(crate) fn admits_operators(&self, port: NonZero<u16>) -> bool {
        let login = Protocol::Tcp(port.get().into());
        self.operators.iter().filter(|rule| rule.protocol.covers(login)).all(|rule| self.ready && self.observed.admits(rule))
    }

    pub(crate) fn effective(&self, recorded: Option<&BTreeSet<IngressRule>>) -> BTreeSet<IngressRule> {
        let covered = recorded.unwrap_or(&self.desired).difference(&self.observed.ingress).filter(|rule| self.observed.admits(rule));
        self.observed.ingress.iter().chain(covered).copied().collect()
    }

    pub(crate) fn shuts_out(&self, caller: IpAddr, port: NonZero<u16>) -> bool {
        let login = IngressRule { protocol: Protocol::Tcp(port.get().into()), source: caller.into() };
        let admits = |rules: &BTreeSet<IngressRule>| rules.iter().any(|rule| rule.covers(&login));
        admits(&self.observed.ingress) && !admits(&self.desired) && !admits(&self.observed.unmanaged)
    }
}

impl fmt::Display for InternetAccess {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { operators, desired, ready, observed, guarded } = self;
        let is_login = |rule: &&IngressRule| operators.iter().any(|operator| rule.protocol.covers(operator.protocol));
        let others = observed.unmanaged.iter().filter(is_login).map(|rule| rule.source).filter(|source| operators.iter().all(|rule| !rule.source.contains(source))).collect::<BTreeSet<_>>();
        let sources = operators.iter().map(|rule| rule.source).chain(others.iter().copied()).unique().join(", ");
        writeln!(out, "SSH answers {}", if sources.is_empty() { "private addresses alone" } else { &sources })?;
        others.iter().try_for_each(|source| writeln!(out, "  another owner opened SSH to {source}"))?;
        desired.iter().try_for_each(|rule| writeln!(out, "  {} {rule}", if *ready && observed.admits(rule) { "keep" } else { "open" }))?;
        observed.ingress.difference(desired).try_for_each(|rule| writeln!(out, "  close {rule}"))?;
        observed.unmanaged.difference(desired).try_for_each(|rule| writeln!(out, "  keep {rule}, opened by another owner"))?;
        guarded.iter().try_for_each(|(name, groups)| writeln!(out, "  {name} answers what {} admits, as none of these rules reach it", groups.iter().format(", ")))?;
        observed.undecoded.iter().try_for_each(|rule| writeln!(out, "  keep `{rule}` of another owner. It can change who reaches SSH"))
    }
}

pub(crate) struct Declared<'deployment> {
    pub address: Address,
    pub origin: Option<&'deployment Origin>,
    pub work: Value,
}

#[derive(Clone, Copy)]
pub(crate) struct Topology<'deployment> {
    pub backend: &'deployment Name,
    pub environment: &'deployment Environment,
    pub accounts: &'deployment Accounts,
    pub ingress: Option<&'deployment Ingress> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn internet(out: &mut fmt::Formatter<'_>, network: &Vpc, found: Option<&Network>) -> fmt::Result {
    let Some(supplier) = network.provider.as_ref().filter(|_| network.origin == Origin::Create) else { return Ok(()) };
    let capabilities = network_capabilities(supplier);
    let public = network.subnets.iter().filter(|subnet| subnet.nat.is_none()).filter_map(|subnet| {
        let exits = capabilities.internet_routes(subnet.cidr, subnet.ipv6, subnet.routes.iter().map(|route| route.to));
        (!exits.is_empty()).then_some((subnet.cidr, exits))
    });
    let mut public = public.peekable();
    if public.peek().is_some() {
        match found.and_then(|seen| seen.internet_access.as_ref()).and_then(|access| access.observed.internet_gateway.as_deref()) {
            Some(id) => writeln!(out, "  use internet gateway {id}")?,
            None if found.is_some() => writeln!(out, "  create an internet gateway and attach it to the network")?,
            None => writeln!(out, "  attach an internet gateway if the network has none")?,
        }
    }
    public.try_for_each(|(subnet, destinations)| {
        writeln!(out, "  {subnet} routes {} through the internet gateway", destinations.iter().format(" and "))?;
        if subnet.addr().is_ipv4() {
            writeln!(out, "  new machines in {subnet} get public IPv4 addresses")?;
        }
        Ok(())
    })
}

impl crate::operator::Operator<'_> {
    pub(crate) const fn topology<'opened>(&'opened self, environment: &'opened Environment) -> Topology<'opened> {
        Topology { backend: &self.document.backend, environment, accounts: &self.accounts, .. }
    }
}

impl<'deployment> Topology<'deployment> {
    // --- [DECLARATIONS]

    fn owner(&self, network: &Name) -> Uuid { Uuid::new_v5(&ownership::owner(&ownership::project(self.backend, self.environment.id.name())), network.as_ref().as_bytes()) }

    pub(crate) fn owners(&self) -> impl Iterator<Item = Uuid> { self.provided().map(|network| self.owner(network.id.name())) }

    pub(crate) fn provided(&self) -> impl Iterator<Item = &'deployment Vpc> + Clone + use<'deployment> { self.environment.networks.iter().filter(|network| network.provider.is_some()) }

    fn declared(&self, name: &Name) -> Option<&'deployment Vpc> { self.provided().find(|network| network.id.name() == name) }

    fn subnet(&self, network: &Name, prefix: &IpNet) -> Option<&'deployment Subnet> { self.declared(network)?.subnets.iter().find(|subnet| subnet.cidr == *prefix) }

    pub(crate) fn uplink(&self, network: &Name, prefix: &IpNet) -> Option<IpNet> { self.subnet(network, prefix)?.nat.as_ref()?.uplink }

    pub(crate) fn is_member(&self, network: &Name, prefix: &IpNet, machine: &Name) -> bool {
        self.subnet(network, prefix).is_some_and(|subnet| subnet.machines.iter().any(|member| member.name() == machine))
    }

    pub(crate) fn routes_through(&self, network: &Name, prefix: &IpNet, machine: &Name) -> bool {
        self.subnet(network, prefix).is_some_and(|subnet| subnet.routes.iter().any(|route| route.via.name() == machine))
    }

    pub(crate) fn joins(&self, network: &Name, machine: &Name) -> bool { self.members().any(|held| held == (network, machine)) }

    fn members(&self) -> impl Iterator<Item = (&'deployment Name, &'deployment Name)> + use<'deployment> {
        self.provided().flat_map(|network| network.subnets.iter().flat_map(|subnet| &subnet.machines).map(move |machine| (network.id.name(), machine.name())))
    }

    pub(crate) fn gateways(&self) -> impl Iterator<Item = (&'deployment Name, IpNet)> + use<'deployment> {
        self.provided().flat_map(|network| &network.subnets).flat_map(|subnet| &subnet.routes).map(|route| (route.via.name(), route.to))
    }

    fn destinations(&self, network: &Vpc, subnet: &Subnet) -> BTreeSet<IpNet> {
        let capabilities = network.provider.as_ref().map_or_default(network_capabilities);
        let peers = self.provided().filter(|peer| peer.is_peered_with(network)).flat_map(|peer| &peer.subnets);
        let peered = peers.filter(|far| !(far.machines.is_empty() || subnet.machines.is_empty())).map(|far| (far.cidr, ()));
        let destinations = subnet.routes.iter().map(|route| route.to);
        let exits = (network.origin == Origin::Create && subnet.nat.is_none()).then(|| capabilities.internet_routes(subnet.cidr, subnet.ipv6, destinations.clone()));
        let stated = destinations.chain(exits.into_iter().flatten()).map(|to| (to, ()));
        capabilities.routes(stated, subnet.nat.as_ref().map(|_| ()), peered).map(|(destination, ())| destination).collect()
    }

    fn operators<'network>(&'network self, network: &'network Vpc) -> impl Iterator<Item = IngressRule> + use<'network> {
        let ports = self.environment.public_ssh(network).map(|(_, port)| port.get()).unique();
        ports.cartesian_product(self.environment.operator_ranges(Some(network)).iter().map(IpNet::trunc)).map(|(port, source)| IngressRule { protocol: Protocol::Tcp(port.into()), source })
    }

    fn ingress_rules(&self, network: &Vpc) -> Option<BTreeSet<IngressRule>> {
        (network.origin == Origin::Create).then(|| {
            let public = self.environment.ingress_ports(network, self.ingress).cartesian_product(INTERNET);
            self.operators(network).chain(public.map(|(port, source)| IngressRule { protocol: Protocol::Tcp(port.into()), source })).collect()
        })
    }

    pub(crate) fn unattachable(&self) -> impl Iterator<Item = (Address, DeploymentError)> {
        let memberships = grouped::<_, _, Vec<_>>(self.members().map(|(network, member)| (member, [network])));
        memberships.into_iter().filter(|(_, networks)| networks.len() > 1).map(|(member, networks)| {
            let reason = format!("subnets of {} require multiple network interfaces", networks.into_iter().format(" and "));
            (machine_address(member, None), unsupported_by(member, reason))
        })
    }

    pub(crate) fn declared_parts(&self) -> Result<Vec<Declared<'deployment>>, serde_json::Error> {
        let networks = self.provided().flat_map(|network| {
            let whole = Address::from(&network.id);
            let held = (whole.clone(), Some(&network.origin), serde_json::to_value((&network.blocks, network.ipv6, &network.provider, &network.origin)));
            let firewall = self.ingress_rules(network).map(|rules| (whole.child(Segment::Ingress), None, serde_json::to_value(rules)));
            let subnets = network.subnets.iter().flat_map(move |subnet| {
                let address = whole.child(Segment::Subnet(subnet.cidr));
                let table = (address.child(Segment::RouteTable), None, serde_json::to_value(self.destinations(network, subnet)));
                let nat = subnet.nat.as_ref().map(|nat| (address.child(Segment::Gateway), Some(&nat.origin), serde_json::to_value(nat)));
                [(address, Some(&subnet.origin), serde_json::to_value((&subnet.location, subnet.ipv6, &subnet.origin))), table].into_iter().chain(nat)
            });
            iter::once(held).chain(firewall).chain(subnets)
        });
        let peerings = self.provided().array_combinations().filter(|[local, peer]| local.is_peered_with(peer)).map(|[local, peer]| Address::peering(local.id.name(), peer.id.name()));
        let forwarding = self.gateways().map(|(gateway, _)| gateway).unique().map(|gateway| machine_address(gateway, Some(Segment::Forwarding)));
        let parts = networks.chain(peerings.chain(forwarding).map(|address| (address, None, Ok(Value::Null))));
        parts.map(|(address, origin, work)| Ok(Declared { address, origin, work: work? })).collect()
    }

    pub(crate) fn interruption(&self, networks: &BTreeMap<Name, Network>, key: &ResourceKey) -> Option<Interruption> {
        let network = networks.get(key.network.as_str())?;
        let declared = self.provided().find(|vpc| vpc.id.name().as_ref() == key.network)?;
        let supplier = Place::from(declared.provider.as_ref()?).provider();
        let same = |changed: &ResourceKey| changed == key || key.part == Part::Firewall && changed.part == Part::Ingress && changed.network == key.network;
        network.changes.iter().filter(|(changed, _)| same(changed)).map(|(changed, action)| changed.interruption(supplier, *action, &network.observed)).max()
    }

    pub(crate) fn keys(&self, address: &Address) -> Vec<ResourceKey> {
        let key = |network: &Name, part| ResourceKey { part, network: network.to_string() };
        match address.segments() {
            [Segment::Network(network)] => vec![key(network, Part::Network)],
            [Segment::Network(network), Segment::Ingress] => vec![key(network, Part::Firewall)],
            [Segment::Network(network), Segment::Ingress, Segment::Release] => vec![key(network, Part::Ingress)],
            [Segment::Network(network), Segment::Subnet(cidr)] => vec![key(network, Part::Subnet(*cidr))],
            [Segment::Network(network), Segment::Subnet(cidr), Segment::Gateway] => vec![key(network, Part::NatGateway(*cidr))],
            [Segment::Network(network), Segment::Subnet(cidr), Segment::RouteTable] => vec![key(network, Part::RouteTable(*cidr))],
            [Segment::Network(network), Segment::Peering(peer)] => vec![key(peer, Part::Peering(network.to_string())), key(network, Part::Peering(peer.to_string()))],
            [Segment::Machine(host), Segment::Forwarding] => self.members().filter(|(_, member)| *member == host).map(|(network, _)| key(network, Part::IpForwarding(host.to_string()))).collect(),
            _ => Vec::new(),
        }
    }

    // --- [ACCOUNTS]

    async fn client(&self, network: &Vpc, state: &Snapshot) -> Result<Arc<dyn Networks>, DeploymentError> {
        let provider = network.provider.as_ref().ok_or_else(|| unsupported_by(network.id.name(), "subnet-scoped routes need a provider"))?;
        let networks = self.accounts.networks(provider, network.id.name()).await?;
        if let Some(held) = state.held(&(&network.id).into())? {
            networks.verify_scope(&held.identity.id, held.account.as_deref(), held.scope.as_ref()).await?;
        }
        Ok(networks)
    }

    pub(crate) async fn open(&self, identities: Identities<'_>) -> Result<topology::Topology, DeploymentError> {
        let opened = join_all(self.provided().map(async |network| Ok::<_, DeploymentError>((network, self.client(network, identities.state).await?)))).await;
        self.native(&opened.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?, identities, |network| Ok(self.ingress_rules(network)))
    }

    fn native(
        &self,
        opened: &[(&Vpc, Arc<dyn Networks>)],
        identities: Identities<'_>,
        ingress: impl Fn(&Vpc) -> Result<Option<BTreeSet<IngressRule>>, DeploymentError>,
    ) -> Result<topology::Topology, DeploymentError> {
        let state = identities.state;
        let source = |address: &Address, stated: &Origin| {
            Ok::<_, DeploymentError>(match state.origin(address, stated)? {
                Origin::Create => Source::Create,
                Origin::Existing(id) => Source::Read(id),
                Origin::Adopt(Adoption { id, mark }) => Source::Adopt { id, mark },
            })
        };
        let networks = opened.iter().map(|(network, client)| {
            let whole = Address::from(&network.id);
            let subnets = network.subnets.iter().map(|subnet| {
                let address = whole.child(Segment::Subnet(subnet.cidr));
                let recorded = state.record(&address.child(Segment::RouteTable)).into_iter().flat_map(Record::requests).map(destinations_of);
                let withdrawn = &recorded.flatten_ok().collect::<Result<BTreeSet<_>, _>>()? - &self.destinations(network, subnet);
                let nat = subnet.nat.as_ref().map(|nat| {
                    let made = source(&address.child(Segment::Gateway), &nat.origin)?;
                    Ok::<_, DeploymentError>(NatSpec { source: made, uplink: nat.uplink, size: nat.size, addresses: nat.addresses.iter().copied().collect(), ..NatSpec::default() })
                });
                let spec = SubnetSpec {
                    source: source(&address, &subnet.origin)?,
                    location: subnet.location.as_ref().map(ToString::to_string),
                    ipv6: subnet.ipv6,
                    machines: subnet.machines.iter().map(|member| member.name().to_string()).collect(),
                    routes: withdrawn.into_iter().map(|to| (to, None)).chain(subnet.routes.iter().map(|route| (route.to, Some(route.via.name().to_string())))).collect(),
                    nat: nat.transpose()?,
                };
                Ok((subnet.cidr, spec))
            });
            let spec = NetworkSpec {
                owner: self.owner(network.id.name()),
                source: source(&whole, &network.origin)?,
                prefixes: network.blocks.iter().copied().collect(),
                ipv6: network.ipv6,
                subnets: subnets.collect::<Result<_, DeploymentError>>()?,
                peers: network.peers.iter().filter(|peer| opened.iter().any(|(held, _)| held.id == **peer)).map(|peer| peer.name().to_string()).collect(),
                ingress: ingress(network)?,
            };
            Ok((network.id.name().to_string(), Arc::clone(client), spec))
        });
        let machines = self.environment.machines.iter().map(|host| {
            let zone = host.capacity.provider_scope().and_then(|scope| scope.location.zone()).map(str::to_owned);
            Ok(identities.held(&(&host.id).into())?.map(|held| (host.id.name().to_string(), Machine { identity: held.identity, owner: held.owner, zone })))
        });
        let machines = machines.filter_map(Result::transpose).collect::<Result<_, DeploymentError>>()?;
        Ok(topology::Topology::new(networks.collect::<Result<Vec<_>, DeploymentError>>()?, machines)?)
    }

    pub(crate) fn group<'topology>(&self, native: &'topology topology::Topology, address: &Address, intent: Goal) -> Result<Option<Group<'topology>>, DeploymentError> {
        let stated = native.keys();
        let is_held = |key: &ResourceKey| native.supplier(&key.network).is_some() && (matches!(key.part, Part::Peering(_) | Part::IpForwarding(_)) || stated.contains(key));
        match Group::new(native, self.keys(address).into_iter().filter(is_held), intent) {
            None if !matches!(address.kind(), Kind::RouteTable | Kind::Ingress | Kind::Release) => Err(refused(address, "is no part of a declared provider network")),
            group => Ok(group),
        }
    }

    // --- [OBSERVATION]

    pub(crate) async fn observe(&self, state: &Snapshot, bound: NonZero<usize>) -> Result<BTreeMap<Name, Result<Network, DeploymentError>>, DeploymentError> {
        self.observe_with(state, bound, &Observed::default()).await
    }

    pub(crate) async fn observe_with(&self, state: &Snapshot, bound: NonZero<usize>, known: &Observed) -> Result<BTreeMap<Name, Result<Network, DeploymentError>>, DeploymentError> {
        let asked = self.environment.networks.iter().filter(|network| network.provider.is_some() || network.subnets.iter().any(|subnet| !subnet.routes.is_empty()));
        let (opened, unavailable): (Vec<_>, Vec<_>) =
            join_all(asked.map(async |network| (network, self.client(network, state).await))).await.into_iter().partition_map(|(network, client)| match client {
                Ok(client) => Either::Left((network, client)),
                Err(error) => Either::Right((network.id.name().clone(), Err(error))),
            });
        let native = self.native(&opened, state.into(), |network| Ok(self.ingress_rules(network)))?;
        let previous = state
            .declared
            .as_deref()
            .map(|environment| {
                let earlier = Topology { environment, ..*self };
                let accounts = opened
                    .iter()
                    .filter_map(|(network, account)| {
                        let prior = earlier.declared(network.id.name()).filter(|prior| prior.provider == network.provider)?;
                        Some((prior, Arc::clone(account)))
                    })
                    .collect_vec();
                let ingress = |network: &Vpc| state.output(&Address::from(&network.id).child(Segment::Ingress), INGRESS);
                earlier.native(&accounts, state.into(), ingress)
            })
            .transpose()?
            .unwrap_or_default();
        let records = state.records.iter().filter(|(_, record)| record.outputs().is_some()).flat_map(|(address, _)| self.keys(address)).collect::<BTreeSet<_>>();
        let observed = stream::iter(&opened)
            .map(async |(network, _)| {
                let name = network.id.name();
                let result = self.observe_network(&native, network, state, known).await.map(|current| {
                    let recorded = previous.compare(name.as_ref(), &current.observed).filter(|(key, ..)| records.contains(key)).map(|(key, _, comparison)| (key, comparison)).collect();
                    Network { recorded, ..current }
                });
                (name.clone(), result)
            })
            .buffer_unordered(bound.get());
        Ok(observed.chain(stream::iter(unavailable)).collect().await)
    }

    async fn observe_network(&self, native: &topology::Topology, network: &Vpc, state: &Snapshot, known: &Observed) -> Result<Network, DeploymentError> {
        let (replaced, name) = (self.replaced(state, network).await?, network.id.name().to_string());
        let observed = native.observe_with(native.keys().into_iter().filter(|key| key.network == name), known).await?;
        let leaving = replaced.iter().flat_map(|address| self.keys(address)).map(|key| (key, Action::Remove));
        let parts = native.compare(&name, &observed).collect_vec();
        let changes = parts.iter().filter_map(|(key, action, _)| Some((key.clone(), (*action)?))).chain(leaving).collect();
        let comparisons = parts.into_iter().map(|(key, _, comparison)| (key, comparison)).collect();
        let firewall = observed.get(&ResourceKey { part: Part::Firewall, network: name.clone() }).and_then(|found| found.observed.try_as_firewall_ref().map(|firewall| (firewall, found.ready)));
        let internet_access = firewall.map(|(firewall, ready)| InternetAccess {
            operators: self.operators(network).collect(),
            desired: native.ingress(&name).unwrap_or_default(),
            ready: ready && firewall.covers(network.subnets.iter().map(|subnet| &subnet.cidr)),
            observed: firewall.clone(),
            guarded: self.environment.members(network).map(|member| (member.id.name().clone(), member.capacity.security_groups().to_vec())).filter(|(_, groups)| !groups.is_empty()).collect(),
        });
        let ranges = native.supplier(&name).map_or(NetworkRanges::Declared, |supplier| Supplier::<resources::Network>::capabilities(supplier).ranges);
        Ok(Network { observed, changes, comparisons, recorded: BTreeMap::new(), internet_access, ranges })
    }

    pub(crate) fn standing(&self, networks: &BTreeMap<Name, Network>, state: &Snapshot) -> Result<Vec<Address>, DeploymentError> {
        let is_unchanged = |key: &ResourceKey| {
            networks.get(&*key.network).is_some_and(|found| found.comparisons.get(key).is_none_or(|comparison| comparison.refusal.is_none()) && found.changes.iter().all(|(changed, _)| changed != key))
        };
        let is_settled = |address: &Address| state.record(address).is_some_and(|record| record.current.is_some() && record.open().is_none());
        let stands = |address: &Address| address.kind() != Kind::Forwarding && is_settled(address) && self.keys(address).iter().all(is_unchanged);
        let current = |address: Address| {
            let [Segment::Network(name), Segment::Ingress] = address.segments() else { return Some(Ok(address)) };
            let desired = &networks.get(name)?.internet_access.as_ref()?.desired;
            state.output::<BTreeSet<IngressRule>>(&address, INGRESS).map(|recorded| (recorded.as_ref() == Some(desired)).then_some(address)).transpose()
        };
        self.declared_parts()?.into_iter().map(|part| part.address).filter(stands).filter_map(current).collect()
    }

    pub(crate) async fn others(&self, state: &Snapshot, address: &Address, retiring: &[Retirement], failed: Option<&ObjectReference>) -> Result<BTreeSet<String>, DeploymentError> {
        let (Segment::Network(name), Kind::Network | Kind::Subnet) = (address.root(), address.kind()) else { return Ok(BTreeSet::new()) };
        let active = state.removable(address)?;
        let Some(part) = failed.or(active.as_ref()) else { return Ok(BTreeSet::new()) };
        let client = self.client(self.declared(name).ok_or_else(|| refused(address, "has no recorded declaration"))?, state).await?;
        let (peerings, inside, occupants) = match address.kind() {
            Kind::Network => {
                let peerings = state.standing().filter(|held| held.kind() == Kind::Peering).flat_map(|held| self.keys(held));
                let peerings = self.open(state.into()).await?.observe(peerings).await?;
                let (inside, occupants) = join(client.contents(&part.identity.id), client.default_occupants(&part.identity.id)).await;
                (peerings, inside?, occupants?)
            }
            _ => {
                let network = state.held(&Segment::Network(name.clone()).into())?.ok_or_else(|| refused(address, "has no recorded parent network"))?;
                (Observed::default(), Vec::new(), client.occupants(&network.identity.id, &part.identity.id).await?)
            }
        };
        if failed.is_some() {
            return Ok(inside.into_iter().map(|found| found.identity.id).chain(occupants.into_iter().map(|occupant| occupant.to_string())).collect());
        }
        let known = state.records.keys().filter(|held| matches!(held.segments(), [Segment::Network(_), ..])).filter_map(|held| state.held(held).transpose()).map_ok(|held| held.identity.id);
        let known = known.chain(peerings.values().map(|found| Ok(found.identity.id.clone()))).collect::<Result<BTreeSet<_>, DeploymentError>>()?;
        let retired = retiring.iter().filter(|request| provider(&request.capacity) == Some(client.provider())).map(|request| {
            let machine = Address::from(&request.machine);
            let held = match state.removable(&machine)? {
                Some(held) => Some(held),
                None => state.record(&machine).and_then(|record| record.removed()?.outputs()).map_or(Ok(None), |outputs| outputs.read(OBJECT))?,
            };
            Ok(held.filter(|held| {
                held.owner.is_some()
                    && is_same(client.provider(), &held.identity.id, request.provider_id.as_ref())
                    && part.account.as_ref().zip(held.account.as_ref()).is_none_or(|(network_account, machine_account)| network_account == machine_account)
            }))
        });
        let retired = retired.filter_map(Result::transpose).collect::<Result<Vec<_>, DeploymentError>>()?;
        let leaves = |occupant: &Occupant| match occupant {
            Occupant::Machine(found) => retired.iter().any(|held| is_same(client.provider(), &held.identity.immutable, &found.immutable)),
            Occupant::NatGateway(id) => known.contains(id),
            Occupant::Other(_) => false,
        };
        let inside = inside.into_iter().map(|found| found.identity.id).filter(|id| !known.contains(id));
        Ok(inside.chain(occupants.into_iter().filter(|occupant| !leaves(occupant)).map(|occupant| occupant.to_string())).collect())
    }

    // --- [RECONCILIATION]

    pub(crate) fn attachment(&self, member: &Id<{ Kind::Machine }>, identities: Identities<'_>) -> Result<Option<NetworkAttachment>, DeploymentError> {
        let joined = self.environment.subnets_for(member).find_map(|(network, subnet)| Some((Address::from(&network.id), subnet.cidr, Place::from(network.provider.as_ref()?).provider())));
        let Some((whole, cidr, provider)) = joined else { return Ok(None) };
        let ends = [whole.child(Segment::Subnet(cidr)), whole];
        let [subnet, network] = ends.try_map(|end| identities.held(&end)?.ok_or_else(|| refused(&end, format!("has no native identity that {member} could join"))))?;
        let ip_forwarding = self.gateways().any(|(gateway, _)| gateway == member.name());
        Ok(Some(NetworkAttachment { provider, network: network.identity.id, subnet: subnet.identity.id, ip_forwarding }))
    }

    pub(crate) async fn converge(&self, login: Option<&zirbana_ssh::Client>, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let (address, request, identities) = (&step.change.address, step.request.id, Identities::of(state, step));
        let native = self.open(identities).await?;
        let Some(group) = self.group(&native, address, Goal::Stated)? else { return Ok(Outputs::default()) };
        let supplier: &dyn Supplier<Members> = &group;
        if let [Segment::Machine(host), Segment::Forwarding] = address.segments() {
            self.forward(host, login, &group, identities, step).await?;
        }
        let origin = self.declared_parts()?.into_iter().find(|part| part.address == *address).and_then(|part| part.origin);
        let stated = origin.unwrap_or(&Origin::Create);
        let acquired = state.acquired(address, stated, Some(supplier.provider()))?;
        let is_new = acquired.is_none() && origin == Some(&Origin::Create);
        let found = match (origin, &acquired) {
            (Some(Origin::Create), None) => supplier.read(Lookup::Owner(request)).await?,
            (Some(Origin::Existing(_) | Origin::Adopt(_)), None) => group.current().await?,
            (None, _) | (_, Some(_)) => None,
        };
        let found = found.map(|found| (found.identity, found.observed.is_default())).filter(|(_, is_default)| !is_new || step.request.receipt.is_none() || *is_default);
        let is_default = *stated == Origin::Create && found.as_ref().map_or_else(|| state.is_default(address), |(_, is_default)| Ok(*is_default))?;
        let taken = found.as_ref().filter(|_| is_new && !is_default).map(|(identity, _)| Origin::Adopt(Adoption { id: identity.id.clone(), .. }));
        let identity = match found {
            None if is_new && let Some(usable) = self.group(&native, address, Goal::Usable)? => Some(step.create(&usable as &dyn Supplier<Members>, ()).await?.identity),
            found => found.map(|(identity, _)| identity),
        };
        let held = group.recorded(identity.map(|identity| ObjectReference { identity, owner: None, account: None, scope: None }).or(acquired), request);
        let settled = step.change(supplier, &held, (), None).await?;
        let made = supplier.record(&settled, held.owner.filter(|_| !matches!(stated, Origin::Existing(_)))).await?;
        let outputs = object(step, &made, taken.as_ref().unwrap_or(stated))?.with(DEFAULT, &is_default)?;
        Ok(match step.change.address.segments() {
            [Segment::Network(name), Segment::Ingress] => outputs.with(INGRESS, &native.ingress(name.as_ref()))?,
            _ => outputs,
        })
    }

    async fn forward(&self, host: &Name, login: Option<&zirbana_ssh::Client>, group: &Group<'_>, identities: Identities<'_>, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let [server, forwarding] = [None, Some(Segment::Forwarding)].map(|part| machine_address(host, part));
        if let Some((client, (network, _))) = login.zip(self.members().find(|(_, member)| *member == host)) {
            let led = self.gateways().filter(|(gateway, _)| *gateway == host).map(|(_, to)| Ok(to));
            let left = self.left_behind(identities.state, &forwarding).map(destinations_of).flatten_ok();
            let settings = led.chain(left).map_ok(|to| (forwarding_key(to), "1".to_owned())).collect::<Result<_, DeploymentError>>()?;
            step.admit().await?;
            sysctl::reconcile(&zirbana_machine::Machine::from(client.clone()), &self.owner(network).simple().to_string(), &settings).await?;
        }
        let is_ours = identities.held(&server)?.is_some_and(|held| held.owner.is_some()) && self.environment.machines.iter().any(|held| held.id.name() == host && held.origin == Origin::Create);
        let is_reached = group.current().await?.is_some_and(|found| found.ready);
        (is_reached || is_ours).ok_or_else(|| unsupported_by(host, "the engine cannot change forwarding on a borrowed interface"))
    }

    // --- [REMOVAL]

    pub(crate) fn obsolete(&self, state: &Snapshot) -> BTreeSet<Address> {
        let is_obsolete = |address: &Address, record: &Record<Address>| match address.segments() {
            [Segment::Network(local), Segment::Peering(peer)] => self.declared(local).zip(self.declared(peer)).is_some_and(|(near, far)| !near.is_peered_with(far)),
            [Segment::Machine(host), Segment::Forwarding] =>
                self.gateways().all(|(gateway, _)| gateway != host) && self.members().any(|(_, member)| member == host) && self.left_behind(state, address).next().is_none(),
            [Segment::Network(name), Segment::Subnet(cidr), ..] => {
                let is_taken = self.declared(name).is_some_and(|network| network.subnets.iter().any(|held| overlap(&held.cidr, cidr)));
                is_taken && self.subnet(name, cidr).is_none() && (address.kind() == Kind::RouteTable || record.live().any(|request| request.work != json!([])))
            }
            _ => false,
        };
        state.records.iter().filter(|(address, record)| !record.is_vacant() && is_obsolete(address, record)).map(|(address, _)| address.clone()).collect()
    }

    fn left_behind<'state>(&self, state: &'state Snapshot, forwarding: &Address) -> impl Iterator<Item = &'state Request<Address>> {
        let is_left = move |address: &Address| matches!(address.segments(), [Segment::Network(network), Segment::Subnet(cidr), Segment::RouteTable] if self.subnet(network, cidr).is_none());
        state.records.iter().filter(move |(address, _)| is_left(address)).flat_map(|(_, record)| record.live()).filter(move |request| request.dependencies.contains(forwarding))
    }

    async fn replaced(&self, state: &Snapshot, network: &Vpc) -> Result<BTreeSet<Address>, DeploymentError> {
        let whole = Address::from(&network.id);
        let leaving = self.obsolete(state).into_iter().filter(|address| whole.contains(address) && address.kind() != Kind::Peering).collect::<BTreeSet<_>>();
        for address in &leaving {
            let reason = match state.record(address) {
                _ if let Some(held) = state.protection(address) => Some(format!("{held} is protected")),
                Some(record) if record.current.is_none() || record.open().is_some_and(|open| open.action != Action::Remove) => Some("a request for it is unfinished".to_owned()),
                _ if state.is_borrowed(address) || state.is_adopted(address)? => Some("this environment did not create it".to_owned()),
                _ if state.is_default(address)? => Some("the default subnet belongs to its network".to_owned()),
                _ if let Some(consumer) = consumer(state, address, &leaving) => Some(format!("{consumer} needs it")),
                _ => {
                    let staying = self.others(state, address, &[], None).await?;
                    (!staying.is_empty()).then(|| format!("it holds {}", staying.iter().join(", ")))
                }
            };
            reason.map_or(Ok(()), |reason| Err(refused(address, format!("has to leave first, as a new subnet takes over its range, and {reason}"))))?;
        }
        Ok(leaving)
    }

    pub(crate) async fn find(&self, state: &Snapshot, address: &Address) -> Result<Option<String>, DeploymentError> {
        let native = self.open(state.into()).await?;
        let Some(group) = self.group(&native, address, Goal::Absent)? else { return Ok(None) };
        let supplier: &dyn Supplier<Members> = &group;
        let found = match state.removable(address)? {
            Some(held) => supplier.recorded(&ObjectReference { owner: None, ..held }).await?,
            None => group.current().await?,
        };
        Ok(found.map(|found| found.identity.id))
    }

    pub(crate) async fn retire(&self, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let (address, recorded) = (&step.change.address, state.declaration(self.environment));
        let networks = recorded.networks.into_iter().filter(|network| self.declared(network.id.name()).is_some()).collect();
        let earlier = Topology { environment: &Environment { networks, ..recorded }, ..*self };
        let native = earlier.open(Identities::of(state, step)).await?;
        if let Some(group) = earlier.group(&native, address, Goal::Absent)? {
            step.remove(&group as &dyn Supplier<Members>, &group.recorded(state.removable(address)?, step.request.id)).await?;
        }
        Ok(Outputs::default())
    }
}

fn destinations_of(table: &Request<Address>) -> Result<BTreeSet<IpNet>, DeploymentError> { Ok(serde_path_to_error::deserialize(&table.work)?) }
