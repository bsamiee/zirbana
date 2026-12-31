use core::ops::{ControlFlow, RangeInclusive};
use core::{iter, net::IpAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{TryFutureExt, TryStreamExt};
use ipnet::IpNet;
use itertools::iproduct;
use nonempty_collections::NEBTreeSet;
use secrecy::{ExposeSecret, SecretString};
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_accounts::{Deadline, Identity, Intent, Mutations, ObjectReference, Observation, Owner, Pending, ProviderError, Supplier};
use zirbana_machine::commands::shell;
use zirbana_machine::facts::Distribution;
use zirbana_machine::facts::network::{Address, Interface};
use zirbana_machine::files::Content;
use zirbana_machine::packages::{Repository, Software};
use zirbana_machine::{Machine, sysctl};

use crate::access::{Caller, Connection, Protocol};
use crate::mesh::{Departure, Detachment, Driver, Enrollment, Membership, MeshError, Policies, Prerequisite};
use crate::peers::{Change, Peer};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

pub(crate) struct Client {
    pub(crate) software: Software<'static>,
    pub(crate) repository: fn(&Distribution) -> Option<Repository>,
    pub(crate) unit: &'static str,
    pub(crate) resume: &'static [&'static str],
    pub(crate) status: &'static [&'static str],
    pub(crate) state: &'static str,
    pub(crate) remains: &'static [&'static str],
}

impl Client {
    async fn install(&self, machine: &Machine, within: Duration) -> Result<(), MeshError> {
        match self.report::<IgnoredAny>(machine).await {
            Ok(_) => return Ok(()),
            Err(MeshError::Detached { reason: Detachment::Absent, .. }) => self.software.install(machine, self.repository, within).await?,
            Err(MeshError::Detached { .. }) => (),
            Err(error) => return Err(error),
        }
        Ok(machine.root().exec(["systemctl", "enable", "--now", "--", self.unit]).await.map(drop)?)
    }

    pub(crate) async fn report<Report: DeserializeOwned>(&self, machine: &Machine) -> Result<Report, MeshError> {
        const STATUS: &str = r#"
            unit=$1 state=$2
            shift 2
            command -v -- "$1" >/dev/null || exit 0
            systemctl --quiet is-active -- "$unit" || { test ! -e "$state" || echo; exit 0; }
            exec "$@""#;
        let words = iter::chain([self.unit, self.state], self.status.iter().copied());
        match machine.root().exec(shell(STATUS).args(words)).await?.as_slice() {
            [] => Err(MeshError::detached(machine.host(), None, Detachment::Absent)),
            b"\n" => Err(MeshError::detached(machine.host(), None, Detachment::Stopped)),
            report => Ok(machine.decode(&format!("status of {}", self.unit), report)?),
        }
    }

