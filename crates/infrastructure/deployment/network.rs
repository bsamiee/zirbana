use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::join_all;
use futures::{StreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::{Subnet, Vpc};
use zirbana::route::Ingress;
use zirbana_accounts::Identity;
use zirbana_compute::machines::NetworkAttachment;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget};
use zirbana_virtual_networks::Networks;
use zirbana_virtual_networks::networks::Machine;
use zirbana_virtual_networks::resources::IngressRule;
use zirbana_virtual_networks::topology::{self, Action, NatSpec, NetworkSpec, Observed, Part, ResourceKey, Source, SubnetSpec};

use self::group::{Goal, Group};
use self::internet_access::InternetAccess;
use crate::accounts::Accounts;
use crate::provisioning::{Provisioning, Steps, allocation, intent, intents, refused};
use crate::record::Deployed;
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

    fn provided(&self) -> impl Iterator<Item = &'deployment Vpc> + use<'deployment> { self.environment.networks.iter().filter(|network| network.provider.is_some()) }

    fn declared(&self, name: &Name) -> Option<&'deployment Vpc> { self.provided().find(|network| network.name == *name) }

    async fn clients(&self) -> Vec<(&'deployment Vpc, Result<Arc<dyn Networks>, DeploymentError>)> {
        let clients = self.environment.networks.iter().map(async |declared| match &declared.provider {
            Some(provider) => Some((declared, self.accounts.networks(provider, &declared.name).await.map_err(DeploymentError::from))),
            None => declared.subnets.iter().any(|subnet| !subnet.routes.is_empty()).then(|| (declared, Err(refuse(&declared.name, "subnet-scoped routes need a provider")))),
        });
        join_all(clients).await.into_iter().flatten().collect()
    }

    fn native(
        &self,
        clients: Vec<(&'deployment Vpc, Arc<dyn Networks>)>,
        state: Option<&Snapshot<Deployed>>,
        rules: impl Fn(&Vpc) -> BTreeSet<IngressRule>,
    ) -> Result<topology::Topology, DeploymentError> {
        let names = clients.iter().map(|(declared, _)| &declared.name).collect::<BTreeSet<_>>();
        let specs = clients.iter().map(|(declared, _)| {
            let subnets = declared.subnets.iter().map(|subnet| {
                let routes = subnet.routes.iter().map(|route| (route.to, Some(route.via.name().to_string())));
                let target = OperationTarget::SubnetRouteTable { network: declared.name.clone(), subnet: subnet.cidr };
                let recorded = state.map(|state| intents::<BTreeSet<IpNet>>(state, &target)).transpose()?;
                let withdrawn = recorded.into_iter().flatten().flatten().map(|destination| (destination, None));
                let nat = subnet.nat.as_ref().map(|nat| NatSpec {
                    source: nat.existing.clone().map_or(Source::Create, Source::Adopt),
                    uplink: nat.uplink.map(IpNet::V4),
                    size: nat.size,
                    addresses: nat.address.into_iter().collect(),
                    ..NatSpec::default()
                });
                let spec = SubnetSpec {
                    source: subnet.existing.clone().map_or(Source::Create, Source::Read),
                    location: subnet.location.clone(),
                    machines: subnet.machines.iter().map(|machine| machine.name().to_string()).collect(),
                    routes: withdrawn.chain(routes).collect(),
                    nat,
                };
                Ok((subnet.cidr, spec))
            });
            let existing = declared.provider.as_ref().and_then(|provider| provider.existing());
            let spec = NetworkSpec {
                owner: self.owner(&declared.name),
                source: existing.map_or(Source::Create, |id| Source::Read(id.to_owned())),
                prefixes: declared.blocks.iter().copied().collect(),
                subnets: subnets.collect::<Result<_, DeploymentError>>()?,
                peers: declared.peers.iter().filter(|peer| names.contains(peer)).map(ToString::to_string).collect(),
                ingress: existing.is_none().then(|| rules(declared)),
            };
            Ok(spec)
        });
        let specs = specs.collect::<Result<Vec<_>, DeploymentError>>()?;
        let networks = core::iter::zip(clients, specs).map(|((declared, networks), spec)| (declared.name.to_string(), networks, spec));
        Ok(topology::Topology::new(networks, state.map_or_default(|state| self.machines(state)))?)
    }

    async fn open(&self, state: &Snapshot<Deployed>, rules: impl Fn(&Vpc) -> BTreeSet<IngressRule>) -> Result<topology::Topology, DeploymentError> {
        let clients = self.clients().await.into_iter().map(|(declared, networks)| Ok((declared, networks?))).collect::<Result<_, DeploymentError>>()?;
        self.native(clients, Some(state), rules)
    }

    fn machines(&self, state: &Snapshot<Deployed>) -> BTreeMap<String, Machine> {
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

    pub(crate) async fn observe(
        &self,
        state: Option<&Snapshot<Deployed>>,
        ingress: Option<&Ingress>,
        bound: NonZero<usize>,
    ) -> Result<BTreeMap<Name, Result<Network, DeploymentError>>, DeploymentError> {
        let (opened, unavailable): (Vec<_>, Vec<_>) = self.clients().await.into_iter().partition_map(|(declared, networks)| match networks {
            Ok(networks) => itertools::Either::Left((declared, networks)),
            Err(error) => itertools::Either::Right((declared.name.clone(), Err(error))),
        });
        let names = opened.iter().map(|(declared, _)| *declared).collect::<Vec<_>>();
        let native = self.native(opened, state, |network| internet_access::rules(self.environment, network, ingress))?;
        let observed = stream::iter(names).map(async |declared| (declared.name.clone(), self.observe_network(&native, declared, ingress).await)).buffer_unordered(bound.get());
        Ok(observed.chain(stream::iter(unavailable)).collect().await)
    }

    async fn observe_network(&self, native: &topology::Topology, declared: &Vpc, ingress: Option<&Ingress>) -> Result<Network, DeploymentError> {
        let name = declared.name.to_string();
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

    pub(crate) async fn prepare(&self, ingress: Option<&Ingress>, run: &mut Provisioning<'_, '_>) -> Result<(BTreeMap<Name, NetworkAttachment>, BTreeSet<(Name, Name)>), DeploymentError> {
        let memberships = grouped::<_, _, Vec<_>>(self.provided().flat_map(|network| network.subnets.iter().flat_map(|subnet| &subnet.machines).map(|machine| (machine.name(), [&network.name]))));
        if let Some((machine, networks)) = memberships.into_iter().find(|(_, networks)| networks.len() > 1) {
            return Err(refuse(machine, format!("subnets of {} require multiple network interfaces", networks.into_iter().format(" and "))));
        }
        let native = self.open(run.state(), |network| internet_access::rules(self.environment, network, ingress)).await?;
        let (mut attachments, mut failures) = (BTreeMap::new(), Vec::new());
        for declared in self.provided() {
            let created = Box::pin(self.create(&native, declared, run)).await;
            attachments.extend(keep(&mut failures, &declared.name, created)?.into_iter().flatten());
        }
        settled(core::mem::take(&mut failures))?;
        let mut peerings = BTreeSet::new();
        for (network, peer) in self.peerings() {
            let connected = Box::pin(self.ensure(&native, &OperationTarget::Peering { network: network.clone(), peer: peer.clone() }, run)).await;
            peerings.extend(keep(&mut failures, &network, connected)?.filter(|is_ready| *is_ready).map(|_| (network, peer)));
        }
        settled(core::mem::take(&mut failures))?;
        for (declared, subnet) in self.provided().flat_map(|network| network.subnets.iter().map(move |subnet| (network, subnet))) {
            let translated = Box::pin(self.translate(&native, declared, subnet, run)).await;
            keep(&mut failures, &declared.name, translated)?;
        }
        settled(failures).map(|()| (attachments, peerings))
    }

    async fn create(&self, native: &topology::Topology, declared: &Vpc, run: &mut Provisioning<'_, '_>) -> Result<Vec<(Name, NetworkAttachment)>, DeploymentError> {
        let name = &declared.name;
        if !self.ensure(native, &OperationTarget::VirtualNetwork(name.clone()), run).await? {
            return Ok(Vec::new());
        }
        let gateways = self.gateways().collect::<BTreeSet<_>>();
        let (mut attachments, mut failures) = (Vec::new(), Vec::new());
        for subnet in &declared.subnets {
            let connected = self.ensure(native, &OperationTarget::Subnet { network: name.clone(), subnet: subnet.cidr }, run).await;
            if keep(&mut failures, name, connected)? != Some(true) {
                continue;
            }
            let [network, segment] = [Part::Network, Part::Subnet(subnet.cidr)].map(|part| ResourceKey { part, network: name.to_string() });
            let observed = native.observe([segment.clone()]).await?;
            let Some((network, segment)) = observed.get(&network).zip(observed.get(&segment)) else { continue };
            attachments.extend(subnet.machines.iter().map(|machine| {
                let attachment = NetworkAttachment {
                    provider: native.provider(name.as_ref())?,
                    network: network.identity.id.clone(),
                    subnet: segment.identity.id.clone(),
                    ip_forwarding: gateways.contains(machine.name()),
                };
                Some((machine.name().clone(), attachment))
            }));
        }
        settled(failures)?;
        self.admit(native, name, run).await?;
        Ok(attachments.into_iter().flatten().collect())
    }

    async fn translate(&self, native: &topology::Topology, declared: &Vpc, subnet: &Subnet, run: &mut Provisioning<'_, '_>) -> Result<(), DeploymentError> {
        let (network, prefix) = (declared.name.clone(), subnet.cidr);
        if subnet.nat.is_some() {
            self.ensure(native, &OperationTarget::Nat { network: network.clone(), subnet: prefix }, run).await?;
        }
        let table = ResourceKey { part: Part::RouteTable(prefix), network: network.to_string() };
        let waits = native.dependencies(&table).iter().any(|dependency| matches!(dependency.part, Part::IpForwarding(_)));
        if native.keys().contains(&table) && !waits {
            self.ensure(native, &OperationTarget::SubnetRouteTable { network, subnet: prefix }, run).await?;
        }
        Ok(())
    }

    pub(crate) async fn admit_operators<'plan>(&self, planned: impl Iterator<Item = (&'plan Name, &'plan Network)>, run: &mut Provisioning<'_, '_>) -> Result<(), DeploymentError> {
        let excluded = planned.filter_map(|(name, network)| Some((name, network.internet_access.as_ref().filter(|access| !access.admits_operators())?))).collect::<BTreeMap<_, _>>();
        if excluded.is_empty() {
            return Ok(());
        }
        let native = self.open(run.state(), |network| excluded.get(&network.name).map_or_default(|access| access.desired.clone())).await?;
        for name in excluded.into_keys() {
            self.admit(&native, name, run).await?;
        }
        Ok(())
    }

    async fn admit(&self, native: &topology::Topology, network: &Name, run: &mut Provisioning<'_, '_>) -> Result<bool, DeploymentError> {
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

    pub(crate) async fn close(&self, ingress: Option<&Ingress>, run: &mut Provisioning<'_, '_>) -> Result<(), DeploymentError> {
        let native = self.open(run.state(), |network| internet_access::rules(self.environment, network, ingress)).await?;
        for declared in self.provided().filter(|network| network.provider.as_ref().is_some_and(|provider| provider.existing().is_none())) {
            let name = declared.name.to_string();
            let observed = native.observe([ResourceKey { part: Part::Firewall, network: name.clone() }]).await?;
            let keys = native.closings(&name, &observed).collect::<Vec<_>>();
            if !keys.is_empty() {
                let group = Group { topology: &native, keys, identity: None, goal: Goal::Absent };
                let id = run.operation(&OperationTarget::InternetAccess(declared.name.clone()), OperationAction::Detach);
                let closed = run.converge(&id, Steps { repeats: true, ..group.steps() }).await?;
                closed.is_ready().ok_or_else(|| refused(&id.target, "still holds rules the definition closes"))?;
            }
        }
        Ok(())
    }

    pub(crate) async fn reconcile_routes(
        &self,
        attachments: &BTreeMap<Name, NetworkAttachment>,
        connections: &BTreeMap<Name, zirbana_ssh::Client>,
        run: &mut Provisioning<'_, '_>,
    ) -> Result<(), DeploymentError> {
        forwarding::reconcile_guests(self, connections, attachments, run).await?;
        let native = self.open(run.state(), |_| BTreeSet::new()).await?;
        let gateways = self.gateways().collect::<BTreeSet<_>>();
        let mut failures = Vec::new();
        for (network, machine) in self.members().filter(|(_, machine)| gateways.contains(machine.name())) {
            let forwarded = Box::pin(forwarding::reconcile_interface(self, &native, machine, true, run)).await;
            keep(&mut failures, network, forwarded)?;
        }
        settled(core::mem::take(&mut failures))?;
        for key in native.keys().into_iter().filter(|key| matches!(key.part, Part::RouteTable(_))) {
            let (Part::RouteTable(subnet), Some(declared)) = (&key.part, self.provided().find(|network| network.name.as_ref() == key.network)) else { continue };
            let routed = Box::pin(self.ensure(&native, &OperationTarget::SubnetRouteTable { network: declared.name.clone(), subnet: *subnet }, run)).await;
            keep(&mut failures, &declared.name, routed)?;
        }
        settled(core::mem::take(&mut failures))?;
        for (network, machine) in self.members().filter(|(_, machine)| !gateways.contains(machine.name())) {
            let released = Box::pin(forwarding::reconcile_interface(self, &native, machine, false, run)).await;
            keep(&mut failures, network, released)?;
        }
        settled(core::mem::take(&mut failures))?;
        let peerings = self.peerings();
        let journal = run.state().journal();
        let obsolete = journal.iter().filter_map(|(id, _)| match &id.target {
            OperationTarget::Peering { network, peer } => {
                let is_undeclared = self.declared(network).is_some() && self.declared(peer).is_some() && !peerings.contains(&(network.clone(), peer.clone()));
                (is_undeclared && journal.current(&id.target).is_some()).then(|| (id.target.clone(), network.clone()))
            }
            _ => None,
        });
        let obsolete = obsolete.unique_by(|(target, _)| target.to_string()).collect::<Vec<_>>();
        for (target, network) in obsolete {
            let removed = Box::pin(self.remove(&target, run)).await;
            keep(&mut failures, &network, removed)?;
        }
        settled(failures)
    }

    async fn ensure(&self, native: &topology::Topology, target: &OperationTarget, run: &mut Provisioning<'_, '_>) -> Result<bool, DeploymentError> {
        let goal = if matches!(target, OperationTarget::Nat { .. }) { Goal::Usable } else { Goal::Stated };
        let group = Group { topology: native, keys: self.keys(native, target), identity: None, goal };
        let is_adopted = match target {
            OperationTarget::VirtualNetwork(network) => self.declared(network).and_then(|declared| declared.provider.as_ref()?.existing()).is_some(),
            OperationTarget::Subnet { network, subnet } =>
                self.subnet(network, *subnet).is_some_and(|declared| declared.existing.is_some()) || group.read().await?.is_some_and(|held| held.is_default()),
            OperationTarget::Nat { network, subnet } => self.subnet(network, *subnet).and_then(|declared| declared.nat.as_ref()?.existing.as_ref()).is_some(),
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

    pub(crate) async fn find(&self, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<String>, DeploymentError> {
        let native = self.open(state, |_| BTreeSet::new()).await?;
        let group = Group { topology: &native, keys: self.keys(&native, target), identity: None, goal: Goal::Absent };
        let found = group.read().await?;
        allocation(state, target)?.map_or(Ok(()), |held| held.check(target, found.as_ref()))?;
        Ok(found.map(|found| found.identity.id))
    }

    pub(crate) async fn remove(&self, target: &OperationTarget, run: &mut Provisioning<'_, '_>) -> Result<OperationId, DeploymentError> {
        let native = self.open(run.state(), |_| BTreeSet::new()).await?;
        let keys = self.keys(&native, target);
        (!keys.is_empty()).ok_or_else(|| refused(target, "is no part of a declared provider network"))?;
        let identity = allocation(run.state(), target)?.and_then(|held| held.identity);
        let group = Group { topology: &native, keys, identity, goal: Goal::Absent };
        run.retire(target, Steps { repeats: true, ..group.steps() }).await
    }

    // --- [RECOVERY]

    pub(crate) async fn repair(&self, claim: &mut Claim<'_, Deployed>, id: &OperationId, connection: Option<&zirbana_ssh::Client>) -> Result<bool, DeploymentError> {
        let opened = intent::<BTreeSet<IngressRule>>(claim.state(), id);
        let mut run = Provisioning { claim, revision: id.revision, deadline: None };
        match &id.target {
            target if id.action == OperationAction::Retire => match self.remove(target, &mut run).await {
                Ok(_) | Err(DeploymentError::Resource { .. }) => Ok(run.state().journal().get(id).is_some_and(|entry| entry.outcome().is_some())),
                Err(error) => Err(error),
            },
            OperationTarget::GuestForwarding(machine) => {
                let connection = connection.ok_or_else(|| refuse(machine.name(), "the recorded network gateway is unavailable"))?;
                forwarding::repair_guest(self, connection, &mut run, machine).await
            }
            OperationTarget::InternetAccess(_) if id.action == OperationAction::Detach => Ok(false),
            OperationTarget::InternetAccess(network) => {
                let desired = opened?.unwrap_or_default();
                let native = self.open(run.state(), |_| desired.clone()).await?;
                self.admit(&native, network, &mut run).await
            }
            OperationTarget::Gateway(machine) => {
                let native = self.open(run.state(), |_| BTreeSet::new()).await?;
                forwarding::reconcile_interface(self, &native, machine, id.action == OperationAction::Attach, &mut run).await
            }
            target => {
                let native = self.open(run.state(), |_| BTreeSet::new()).await?;
                self.ensure(&native, target, &mut run).await
            }
        }
    }

    // --- [ADDRESSES]

    fn subnet(&self, network: &Name, prefix: IpNet) -> Option<&'deployment Subnet> { self.declared(network)?.subnets.iter().find(|subnet| subnet.cidr == prefix) }

    fn gateways(&self) -> impl Iterator<Item = &'deployment Name> + use<'deployment> {
        self.provided().flat_map(|network| &network.subnets).flat_map(|subnet| &subnet.routes).map(|route| route.via.name())
    }

    fn members(&self) -> impl Iterator<Item = (&'deployment Name, &'deployment zirbana::reference::Id<{ zirbana::reference::Kind::Machine }>)> + use<'deployment> {
        self.provided().flat_map(|network| network.subnets.iter().flat_map(|subnet| &subnet.machines).map(move |machine| (&network.name, machine)))
    }

    fn peerings(&self) -> BTreeSet<(Name, Name)> {
        self.provided().flat_map(|local| local.peers.iter().map(move |peer| (local.name.clone().min(peer.clone()), local.name.clone().max(peer.clone())))).collect()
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

fn keep<T>(failures: &mut Vec<(Name, DeploymentError)>, name: &Name, result: Result<T, DeploymentError>) -> Result<Option<T>, DeploymentError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error @ DeploymentError::Store(_)) => Err(error),
        Err(error) => {
            failures.push((name.clone(), error));
            Ok(None)
        }
    }
}

fn settled(failures: Vec<(Name, DeploymentError)>) -> Result<(), DeploymentError> {
    let failures = failures.into_iter().map(|(name, error)| (OperationTarget::VirtualNetwork(name), error)).collect();
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Provisioning(failures)))
}

fn refuse(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }
