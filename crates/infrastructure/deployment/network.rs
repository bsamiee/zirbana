use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::join_all;
use futures::{StreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::{Subnet, Vpc};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Ingress;
use zirbana_accounts::Identity;
use zirbana_compute::machines::NetworkAttachment;
use zirbana_virtual_networks::Networks;
use zirbana_virtual_networks::networks::Machine;
use zirbana_virtual_networks::resources::IngressRule;
use zirbana_virtual_networks::topology::{self, Action, NatSpec, NetworkSpec, Observed, Part, ResourceKey, Source, SubnetSpec};

use self::group::{Goal, Group};
use self::internet_access::InternetAccess;
use crate::accounts::Accounts;
use crate::journal::{OperationAction, OperationId, OperationTarget};
use crate::provisioning::{Provisioning, Steps, allocation, intent, intents, refused};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, ownership};

// --- [MODULES] -------------------------------------------------------------------------

pub mod connectivity;
mod forwarding;
mod group;
pub mod internet_access;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    pub observed: Observed,
    pub changes: Vec<(ResourceKey, Action)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub internet_access: Option<InternetAccess>,
}

#[derive(Clone, Copy)]
pub(crate) struct Topology<'deployment> {
    pub backend: &'deployment Name,
    pub environment: &'deployment Environment,
    pub accounts: &'deployment Accounts,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'deployment> Topology<'deployment> {
    fn owner(&self, network: &Name) -> Uuid { Uuid::new_v5(&ownership::owner(&ownership::project(self.backend, self.environment.id.name())), network.to_string().as_bytes()) }

    pub(crate) fn provided(&self) -> impl Iterator<Item = &'deployment Vpc> + use<'deployment> { self.environment.networks.iter().filter(|network| network.provider.is_some()) }

    fn declared(&self, name: &Name) -> Option<&'deployment Vpc> { self.provided().find(|network| network.id.name() == name) }

    async fn clients(&self) -> Vec<(&'deployment Vpc, Result<Arc<dyn Networks>, DeploymentError>)> {
        let clients = self.environment.networks.iter().map(async |declared| match &declared.provider {
            Some(provider) => Some((declared, self.accounts.networks(provider, declared.id.name()).await.map_err(DeploymentError::from))),
            None => declared.subnets.iter().any(|subnet| !subnet.routes.is_empty()).then(|| (declared, Err(refuse(declared.id.name(), "subnet-scoped routes need a provider")))),
        });
        join_all(clients).await.into_iter().flatten().collect()
    }

    fn native(&self, clients: Vec<(&'deployment Vpc, Arc<dyn Networks>)>, state: Option<&Snapshot>, rules: impl Fn(&Vpc) -> BTreeSet<IngressRule>) -> Result<topology::Topology, DeploymentError> {
        let ids = clients.iter().map(|(declared, _)| &declared.id).collect::<BTreeSet<_>>();
        let specs = clients.iter().map(|(declared, _)| {
            let subnets = declared.subnets.iter().map(|subnet| {
                let routes = subnet.routes.iter().map(|route| (route.to, Some(route.via.name().to_string())));
                let target = OperationTarget::SubnetRouteTable { network: declared.id.name().clone(), subnet: subnet.cidr };
                let recorded = state.map(|state| intents::<BTreeSet<IpNet>>(state, &target)).transpose()?;
                let withdrawn = recorded.into_iter().flatten().flatten().map(|destination| (destination, None));
                let nat = subnet.nat.as_ref().map(|nat| NatSpec { source: source(&nat.origin), size: nat.size, addresses: nat.address.into_iter().collect(), ..NatSpec::default() });
                let spec = SubnetSpec {
                    source: source(&subnet.origin),
                    location: subnet.location.clone(),
                    machines: subnet.machines.iter().map(|machine| machine.name().to_string()).collect(),
                    routes: withdrawn.chain(routes).collect(),
                    nat,
                };
                Ok((subnet.cidr, spec))
            });
            let spec = NetworkSpec {
                owner: self.owner(declared.id.name()),
                source: source(&declared.origin),
                prefixes: declared.blocks.iter().copied().collect(),
                subnets: subnets.collect::<Result<_, DeploymentError>>()?,
                peers: declared.peers.iter().filter(|peer| ids.contains(peer)).map(|peer| peer.name().to_string()).collect(),
                ingress: (declared.origin == Origin::Create).then(|| rules(declared)),
            };
            Ok(spec)
        });
        let specs = specs.collect::<Result<Vec<_>, DeploymentError>>()?;
        let networks = core::iter::zip(clients, specs).map(|((declared, networks), spec)| (declared.id.name().to_string(), networks, spec));
        Ok(topology::Topology::new(networks, state.map_or_default(|state| self.machines(state)))?)
    }

    async fn open(&self, state: &Snapshot, rules: impl Fn(&Vpc) -> BTreeSet<IngressRule>) -> Result<topology::Topology, DeploymentError> {
        let clients = self.clients().await.into_iter().map(|(declared, networks)| Ok((declared, networks?))).collect::<Result<_, DeploymentError>>()?;
        self.native(clients, Some(state), rules)
    }

    fn machines(&self, state: &Snapshot) -> BTreeMap<String, Machine> {
        let placed = self.environment.machines.iter().filter_map(|machine| {
            let held = state.contents.servers.get(machine.id.name())?;
            let id = held.id.clone()?;
            let zone = machine.capacity.provider_scope().and_then(|scope| scope.location.zone()).map(str::to_owned);
            let identity = Identity { immutable: held.immutable_id.clone().unwrap_or_else(|| id.clone()), id };
            Some((machine.id.name().to_string(), Machine { identity, zone }))
        });
        placed.collect()
    }

    // --- [OBSERVATION]

    pub(crate) async fn observe(&self, state: Option<&Snapshot>, ingress: Option<&Ingress>, bound: NonZero<usize>) -> Result<BTreeMap<Name, Result<Network, DeploymentError>>, DeploymentError> {
        let (opened, unavailable): (Vec<_>, Vec<_>) = self.clients().await.into_iter().partition_map(|(declared, networks)| match networks {
            Ok(networks) => itertools::Either::Left((declared, networks)),
            Err(error) => itertools::Either::Right((declared.id.name().clone(), Err(error))),
        });
        let names = opened.iter().map(|(declared, _)| *declared).collect::<Vec<_>>();
        let native = self.native(opened, state, |network| internet_access::rules(self.environment, network, ingress))?;
        let observed = stream::iter(names).map(async |declared| (declared.id.name().clone(), self.observe_network(&native, declared, ingress).await)).buffer_unordered(bound.get());
        Ok(observed.chain(stream::iter(unavailable)).collect().await)
    }

    async fn observe_network(&self, native: &topology::Topology, declared: &Vpc, ingress: Option<&Ingress>) -> Result<Network, DeploymentError> {
        let name = declared.id.name().to_string();
        let keys = native.keys().into_iter().filter(|key| key.network == name).collect::<Vec<_>>();
        let observed = native.observe(keys.iter().cloned()).await?;
        let changes = keys.into_iter().map(|key| Ok(native.action(&key, &observed, observed.get(&key))?.map(|action| (key, action))));
        let changes = changes.filter_map(Result::transpose).collect::<Result<Vec<_>, DeploymentError>>()?;
        let closings = native.closings(&name, &observed).map(|key| (key, Action::Delete));
        let firewall = observed.get(&ResourceKey { part: Part::Firewall, network: name.clone() });
        let internet_access = firewall.and_then(|found| InternetAccess::of(self.environment, declared, ingress, found));
        let changes = changes.into_iter().chain(closings).collect();
        Ok(Network { observed, changes, internet_access })
    }

    // --- [RECONCILIATION]

    pub(crate) fn unattachable(&self) -> impl Iterator<Item = (Address, DeploymentError)> {
        let memberships = grouped::<_, _, Vec<_>>(self.members().map(|(network, machine)| (machine.name(), [network])));
        let shared = memberships.into_iter().filter(|(_, networks)| networks.len() > 1);
        shared.map(|(machine, networks)| {
            let reason = format!("subnets of {} require multiple network interfaces", networks.into_iter().format(" and "));
            (Segment::Machine(machine.clone()).into(), refuse(machine, reason))
        })
    }

    pub(crate) async fn converge(&self, target: &OperationTarget, planned: Option<&Network>, run: &Provisioning<'_>) -> Result<Vec<(Name, NetworkAttachment)>, DeploymentError> {
        let native = self.open(&run.state(), |_| BTreeSet::new()).await?;
        let keys = self.keys(&native, target);
        let stands = |reviewed: &&Network| {
            let is_open = run.state().journal().unsettled().any(|(id, _)| id.target == *target);
            let is_held = matches!(allocation(&run.state(), target), Ok(Some(_)));
            !is_open && is_held && !keys.is_empty() && keys.iter().all(|key| reviewed.observed.contains_key(key) && reviewed.changes.iter().all(|(changed, _)| changed != key))
        };
        let standing = planned.filter(stands);
        if standing.is_none() && !keys.is_empty() {
            Box::pin(self.ensure(&native, target, run)).await?.ok_or_else(|| refused(target, "is not ready"))?;
        }
        let OperationTarget::Subnet { network, subnet } = target else { return Ok(Vec::new()) };
        let [parent, segment] = [Part::Network, Part::Subnet(*subnet)].map(|part| ResourceKey { part, network: network.to_string() });
        let read;
        let observed = match standing {
            Some(reviewed) => &reviewed.observed,
            None => {
                read = native.observe([segment.clone()]).await?;
                &read
            }
        };
        let (parent, segment) = observed.get(&parent).zip(observed.get(&segment)).ok_or_else(|| refused(target, "is not visible yet"))?;
        let gateways = self.gateways().collect::<BTreeSet<_>>();
        let attachments = self.subnet(network, *subnet).into_iter().flat_map(|subnet| &subnet.machines).filter_map(|machine| {
            let provider = native.provider(network.as_ref())?;
            let attachment = NetworkAttachment { provider, network: parent.identity.id.clone(), subnet: segment.identity.id.clone(), ip_forwarding: gateways.contains(machine.name()) };
            Some((machine.name().clone(), attachment))
        });
        Ok(attachments.collect())
    }

    pub(crate) async fn admit_operators<'plan>(&self, planned: impl Iterator<Item = (&'plan Name, &'plan Network)>, run: &Provisioning<'_>) -> Result<(), DeploymentError> {
        let excluded = planned.filter_map(|(name, network)| Some((name, network.internet_access.as_ref().filter(|access| !access.admits_operators())?))).collect::<BTreeMap<_, _>>();
        if excluded.is_empty() {
            return Ok(());
        }
        let native = self.open(&run.state(), |network| excluded.get(network.id.name()).map_or_default(|access| access.desired.clone())).await?;
        for name in excluded.into_keys() {
            self.admit(&native, name, run).await?;
        }
        Ok(())
    }

    pub(crate) async fn admit_public(&self, network: &Name, ingress: Option<&Ingress>, planned: Option<&Network>, run: &Provisioning<'_>) -> Result<(), DeploymentError> {
        let is_open = run.state().journal().unsettled().any(|(id, _)| id.target == OperationTarget::InternetAccess(network.clone()));
        let admits = |access: &InternetAccess| access.ready && access.desired.iter().all(|rule| access.observed.admits(rule));
        if !is_open && planned.and_then(|planned| planned.internet_access.as_ref()).is_some_and(admits) {
            return Ok(());
        }
        let native = self.open(&run.state(), |opened| internet_access::rules(self.environment, opened, ingress)).await?;
        self.admit(&native, network, run).await?.ok_or_else(|| refused(&OperationTarget::InternetAccess(network.clone()), "has rules that are not open yet"))
    }

    async fn admit(&self, native: &topology::Topology, network: &Name, run: &Provisioning<'_>) -> Result<bool, DeploymentError> {
        let target = OperationTarget::InternetAccess(network.clone());
        let keys = self.keys(native, &target);
        let desired = keys.iter().filter_map(|key| if let Part::Ingress(rule) = key.part { Some(rule) } else { None }).collect::<BTreeSet<_>>();
        let group = Group { topology: native, keys, identity: None, goal: Goal::Stated };
        let is_pending = run.state().journal().unsettled_for(&target, OperationAction::Apply).is_some();
        if group.keys.is_empty() || !is_pending && group.is_reached(group.read().await?.as_ref()) {
            return Ok(true);
        }
        let steps = Steps { intent: serde_json::to_value(desired)?, repeats: true, ..group.steps() };
        Ok(run.converge(&run.operation(&target, OperationAction::Apply), steps).await?.is_ready())
    }

    pub(crate) async fn close(&self, network: &Name, ingress: Option<&Ingress>, run: &Provisioning<'_>) -> Result<(), DeploymentError> {
        let native = self.open(&run.state(), |opened| internet_access::rules(self.environment, opened, ingress)).await?;
        let observed = native.observe([ResourceKey { part: Part::Firewall, network: network.to_string() }]).await?;
        let keys = native.closings(network.as_ref(), &observed).collect::<Vec<_>>();
        if keys.is_empty() {
            return Ok(());
        }
        let group = Group { topology: &native, keys, identity: None, goal: Goal::Absent };
        let id = run.operation(&OperationTarget::InternetAccess(network.clone()), OperationAction::Detach);
        let closed = run.converge(&id, Steps { repeats: true, ..group.steps() }).await?;
        closed.is_ready().ok_or_else(|| refused(&id.target, "still holds rules the definition closes"))
    }

    pub(crate) async fn forward(&self, machine: &Id<{ Kind::Machine }>, connection: Option<&zirbana_ssh::Client>, run: &Provisioning<'_>) -> Result<(), DeploymentError> {
        let enabled = self.gateways().any(|gateway| gateway == machine.name());
        if let Some(connection) = connection.filter(|_| enabled) {
            forwarding::reconcile_guest(self, connection, run, machine).await?;
        }
        let native = self.open(&run.state(), |_| BTreeSet::new()).await?;
        Box::pin(forwarding::reconcile_interface(self, &native, machine, enabled, run)).await.map(drop)
    }

    pub(crate) fn obsolete_peerings(&self, state: &Snapshot) -> BTreeSet<(Name, Name)> {
        let (peerings, journal) = (self.peerings(), state.journal());
        let recorded = journal.iter().filter_map(|(id, _)| if let OperationTarget::Peering { network, peer } = &id.target { Some((&id.target, (network.clone(), peer.clone()))) } else { None });
        let obsolete = recorded.filter(|(target, pair)| !peerings.contains(pair) && self.declared(&pair.0).is_some() && self.declared(&pair.1).is_some() && journal.current(target).is_some());
        obsolete.map(|(_, pair)| pair).collect()
    }

    async fn ensure(&self, native: &topology::Topology, target: &OperationTarget, run: &Provisioning<'_>) -> Result<bool, DeploymentError> {
        let goal = if matches!(target, OperationTarget::Nat { .. }) { Goal::Usable } else { Goal::Stated };
        let group = Group { topology: native, keys: self.keys(native, target), identity: None, goal };
        let is_adopted = match target {
            OperationTarget::VirtualNetwork(network) => self.declared(network).is_some_and(|declared| declared.origin != Origin::Create),
            OperationTarget::Subnet { network, subnet } =>
                self.subnet(network, *subnet).is_some_and(|declared| declared.origin != Origin::Create) || group.read().await?.is_some_and(|held| held.is_default()),
            OperationTarget::Nat { network, subnet } => self.subnet(network, *subnet).and_then(|declared| declared.nat.as_ref()).is_some_and(|nat| nat.origin != Origin::Create),
            _ => false,
        };
        let is_ready = match target {
            OperationTarget::SubnetRouteTable { network, subnet } => {
                let destinations = native.destinations(network.as_ref(), *subnet).collect::<BTreeSet<_>>();
                let steps = Steps { intent: serde_json::to_value(destinations)?, repeats: true, ..group.steps() };
                run.ensure((target, OperationAction::Attach, true), steps).await?.is_some()
            }
            OperationTarget::Peering { .. } => run.ensure((target, OperationAction::Create, false), Steps { repeats: true, ..group.steps() }).await?.is_some(),
            _ => run.ensure((target, if is_adopted { OperationAction::Adopt } else { OperationAction::Create }, false), group.steps()).await?.is_some(),
        };
        let resized = Group { goal: Goal::Stated, ..group };
        match target {
            OperationTarget::Nat { .. } if is_ready && !resized.is_reached(resized.read().await?.as_ref()) =>
                Ok(run.converge(&run.operation(target, OperationAction::Resize), Steps { repeats: true, ..resized.steps() }).await?.is_ready()),
            _ => Ok(is_ready),
        }
    }

    // --- [REMOVAL]

    pub(crate) async fn find(&self, state: &Snapshot, target: &OperationTarget) -> Result<Option<String>, DeploymentError> {
        let native = self.open(state, |_| BTreeSet::new()).await?;
        let group = Group { topology: &native, keys: self.keys(&native, target), identity: None, goal: Goal::Absent };
        let found = group.read().await?;
        allocation(state, target)?.map_or(Ok(()), |held| held.check(target, found.as_ref()))?;
        Ok(found.map(|found| found.identity.id))
    }

    pub(crate) async fn remove(&self, target: &OperationTarget, run: &Provisioning<'_>) -> Result<OperationId, DeploymentError> {
        let native = self.open(&run.state(), |_| BTreeSet::new()).await?;
        let keys = self.keys(&native, target);
        (!keys.is_empty()).ok_or_else(|| refused(target, "is no part of a declared provider network"))?;
        let identity = allocation(&run.state(), target)?.and_then(|held| held.identity);
        let group = Group { topology: &native, keys, identity, goal: Goal::Absent };
        run.retire(target, Steps { repeats: true, ..group.steps() }).await
    }

    // --- [RECOVERY]

    pub(crate) async fn repair(&self, claim: &Claim, id: &OperationId, connection: Option<&zirbana_ssh::Client>) -> Result<bool, DeploymentError> {
        let opened = intent::<BTreeSet<IngressRule>>(&claim.state(), id);
        let run = Provisioning::observing(claim, id.revision);
        match &id.target {
            target if id.action == OperationAction::Retire => match self.remove(target, &run).await {
                Ok(_) | Err(DeploymentError::Resource { .. }) => Ok(run.state().journal().get(id).is_some_and(|entry| entry.outcome().is_some())),
                Err(error) => Err(error),
            },
            OperationTarget::GuestForwarding(machine) => {
                let connection = connection.ok_or_else(|| refuse(machine.name(), "the recorded network gateway is unavailable"))?;
                forwarding::reconcile_guest(self, connection, &run, machine).await
            }
            OperationTarget::InternetAccess(_) if id.action == OperationAction::Detach => Ok(false),
            OperationTarget::InternetAccess(network) => {
                let desired = opened?.unwrap_or_default();
                let native = self.open(&run.state(), |_| desired.clone()).await?;
                self.admit(&native, network, &run).await
            }
            OperationTarget::Gateway(machine) => {
                let native = self.open(&run.state(), |_| BTreeSet::new()).await?;
                forwarding::reconcile_interface(self, &native, machine, id.action == OperationAction::Attach, &run).await
            }
            target => {
                let native = self.open(&run.state(), |_| BTreeSet::new()).await?;
                self.ensure(&native, target, &run).await
            }
        }
    }

    // --- [ADDRESSES]

    fn subnet(&self, network: &Name, prefix: IpNet) -> Option<&'deployment Subnet> { self.declared(network)?.subnets.iter().find(|subnet| subnet.cidr == prefix) }

    pub(crate) fn gateways(&self) -> impl Iterator<Item = &'deployment Name> + use<'deployment> {
        self.provided().flat_map(|network| &network.subnets).flat_map(|subnet| &subnet.routes).map(|route| route.via.name())
    }

    pub(crate) fn members(&self) -> impl Iterator<Item = (&'deployment Name, &'deployment Id<{ Kind::Machine }>)> + use<'deployment> {
        self.provided().flat_map(|network| network.subnets.iter().flat_map(|subnet| &subnet.machines).map(move |machine| (network.id.name(), machine)))
    }

    pub(crate) fn peerings(&self) -> BTreeSet<(Name, Name)> {
        self.provided().flat_map(|local| local.peers.iter().map(move |peer| (local.id.name().min(peer.name()).clone(), local.id.name().max(peer.name()).clone()))).collect()
    }

    fn keys(&self, native: &topology::Topology, target: &OperationTarget) -> Vec<ResourceKey> {
        let key = |network: &Name, part| ResourceKey { part, network: network.to_string() };
        let keys = match target {
            OperationTarget::VirtualNetwork(network) => vec![key(network, Part::Network)],
            OperationTarget::Subnet { network, subnet } => vec![key(network, Part::Subnet(*subnet))],
            OperationTarget::Nat { network, subnet } => vec![key(network, Part::NatGateway(*subnet))],
            OperationTarget::SubnetRouteTable { network, subnet } => vec![key(network, Part::RouteTable(*subnet))],
            OperationTarget::Peering { network, peer } => vec![key(peer, Part::Peering(network.to_string())), key(network, Part::Peering(peer.to_string()))],
            OperationTarget::Gateway(machine) => self.members().filter(|(_, member)| *member == machine).map(|(network, _)| key(network, Part::IpForwarding(machine.name().to_string()))).collect(),
            OperationTarget::InternetAccess(network) => native.keys().into_iter().filter(|held| held.network == network.as_ref() && matches!(held.part, Part::Firewall | Part::Ingress(_))).collect(),
            _ => Vec::new(),
        };
        keys.into_iter().filter(|held| native.provider(&held.network).is_some()).collect()
    }
}

fn source(origin: &Origin) -> Source {
    match origin {
        Origin::Create => Source::Create,
        Origin::Existing(id) => Source::Read(id.clone()),
        Origin::Adopt(id) => Source::Adopt(id.clone()),
    }
}

fn refuse(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }
