use std::collections::BTreeSet;

use serde_json::{Map, Value};
use zirbana::reference::{Origin, Segment};
use zirbana_placement::services::{BucketPolicy, Delivery, MessageBinding};
use zirbana_provisioning::graph::{Action, Change, Charge, DataEffect, Interruption, Reason};
use zirbana_virtual_networks::topology::PartSpec;

use super::observation::ResourceObservation;
use crate::state::release::Contents;
use crate::state::work::databases::{Database, Endpoint, Share, ShareSettings};
use crate::state::work::duties::{Assignment, Duty};
use crate::state::work::filesystems::HostedFilesystem;
use crate::state::work::machines::{Daemon, Engine, HostKey};
use crate::state::work::networks::NetworkPart;
use crate::state::work::observed::permitted_loss;
use crate::state::work::servers::Server;
use crate::state::work::workloads::{Container, Process};
use crate::state::work::{Infrastructure, Work};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Work {
    // --- [COMPARISON]

    pub(crate) fn differences(&self, former: &Self) -> BTreeSet<String> {
        let changed = |next: &Map<String, Value>, prior: &Map<String, Value>| {
            let fields = next.keys().chain(prior.keys()).filter(|field| next.get(*field) != prior.get(*field));
            fields.cloned().collect::<BTreeSet<_>>()
        };
        match (self.settings(), former.settings()) {
            _ if self == former => BTreeSet::new(),
            (Value::Object(next), Value::Object(prior)) if next != prior => changed(&next, &prior),
            _ => BTreeSet::from(["its settings".to_owned()]),
        }
    }

    pub(crate) fn completes(&self, reviewed: &Self) -> bool {
        match (self, reviewed) {
            (Self::Daemon(current), Self::Daemon(prior)) if prior.platform.is_none() => *current == Daemon { platform: current.platform.clone(), ..prior.clone() },
            (Self::Duty(current), Self::Duty(prior)) if prior.platform.is_none() => *current == Duty { platform: current.platform.clone(), ..prior.clone() },
            (Self::Server(current), Self::Server(prior)) if prior.major.is_none() => *current == Server { major: current.major, ..prior.clone() },
            (Self::Endpoint(current), Self::Endpoint(prior)) if prior.connection.is_none() => *current == Endpoint { connection: current.connection.clone(), ..prior.clone() },
            (Self::Login(_), Self::Login(HostKey { key: None })) => true,
            (Self::Runtime(current), Self::Runtime(prior)) if prior.engine.id().is_none_or(|id| current.engine.id() == Some(id)) => current.upkeep == prior.upkeep,
            _ => self == reviewed,
        }
    }

    pub(crate) fn extends(&self, former: Option<&Self>) -> bool {
        match (self, former) {
            (Self::Database(next), Some(Self::Database(prior))) => (&next.name, &next.origin, &next.messages, &next.structure) != (&prior.name, &prior.origin, &prior.messages, &prior.structure),
            (Self::Share(next), Some(Self::Share(prior))) => (&next.name, &next.origin) != (&prior.name, &prior.origin),
            (Self::Message(next), Some(Self::Message(prior))) => next.name != prior.name,
            _ => false,
        }
    }

    pub(crate) const fn supersedes(&self) -> bool { matches!(self, Self::Membership(_) | Self::Release(_) | Self::Database(_) | Self::Endpoint(_) | Self::Message(_)) }

    pub(crate) fn adopted_login(&self) -> Option<(&str, &'static str)> {
        match self {
            Self::Database(Database { name, origin: Origin::Adopt(_), .. }) => Some((name, "a new password, so clients that hold the present one can no longer connect")),
            Self::Share(Share { name, origin: Origin::Adopt(_), settings: ShareSettings::Bucket(_) }) =>
                Some((name, "a new access key and ends all others, so clients that hold one can no longer connect")),
            _ => None,
        }
    }

    pub(crate) const fn is_empty_table(&self) -> bool { matches!(self, Self::Network(part) if part.is_empty_table()) }

    pub(crate) const fn stands_on_machines(&self) -> bool { matches!(self, Self::Filesystem(_) | Self::Export(_) | Self::Mount(_)) }

    pub(crate) const fn is_reconciled_endpoint(&self) -> bool { matches!(self, Self::Endpoint(Endpoint { declared: Some(_), .. })) }

    // --- [EFFECTS]

    pub(super) fn effects(
        &self,
        change: &Change<Infrastructure>,
        former: Option<&Self>,
        observation: Option<&ResourceObservation>,
        cost: Option<Vec<Charge>>,
    ) -> (Interruption, DataEffect, Option<Vec<Charge>>) {
        let subject = former.filter(|_| change.action == Action::Remove).unwrap_or(self);
        let (interrupts, alters) = match (subject, change.action) {
            (Self::Attachment(_), _) if matches!(change.address.root(), Segment::Address(_)) => (Interruption::Connections, DataEffect::None),
            (Self::Release(_) | Self::MountTarget(_), Action::Remove) => (Interruption::Service, DataEffect::Retained),
            (Self::None, Action::Remove) if matches!(change.address.segments(), [Segment::Daemon(_)]) => (Interruption::Service, DataEffect::Retained),
            (Self::HostedFilesystem(HostedFilesystem { origin: Origin::Create, .. }), Action::Remove) => (Interruption::Service, DataEffect::Deleted),
            _ => subject.impact(),
        };
        let observed = observation.and_then(|observation| observation.effects);
        match (change.action, &change.reason) {
            (Action::Keep | Action::Check | Action::Read, _) => (Interruption::None, DataEffect::None, Some(Vec::new())),
            (_, Reason::Declared(_)) if former.is_some_and(|former| self.applies_in_place(former)) => (Interruption::None, DataEffect::None, Some(Vec::new())),
            (_, Reason::Required(_)) if matches!(self, Self::Release(_)) && former == Some(self) => (Interruption::None, DataEffect::None, Some(Vec::new())),
            (Action::Adopt, Reason::Adopted(_)) => {
                let (interruption, data) = observed.unwrap_or((Interruption::None, DataEffect::Retained));
                (interruption.max(Interruption::Connections), data, cost)
            }
            _ if self.deletes(former) => (observed.map_or(interrupts, |(interruption, _)| interruption), DataEffect::Deleted, cost),
            _ if let Some((interruption, data)) = observed => (interruption, data, cost),
            (Action::Run, _) if matches!(self, Self::Process(_)) => (Interruption::None, DataEffect::Unknown, cost),
            (Action::Create | Action::Adopt | Action::Run, _) | (_, Reason::Missing) => (Interruption::None, if alters == DataEffect::Copied { alters } else { DataEffect::None }, cost),
            _ => (interrupts, alters, cost),
        }
    }

    fn applies_in_place(&self, former: &Self) -> bool {
        match (self, former) {
            (Self::Routes(next), Self::Routes(prior)) => next.hostnames == prior.hostnames,
            (Self::Process(next), Self::Process(prior)) => next.on == prior.on && !next.replaces(prior),
            (Self::Container(next @ Container { memory, cpus, keep_running, .. }), Self::Container(prior)) =>
                (memory == &prior.memory || memory.is_some())
                    && (cpus == &prior.cpus || cpus.is_some())
                    && *next == Container { memory: *memory, cpus: *cpus, keep_running: *keep_running, ..prior.clone() },
            (Self::Release(next), Self::Release(prior)) if next.routes != prior.routes => *next == Contents { routes: next.routes.clone(), identity: next.identity, ..prior.clone() },
            (Self::Membership(_), Self::Membership(_)) => true,
            _ => self == former,
        }
    }

    // --- [LIMITS]

    fn deletes(&self, former: Option<&Self>) -> bool {
        match (self, former) {
            (Self::Share(next), former) => {
                let prior = if let Some(Self::Share(prior)) = former { prior.policy() } else { None };
                let unlimited = BucketPolicy::default();
                let prior = prior.or_else(|| matches!(next.origin, Origin::Adopt(_)).then_some(&unlimited));
                next.policy().zip(prior).is_some_and(|(next, prior)| is_tighter(next.expire, prior.expire) || prior.lock && !next.lock)
            }
            (Self::Database(next), Some(Self::Database(prior))) => {
                let prior = |binding: &MessageBinding| prior.messages.iter().find(|held| held.name == binding.name);
                next.messages.iter().any(|binding| prior(binding).is_some_and(|prior| shortens(&binding.delivery, &prior.delivery)))
            }
            (Self::Message(next), Some(Self::Message(prior))) => shortens(&next.delivery, &prior.delivery),
            (Self::Duty(Duty { assignment: next, .. }), Some(Self::Duty(Duty { assignment: prior, .. }))) => match (next, prior) {
                (Assignment::Prune(next), Assignment::Prune(prior)) => next.tightens(prior),
                (Assignment::Archive(next), Assignment::Archive(prior)) => next.lock < prior.lock,
                (Assignment::Monitor(next), Assignment::Monitor(prior)) =>
                    next.collecting.as_ref().zip(prior.collecting.as_ref()).is_some_and(|(next, prior)| next.collection.keep.deletes_beyond(&prior.collection.keep)),
                _ => false,
            },
            _ => false,
        }
    }

    fn impact(&self) -> (Interruption, DataEffect) {
        match self {
            Self::Machine(_)
            | Self::Login(_)
            | Self::Retirement(_)
            | Self::Server(_)
            | Self::Disposal(_)
            | Self::Daemon(_)
            | Self::Duty(_)
            | Self::Parts(_)
            | Self::Takeover(_)
            | Self::ServerRecovery(_)
            | Self::Unexport(_)
            | Self::Unmount(_) => (Interruption::Service, DataEffect::Retained),
            Self::Detachment(detachment) if detachment.mount.is_some() => (Interruption::Service, DataEffect::Retained),
            Self::Process(_) | Self::Container(_) | Self::Release(_) | Self::HostedServer(_) => (Interruption::Connections, DataEffect::Retained),
            Self::Routes(_) | Self::Membership(_) => (Interruption::Connections, DataEffect::None),
            Self::Database(database) => (Interruption::Unknown, permitted_loss(database.structure.as_ref())),
            Self::Runtime(_) | Self::Effects(_) => (Interruption::Unknown, DataEffect::Retained),
            Self::Network(NetworkPart { spec: PartSpec::NatGateway { .. }, .. }) | Self::Account(_) | Self::Certificate(_) | Self::Disk(_) | Self::Address(_) | Self::Mesh(_) | Self::Cluster(_) =>
                (Interruption::None, DataEffect::None),
            Self::Snapshot(_) | Self::Image(_) | Self::Archive(_) | Self::Copying(_) | Self::CopiedServer(_) | Self::ArchiveServer(_) => (Interruption::None, DataEffect::Copied),
            Self::None
            | Self::Artifacts(_)
            | Self::Share(_)
            | Self::Message(_)
            | Self::Endpoint(_)
            | Self::RestoredServer(_)
            | Self::Filesystem(_)
            | Self::Volume(_)
            | Self::Attachment(_)
            | Self::Detachment(_)
            | Self::HostedFilesystem(_)
            | Self::MountTarget(_)
            | Self::Export(_)
            | Self::Mount(_)
            | Self::Network(_)
            | Self::Zone(_)
            | Self::ZoneMove(_)
            | Self::Tunnel(_)
            | Self::Ingress(_)
            | Self::Route(_)
            | Self::Load(_)
            | Self::Restoration(_)
            | Self::MachineAddition(_)
            | Self::MachineLoss(_)
            | Self::MachineChange(_)
            | Self::Rotation(_) => (Interruption::None, DataEffect::Retained),
        }
    }
}