    pub(crate) async fn log_in(machine: &Machine, command: impl IntoIterator<Item = String>, key: &SecretString) -> Result<(), MeshError> {
        Ok(machine.root().open(shell(r#"cat | "$@""#).args(command)).await?.success(key.expose_secret().as_bytes()).await.map(drop)?)
    }

    pub(crate) async fn clear(&self, machine: &Machine) -> Result<(), MeshError> {
        const DISABLE: &str = r#"
            systemctl cat -- "$1" >/dev/null 2>&1 || exit 0
            exec systemctl disable --now -- "$1""#;
        machine.root().exec(shell(DISABLE).args([self.unit])).await?;
        Ok(machine.root().place(iter::chain([self.state], self.remains.iter().copied()).map(|folder| (folder, Content::Absent))).await.map(drop)?)
    }
}

// --- [ACCESS]

#[derive(Debug, Clone)]
pub(crate) struct Opening {
    pub(crate) protocol: Option<Protocol>,
    pub(crate) ports: RangeInclusive<u16>,
}

pub(crate) fn listed<Native>(
    stated: &BTreeSet<Connection<Caller>>,
    peers: &[Native],
    id: impl Fn(&Native) -> &str,
    is_at: impl Fn(&Native, IpAddr) -> bool,
) -> (BTreeSet<Connection>, BTreeSet<Connection>) {
    let resolved = stated.iter().filter_map(|Connection { from, to, protocol, first_port, last_port }| {
        let from = match from {
            Caller::Member(member) => member.clone(),
            Caller::At(address) => peers.iter().find(|peer| is_at(peer, *address)).map(|peer| Identity { id: id(peer).to_owned(), immutable: id(peer).to_owned() })?,
        };
        Some(Connection { from, to: to.clone(), protocol: *protocol, first_port: *first_port, last_port: *last_port })
    });
    let is_listed = |member: &Identity| peers.iter().any(|peer| id(peer) == member.id);
    resolved.partition(|Connection { from, to, .. }| is_listed(from) && is_listed(to))
}

pub(crate) fn members<Native>(connections: &BTreeSet<Connection>, find: impl Fn(&Identity) -> Option<Native>) -> BTreeMap<&Identity, Native> {
    connections.iter().flat_map(|Connection { from, to, .. }| [from, to]).filter_map(|member| Some((member, find(member)?))).collect()
}

pub(crate) fn exceed(connections: &BTreeSet<Connection>, sources: &[&Identity], targets: &[&Identity], openings: &[Opening]) -> bool {
    let is_declared = |source: &Identity, target: &Identity, Opening { protocol, ports }: &Opening| {
        let mut between = connections.iter().filter(|connection| connection.from == *source && connection.to == *target && *protocol == Some(connection.protocol));
        between.any(|connection| connection.first_port <= *ports.start() && *ports.end() <= connection.last_port)
    };
    iproduct!(sources, targets, openings).any(|(source, target, opening)| source != target && !is_declared(source, target, opening))
}

// --- [NETWORKS]

#[async_trait]
pub(crate) trait ControlPlane: Policies {
    const CLIENT: Client;
    const RANGES: &'static [IpNet] = &[];

    async fn missing(&self) -> Result<BTreeSet<Prerequisite>, ProviderError>;

    async fn identify(&self, machine: &Machine) -> Result<Observation<Peer>, MeshError>;

    async fn log_in(&self, machine: &Machine, enrollment: &Enrollment<'_>) -> Result<(), MeshError>;

    async fn configure(&self, machine: &Machine, enrollment: &Enrollment<'_>, member: &Identity) -> Result<(), MeshError>;

    async fn log_out(&self, machine: &Machine, requests: &BTreeSet<Uuid>, is_member: bool) -> Result<bool, MeshError>;

    async fn discard(&self, request: Uuid) -> Result<(), ProviderError>;
}

#[async_trait]
impl<Network: ControlPlane> Driver for Network {
    async fn prerequisites(&self) -> Result<BTreeSet<Prerequisite>, MeshError> { Ok(self.missing().await?) }

    async fn enroll(&self, machine: &Machine, enrollment: &Enrollment<'_>) -> Result<Membership, MeshError> {
        const EARLY_BINDS: [&str; 2] = ["net.ipv4.ip_nonlocal_bind", "net.ipv6.ip_nonlocal_bind"];
        let deadline = Deadline::after(enrollment.within);
        Self::CLIENT.install(machine, deadline.left()).await?;
        let attached = attach(self, machine, enrollment, deadline).await;
        let discarded = self.discard(enrollment.request).await;
        let membership = attached?;
        discarded?;
        let profile = Owner::name(Self::CLIENT.software.name, enrollment.request);
        let known = sysctl::observe(machine, &profile, EARLY_BINDS).await?.live;
        sysctl::reconcile(machine, &profile, &known.into_keys().map(|key| (key, "1".to_owned())).collect()).await?;
        Ok(membership)
    }

    async fn observe(&self, machine: &Machine) -> Result<Membership, MeshError> {
        let supplier: &dyn Supplier<Peer> = self;
        let peer = self.identify(machine).await?;
        let member = supplier.record(&peer, peer.owning_request()).await?;
        if !peer.observed.approved {
            return Err(MeshError::detached(machine.host(), Some(member), Detachment::Unapproved));
        }
        let attached = Interface::observe(machine).await?.into_iter().find_map(|Interface { name, addresses, .. }| {
            let bindable = addresses.iter().filter(|address| !address.duplicate_detection.tentative && peer.observed.addresses.contains(&address.ip));
            let assigned = bindable.map(Address::network).collect::<Vec<_>>();
            let ranges = IpNet::aggregate(&Self::RANGES.iter().copied().chain(assigned.iter().map(IpNet::trunc)).collect());
            Some((name, NEBTreeSet::try_from_set(assigned.iter().map(IpNet::addr).collect())?, ranges))
        });
        match attached {
            Some((interface, addresses, ranges)) => Ok(Membership { member, name: peer.name.unwrap_or_default(), interface, addresses, ranges: ranges.into_iter().collect() }),
            None => Err(MeshError::detached(machine.host(), Some(member), Detachment::Starting)),
        }
    }

    async fn withdraw(&self, request: Uuid, member: Option<&ObjectReference>, machine: Option<&Machine>) -> Result<Departure, MeshError> {
        let (supplier, client): (&dyn Supplier<Peer>, _) = (self, Self::CLIENT.software.name);
        let users = match machine {
            Some(machine) => {
                sysctl::reconcile(machine, &Owner::name(client, request), &BTreeMap::new()).await?;
                sysctl::owners(machine, client).await?.iter().filter_map(|owner| Owner::named(client, owner)?.request()).collect()
            }
            None => BTreeSet::new(),
        };
        let login = match machine.filter(|_| member.is_none() || !users.is_empty()) {
            Some(machine) => match self.identify(machine).await {
                Ok(peer) => Some(supplier.record(&peer, peer.owning_request()).await?),
                Err(MeshError::Detached { reason: Detachment::Absent | Detachment::Elsewhere(_), .. }) => None,
                Err(MeshError::Detached { member: login, .. }) => login.map(|login| *login).or_else(|| member.cloned()),
                Err(error) => return Err(error),
            },
            None => None,
        };
        let shared = login.as_ref().filter(|_| !users.is_empty()).map(|login| login.identity.clone());
        let member = member.or(login.as_ref()).filter(|member| member.owner.is_some() && shared.as_ref() != Some(&member.identity));
        let requests = member.and_then(|member| member.owner).into_iter().chain([request]).collect::<BTreeSet<_>>();
        if let Some(member) = member {
            supplier.remove(member, request).await?;
        }
        let peers = supplier.discover().try_collect::<Vec<_>>().await?;
        let enrolled = peers.iter().filter(|peer| peer.owning_request().is_some_and(|owner| requests.contains(&owner)) && shared.as_ref() != Some(&peer.identity));
        let removals = enrolled.map(async |peer| {
            let member = ObjectReference::new::<Peer>(peer.identity.clone(), peer.owning_request());
            supplier.submit(&Intent::Remove(&member), Some(peer), request).await
        });
        Mutations::new().then(removals).await?;
        if let Some(machine) = machine
            && shared.is_none()
            && self.log_out(machine, &requests, member.is_some()).await?
        {
            Self::CLIENT.clear(machine).await?;
        }
        for &owner in &requests {
            self.discard(owner).await?;
        }
        Ok(Departure { shared_by: shared.map_or_default(|_| users), ..Departure::default() })
    }

    fn policies(&self) -> Option<&dyn Policies> { Some(self) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn attach<Network: ControlPlane>(network: &Network, machine: &Machine, enrollment: &Enrollment<'_>, deadline: Deadline) -> Result<Membership, MeshError> {
    let (supplier, request, login): (&dyn Supplier<Peer>, _, _) = (network, enrollment.request, OnceCell::new());
    let settle = async || -> Result<ControlFlow<Membership, Pending<MeshError>>, MeshError> {
        let observed = match network.observe(machine).await {
            Err(MeshError::Detached { member: None, reason: Detachment::Absent | Detachment::Stopped, .. }) =>
                login.get_or_try_init(|| network.log_in(machine, enrollment)).and_then(|()| network.observe(machine)).await,
            Err(MeshError::Detached { member: Some(_), reason: Detachment::Stopped, .. }) => machine.root().exec(Network::CLIENT.resume).err_into().and_then(|_| network.observe(machine)).await,
            Err(MeshError::Detached { member: Some(member), reason: Detachment::Unapproved, .. }) if member.owner == Some(request) =>
                supplier.change(&member, &Change::Approval(true), request).err_into().and_then(|_| network.observe(machine)).await,
            observed => observed,
        };
        match observed {
            Err(elsewhere @ MeshError::Detached { reason: Detachment::Elsewhere(_), .. }) => Err(elsewhere),
            Err(reason @ MeshError::Detached { .. }) => Ok(ControlFlow::Continue(Pending { reason, after: None })),
            membership => membership.map(ControlFlow::Break),
        }
    };
    let membership = deadline.poll(settle, |last| last.unwrap_or_else(|| MeshError::detached(machine.host(), None, Detachment::Absent))).await?;
    if membership.member.owner == Some(request) {
        network.configure(machine, enrollment, &membership.member.identity).await?;
    }
    Ok(membership)
}
