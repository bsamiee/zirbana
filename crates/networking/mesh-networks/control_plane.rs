use core::{iter, net::IpAddr, ops::ControlFlow, ptr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{TryFutureExt, TryStreamExt};
use ipnet::IpNet;
use itertools::{Itertools, iproduct};
use nonempty_collections::NEBTreeSet;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_accounts::{Deadline, Identity, Mutations, ObjectReference, Observation, Owner, Pending, ProviderError, Supplier};
use zirbana_machine::commands::shell;
use zirbana_machine::facts::Distribution;
use zirbana_machine::facts::network::{Address, Interface};
use zirbana_machine::files::Content;
use zirbana_machine::packages::{Repository, Software};
use zirbana_machine::{Machine, sysctl};

use crate::access::{Caller, Connection, Protocol, Rules};
use crate::mesh::{Departure, Detachment, Driver, Enrollment, Membership, MeshError, Prerequisite, Revision};
use crate::peers::{Change, Peer};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[derive(Deserialize)]
pub(crate) struct EnrollmentKey {
    key: SecretString,
}

pub(crate) struct Client {
    pub(crate) software: Software<'static>,
    pub(crate) repository: fn(&Distribution) -> Option<Repository>,
    pub(crate) unit: &'static str,
    pub(crate) status: &'static [&'static str],
    pub(crate) state: &'static str,
    pub(crate) remains: &'static [&'static str],
}

impl Client {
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