impl Process {
    pub(crate) fn replaces(&self, former: &Self) -> bool {
        let Self { memory, cpus, api, on, keep, .. } = self;
        let is_updated = (memory == &former.memory || memory.is_some()) && (cpus == &former.cpus || cpus.is_some());
        let routed = self.routed && (former.routed || keep.live.is_some());
        !is_updated || *self != Self { on: on.clone(), api: api.clone(), memory: *memory, cpus: *cpus, routed, ..former.clone() }
    }
}

impl Engine {
    pub(crate) fn id(&self) -> Option<&str> {
        match self {
            Self::Running { id, .. } => id.as_deref(),
            Self::Unread | Self::Missing { .. } => None,
        }
    }
}

impl Share {
    const fn policy(&self) -> Option<&BucketPolicy> {
        match (&self.settings, &self.origin) {
            (ShareSettings::Bucket(policy), Origin::Create | Origin::Adopt(_)) => Some(policy),
            (ShareSettings::Bucket(_), Origin::Existing(_)) | (ShareSettings::Prefix | ShareSettings::Identity(_), _) => None,
        }
    }
}

fn shortens(next: &Delivery, former: &Delivery) -> bool {
    match (next, former) {
        (Delivery::Queue { retention, .. }, Delivery::Queue { retention: former, .. }) => retention < former,
        (Delivery::Stream { retention, size, .. }, Delivery::Stream { retention: former, size: largest, .. }) => retention < former || is_tighter(*size, *largest),
        _ => false,
    }
}

fn is_tighter<Limit: Ord>(next: Option<Limit>, former: Option<Limit>) -> bool { next.is_some_and(|next| former.is_none_or(|former| next < former)) }
