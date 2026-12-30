use core::{net::IpAddr, ops::ControlFlow};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::OptionFuture;
use ipnet::IpNet;
use nonempty_collections::NEBTreeSet;
use secrecy::SecretString;
use uuid::Uuid;
use zirbana_accounts::{Deadline, Identity, ObjectReference, Observation, Owner, Pending, ProviderError, Supplier};
use zirbana_machine::facts::network::Interface;
use zirbana_machine::{Machine, MachineError, sysctl};

use self::clients::Client;
use crate::mesh::{Departure, Detachment, Driver, Enrollment, Membership, MeshError, Prerequisite, Presence};
use crate::peers::{Change, Peer};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod clients;
pub(crate) mod openings;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Login = ControlFlow<Presence, Observation<Peer>>;

#[async_trait]
pub(crate) trait ControlPlane: Supplier<Peer> {
    const CLIENT: Client;

    fn ranges(assigned: BTreeSet<IpNet>) -> BTreeSet<IpNet>;

    async fn missing(&self) -> Result<BTreeSet<Prerequisite>, ProviderError>;

    async fn identify(&self, machine: &Machine) -> Result<Login, MeshError>;

    async fn issue_key(&self, enrollment: &Enrollment<'_>) -> Result<SecretString, ProviderError>;

    async fn log_in(&self, machine: &Machine, enrollment: &Enrollment<'_>, key: &SecretString) -> Result<(), MeshError>;

    async fn resume(&self, _: &Machine) -> Result<(), MachineError> { Ok(()) }

    async fn configure(&self, machine: &Machine, enrollment: &Enrollment<'_>, member: &Identity) -> Result<(), MeshError>;

    async fn enrolled(&self, request: Uuid) -> Result<Vec<String>, ProviderError>;

    async fn log_out(&self, machine: &Machine, requests: &BTreeSet<Uuid>, is_member: bool) -> Result<(), MeshError>;

    async fn discard(&self, request: Uuid) -> Result<(), ProviderError>;
}

#[async_trait]
impl<Network: ControlPlane> Driver for Network {
    async fn prerequisites(&self) -> Result<BTreeSet<Prerequisite>, MeshError> { Ok(self.missing().await?) }

    async fn enroll(&self, machine: &Machine, enrollment: &Enrollment<'_>) -> Result<Membership, MeshError> {
        let deadline = Deadline::after(enrollment.within);
        Self::CLIENT.install(machine, deadline.left()).await?;
        let attached = attach(self, machine, enrollment, deadline).await;
        let discarded = self.discard(enrollment.request).await;
        let membership = attached?;
        discarded?;
        admit_early_binds::<Self>(machine, enrollment.request).await?;
        Ok(membership)
    }

    async fn observe(&self, machine: &Machine) -> Result<Presence, MeshError> {
        let peer = match self.identify(machine).await? {
            ControlFlow::Break(presence) => return Ok(presence),
            ControlFlow::Continue(peer) => peer,
        };
        let supplier: &dyn Supplier<Peer> = self;
        let member = supplier.record(&peer, peer.owning_request()).await?;
        let attachment = if peer.observed.approved { Attachment::observe(machine, &peer.observed.addresses).await?.ok_or(Detachment::Starting) } else { Err(Detachment::Unapproved) };
        Ok(match attachment {
            Err(reason) => Presence::Detached { member: Some(member), reason },
            Ok(Attachment { interface, addresses, assigned }) => {
                let name = peer.name.unwrap_or_default();
                Presence::Attached(Membership { member, name, interface, addresses, ranges: Self::ranges(assigned) })
            }
        })
    }

    async fn withdraw(&self, request: Uuid, member: Option<&ObjectReference>, machine: Option<&Machine>) -> Result<Departure, MeshError> {
        let supplier: &dyn Supplier<Peer> = self;
        let users = OptionFuture::from(machine.map(|machine| end_use::<Self>(machine, request))).await.transpose()?.unwrap_or_default();
        let login = OptionFuture::from(machine.filter(|_| member.is_none() || !users.is_empty()).map(|machine| login(self, machine, member))).await.transpose()?.flatten();
        let shared = login.as_ref().filter(|_| !users.is_empty()).map(|login| login.identity.clone());
        let member = member.or(login.as_ref()).filter(|member| member.owner.is_some() && shared.as_ref() != Some(&member.identity));
        let requests = member.and_then(|member| member.owner).into_iter().chain([request]).collect::<BTreeSet<_>>();
        if let Some(member) = member {
            supplier.remove(member, request).await?;
        }
        for &owner in &requests {
            for id in self.enrolled(owner).await?.into_iter().filter(|id| shared.as_ref().is_none_or(|shared| shared.id != *id)) {
                supplier.remove(&ObjectReference::new::<Peer>(Identity { immutable: id.clone(), id }, Some(owner)), request).await?;
            }
        }
        if let Some(machine) = machine.filter(|_| shared.is_none()) {
            self.log_out(machine, &requests, member.is_some()).await?;
        }
        for &owner in &requests {
            self.discard(owner).await?;
        }
        Ok(Departure { shared_by: shared.map_or_default(|_| users), ..Departure::default() })
    }
}

struct Attachment {
    interface: String,
    addresses: NEBTreeSet<IpAddr>,
    assigned: BTreeSet<IpNet>,
}

impl Attachment {
    async fn observe(machine: &Machine, addresses: &BTreeSet<IpAddr>) -> Result<Option<Self>, MachineError> {
        let interfaces = Interface::observe(machine).await?;
        Ok(interfaces.into_iter().find_map(|interface| {
            let bindable = interface.addresses.iter().filter(|address| !address.duplicate_detection.tentative && addresses.contains(&address.network.addr()));
            let assigned = bindable.map(|address| address.network).collect::<BTreeSet<_>>();
            let addresses = NEBTreeSet::try_from_set(assigned.iter().map(IpNet::addr).collect())?;
            Some(Self { interface: interface.name, addresses, assigned })
        }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ATTACHMENT]

async fn attach(network: &impl ControlPlane, machine: &Machine, enrollment: &Enrollment<'_>, deadline: Deadline) -> Result<Membership, MeshError> {
    let request = enrollment.request;
    let elsewhere = |network| MeshError::Elsewhere { host: machine.host().into_owned(), network };
    match settled_login(network, machine, deadline).await? {
        ControlFlow::Break(Presence::Elsewhere { network }) => return Err(elsewhere(network)),
        ControlFlow::Break(Presence::Detached { member: Some(_), .. }) => deadline.run(network.resume(machine)).await.unwrap_or(Ok(()))?,
        ControlFlow::Break(Presence::Absent | Presence::Detached { member: None, .. }) => {
            let key = network.issue_key(enrollment).await?;
            deadline.run(network.log_in(machine, enrollment, &key)).await.unwrap_or(Ok(()))?;
        }
        ControlFlow::Break(Presence::Exposed(_) | Presence::Attached(_)) | ControlFlow::Continue(_) => (),
    }
    let settle = async || match network.observe(machine).await? {
        Presence::Exposed(membership) | Presence::Attached(membership) => Ok(ControlFlow::Break(membership)),
        Presence::Elsewhere { network } => Err(elsewhere(network)),
        Presence::Detached { member: Some(member), reason: reason @ Detachment::Unapproved } if member.owner == Some(request) => {
            let supplier: &dyn Supplier<Peer> = network;
            supplier.change(&member, &Change::Approval(true), request).await?;
            Ok(ControlFlow::Continue(pending(machine, reason)))
        }
        Presence::Detached { reason, .. } => Ok(ControlFlow::Continue(pending(machine, reason))),
        Presence::Absent => Ok(ControlFlow::Continue(pending(machine, Detachment::Starting))),
    };
    let membership = deadline.poll(settle, |last| last.unwrap_or_else(|| detached(machine, Detachment::Starting))).await?;
    if membership.member.owner == Some(request) {
        network.configure(machine, enrollment, &membership.member.identity).await?;
    }
    Ok(membership)
}

pub(crate) async fn settled_login(network: &impl ControlPlane, machine: &Machine, deadline: Deadline) -> Result<Login, MeshError> {
    let identify = async || match network.identify(machine).await? {
        ControlFlow::Break(Presence::Detached { member: None, reason: reason @ (Detachment::Starting | Detachment::Unlisted) }) => Ok(ControlFlow::Continue(pending(machine, reason))),
        login => Ok(ControlFlow::Break(login)),
    };
    deadline.poll(identify, |last| last.unwrap_or_else(|| detached(machine, Detachment::Starting))).await
}

fn pending(machine: &Machine, reason: Detachment) -> Pending<MeshError> { Pending { reason: detached(machine, reason), after: None } }

fn detached(machine: &Machine, reason: Detachment) -> MeshError { MeshError::Detached { host: machine.host().into_owned(), reason } }

async fn login(network: &impl ControlPlane, machine: &Machine, recorded: Option<&ObjectReference>) -> Result<Option<ObjectReference>, MeshError> {
    let supplier: &dyn Supplier<Peer> = network;
    match network.identify(machine).await? {
        ControlFlow::Continue(peer) => Ok(Some(supplier.record(&peer, peer.owning_request()).await?)),
        ControlFlow::Break(Presence::Detached { member, .. }) => Ok(member.or_else(|| recorded.cloned())),
        ControlFlow::Break(Presence::Absent | Presence::Elsewhere { .. } | Presence::Exposed(_) | Presence::Attached(_)) => Ok(None),
    }
}

// --- [USERS]

async fn admit_early_binds<Network: ControlPlane>(machine: &Machine, request: Uuid) -> Result<(), MachineError> {
    const KEYS: [&str; 2] = ["net.ipv4.ip_nonlocal_bind", "net.ipv6.ip_nonlocal_bind"];
    let profile = Owner::name(Network::CLIENT.software.name, request);
    let sysctl::Observation { live, .. } = sysctl::observe(machine, &profile, KEYS).await?;
    let settings = live.into_keys().map(|key| (key, "1".to_owned())).collect::<BTreeMap<_, _>>();
    sysctl::reconcile(machine, &profile, &settings).await.map(drop)
}

async fn end_use<Network: ControlPlane>(machine: &Machine, request: Uuid) -> Result<BTreeSet<Uuid>, MachineError> {
    let client = Network::CLIENT.software.name;
    sysctl::reconcile(machine, &Owner::name(client, request), &BTreeMap::new()).await?;
    let owners = sysctl::owners(machine, client).await?;
    Ok(owners.iter().filter_map(|owner| Owner::named(client, owner)?.request()).collect())
}