    pub(crate) async fn log_in(machine: &Machine, command: impl IntoIterator<Item = String>, EnrollmentKey { key }: EnrollmentKey) -> Result<(), MeshError> {
        Ok(machine.root().open(shell(r#"cat | "$@""#).args(command)).await?.success(key.expose_secret().as_bytes()).await.map(drop)?)
    }

    async fn install(&self, machine: &Machine, within: Duration) -> Result<(), MeshError> {
        match self.report::<IgnoredAny>(machine).await {
            Ok(_) => return Ok(()),
            Err(MeshError::Detached { reason: Detachment::Absent, .. }) => self.software.install(machine, self.repository, within).await?,
            Err(MeshError::Detached { .. }) => (),
            Err(error) => return Err(error),
        }
        Ok(machine.root().exec(["systemctl", "enable", "--now", "--", self.unit]).await.map(drop)?)
    }

    async fn clear(&self, machine: &Machine) -> Result<(), MeshError> {
        const DISABLE: &str = r#"
            systemctl cat -- "$1" >/dev/null 2>&1 || exit 0
            exec systemctl disable --now -- "$1""#;
        machine.root().exec(shell(DISABLE).args([self.unit])).await?;
        Ok(machine.root().place(iter::chain([self.state], self.remains.iter().copied()).map(|folder| (folder, Content::Absent))).await.map(drop)?)
    }
}

// --- [ACCESS]

#[async_trait]
pub(crate) trait Policies: Supplier<Peer> {
    type Document: Send + Sync;

    async fn access(&self) -> Result<Access<Self::Document>, ProviderError>;
    async fn write(&self, access: &Access<Self::Document>, difference: Difference<'_>, rules: Rules) -> Result<Revision<'_>, ProviderError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{from} to {to} on {protocol}")]
pub(crate) struct Way<'peer> {
    pub(crate) from: &'peer str,
    pub(crate) to: &'peer str,
    pub(crate) protocol: Protocol,
}

pub(crate) struct Rule {
    pub(crate) owner: Option<Uuid>,
    pub(crate) openings: Vec<([BTreeSet<String>; 2], Vec<Protocol>)>,
    pub(crate) id: String,
    pub(crate) name: String,
}

impl Rule {
    fn ways(&self, is_included: impl Fn(&str) -> bool) -> impl Iterator<Item = Way<'_>> {
        self.openings.iter().flat_map(move |(ends, protocols)| {
            let [from, to] = ends.each_ref().map(|peers| peers.iter().map(String::as_str).filter(|peer| is_included(peer)).collect::<Vec<_>>());
            iproduct!(from, to, protocols).filter(|(from, to, _)| from != to).map(|(from, to, &protocol)| Way { from, to, protocol })
        })
    }
}

pub(crate) struct Access<Document> {
    pub(crate) peers: BTreeMap<String, BTreeSet<IpAddr>>,
    pub(crate) rules: Vec<Rule>,
    pub(crate) document: Document,
}

impl<Document> Access<Document> {
    fn compare<'access>(&'access self, owner: Uuid, connections: &'access BTreeSet<Connection>) -> (Difference<'access>, Rules) {
        let resolved = connections.iter().filter_map(|connection| {
            let from = match &connection.from {
                Caller::Member(member) => &member.id,
                Caller::At(address) => self.peers.iter().find(|(_, addresses)| addresses.contains(address))?.0,
            };
            (*from != connection.to.id).then_some((Way { from, to: &connection.to.id, protocol: connection.protocol }, connection))
        });
        let (declared, unlisted) = resolved.partition::<BTreeMap<_, _>, _>(|(way, _)| [way.from, way.to].iter().all(|peer| self.peers.contains_key(*peer)));
        let own = self.rules.iter().filter(|rule| rule.owner == Some(owner));
        let granted = own.clone().filter_map(|rule| Some((rule.ways(|_| true).exactly_one().ok()?, rule))).filter(|(way, _)| declared.contains_key(way)).collect::<BTreeMap<_, _>>();
        let obsolete = own.filter(|rule| !granted.values().any(|granting| ptr::eq(*granting, *rule))).collect::<Vec<_>>();
        let missing = declared.iter().filter(|(way, _)| !granted.contains_key(way)).map(|(way, connection)| (*way, *connection)).collect::<BTreeMap<_, _>>();

        let members = declared.keys().flat_map(|way| [way.from, way.to]).collect::<BTreeSet<_>>();
        let is_declared = |way: Way<'_>| {
            let open = declared.keys().filter(|open| [open.from, open.to] == [way.from, way.to]).map(|open| open.protocol);
            way.protocol.without(open.chain([Protocol::Icmp])).is_empty()
        };
        let wider = self.rules.iter().filter(|rule| rule.owner.is_none() && !rule.ways(|peer| members.contains(peer)).all(is_declared));
        let rules = Rules {
            missing: missing.values().copied().cloned().collect(),
            unlisted: unlisted.into_values().cloned().collect(),
            obsolete: obsolete.iter().map(|rule| rule.name.clone()).collect(),
            wider: wider.map(|rule| rule.name.clone()).collect(),
            external: None,
        };
        (Difference { owner, declared: declared.into_keys().collect(), missing: missing.into_keys().collect(), obsolete }, rules)
    }
}

pub(crate) struct Difference<'access> {
    pub(crate) owner: Uuid,
    pub(crate) declared: BTreeSet<Way<'access>>,
    pub(crate) missing: BTreeSet<Way<'access>>,
    pub(crate) obsolete: Vec<&'access Rule>,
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
    async fn take_over(&self, machine: &Machine, owner: Uuid, request: Uuid) -> Result<(), MeshError>;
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
        let (supplier, client, within): (&dyn Supplier<Peer>, _, _) = (self, Self::CLIENT.software.name, self.limits().step);
        let users = match machine {
            Some(machine) => {
                sysctl::reconcile(machine, &Owner::name(client, request), &BTreeMap::new()).await?;
                sysctl::owners(machine, client).await?.iter().filter_map(|owner| Owner::named(client, owner)?.request()).collect()
            }
            None => BTreeSet::new(),
        };
        let login = match machine.filter(|_| member.is_none() || !users.is_empty()) {
            Some(machine) => match self.observe(machine).await {
                Ok(membership) => Some(membership.member),
                Err(MeshError::Detached { reason: Detachment::Absent | Detachment::Elsewhere(_), .. }) => None,
                Err(MeshError::Detached { member: login, .. }) => login.map(|login| *login).or_else(|| member.cloned()),
                Err(error) => return Err(error),
            },
            None => None,
        };
        let shared = login.as_ref().filter(|_| !users.is_empty()).map(|login| login.identity.clone());
        let ending = member.or(login.as_ref()).filter(|ending| ending.owner.is_some() && shared.as_ref() != Some(&ending.identity));
        let owner = ending.and_then(|ending| ending.owner);
        let requests = owner.into_iter().chain([request]).collect::<BTreeSet<_>>();
        match (member.and(ending), owner.filter(|owner| *owner != request).zip(machine)) {
            (Some(recorded), _) => drop(supplier.remove(recorded, request, within).await?),
            (None, Some((owner, machine))) => self.take_over(machine, owner, request).await?,
            (None, None) => (),
        }
        let peers = supplier.discover().try_collect::<Vec<_>>().await?;
        let enrolled = peers.iter().filter(|peer| peer.owning_request().is_some_and(|owner| requests.contains(&owner)) && shared.as_ref() != Some(&peer.identity));
        let removals = enrolled.map(async |peer| {
            let member = ObjectReference::new::<Peer>(peer.identity.clone(), peer.owning_request());
            supplier.remove(&member, request, within).await.map(drop)
        });
        Mutations::new().then(removals).await?;
        if let Some(machine) = machine
            && shared.is_none()
            && self.log_out(machine, &requests, ending.is_some()).await?
        {
            Self::CLIENT.clear(machine).await?;
        }
        for &owner in &requests {
            self.discard(owner).await?;
        }
        Ok(Departure { shared_by: shared.map_or_default(|_| users), ..Departure::default() })
    }

    fn supplier(&self) -> Option<&dyn Supplier<Peer>> { Some(self) }

    async fn revise(&self, owner: Uuid, connections: &BTreeSet<Connection>) -> Result<Revision<'_>, ProviderError> {
        let access = self.access().await?;
        let (difference, rules) = access.compare(owner, connections);
        if difference.missing.is_empty() && difference.obsolete.is_empty() { Ok(Revision { rules, write: None }) } else { self.write(&access, difference, rules).await }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn attach<Network: ControlPlane>(network: &Network, machine: &Machine, enrollment: &Enrollment<'_>, deadline: Deadline) -> Result<Membership, MeshError> {
    let (supplier, request, login): (&dyn Supplier<Peer>, _, _) = (network, enrollment.request, OnceCell::new());
    let settle = async || -> Result<ControlFlow<Membership, Pending<MeshError>>, MeshError> {
        let observed = match network.observe(machine).await {
            Err(MeshError::Detached { member: None, reason: Detachment::Absent | Detachment::Stopped, .. }) =>
                login.get_or_try_init(|| network.log_in(machine, enrollment)).and_then(|()| network.observe(machine)).await,
            Err(MeshError::Detached { member: Some(_), reason: Detachment::Stopped, .. }) =>
                machine.root().exec([Network::CLIENT.software.name, "up"]).err_into().and_then(|_| network.observe(machine)).await,
            Err(MeshError::Detached { member: Some(member), reason: Detachment::Unapproved, .. }) if member.owner == Some(request) =>
                supplier.change(&member, &Change::Approval(true), request, deadline.left()).err_into().and_then(|_| network.observe(machine)).await,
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
