use std::collections::BTreeMap;

use zirbana::container;
use zirbana::reference::{Origin, Segment};
use zirbana_placement::resources::Run;
use zirbana_placement::services::{BucketPolicy, Delivery, ShareKind};
use zirbana_provisioning::graph::{Action, Change, DataEffect, Interruption, Reason};
use zirbana_virtual_networks::topology::PartSpec;

use super::observation::ResourceObservation;
use crate::state::release::Contents;
use crate::state::work::databases::{Endpoint, Share};
use crate::state::work::duties::{Assignment, Duty};
use crate::state::work::filesystems::HostedFilesystem;
use crate::state::work::machines::{Daemon, Engine, HostKey};
use crate::state::work::networks::NetworkPart;
use crate::state::work::observed::{Observed, permitted_loss};
use crate::state::work::servers::Server;
use crate::state::work::workloads::{Container, Process};
use crate::state::work::{Infrastructure, Work};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Work {
    // --- [COMPARISON]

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
            (Self::Share(next), Some(Self::Share(prior))) =>
                (&next.native_name, &next.origin) != (&prior.native_name, &prior.origin)
                    || match (&next.kind, &prior.kind) {
                        (ShareKind::Database { messages, structure, .. }, ShareKind::Database { messages: known, structure: former, .. }) => (messages, structure) != (known, former),
                        (ShareKind::Database { .. } | ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_), _) => false,
                    },
            (Self::Message(next), Some(Self::Message(prior))) => next.name != prior.name,
            _ => false,
        }
    }

    pub(crate) fn adopted_login(&self) -> Option<(&str, &'static str)> {
        match self {
            Self::Share(share) if matches!(share.origin, Origin::Adopt { .. }) => match share.kind {
                ShareKind::Database { .. } => Some((&share.native_name, "a new password, so clients that hold the present one can no longer connect")),
                ShareKind::Bucket(_) => Some((&share.native_name, "a new access key and ends all others, so clients that hold one can no longer connect")),
                ShareKind::Prefix | ShareKind::Identity(_) => None,
            },
            _ => None,
        }
    }

    pub(crate) const fn is_empty_table(&self) -> bool { matches!(self, Self::Network(part) if part.is_empty_table()) }

    pub(crate) const fn has_object(&self) -> bool { if let Self::Network(part) = self { part.has_object() } else { self.is_supplied() } }

    pub(crate) const fn is_reconciled_endpoint(&self) -> bool { matches!(self, Self::Endpoint(Endpoint { declared: Some(_), .. })) }

    // --- [EFFECTS]

    pub(super) fn effects(change: &Change<Infrastructure>, former: Option<&Self>, observation: Option<&ResourceObservation>) -> Option<(Interruption, DataEffect)> {
        let Change { address, action, reason, work, .. } = change;
        let subject = former.filter(|_| *action == Action::Remove).unwrap_or(work);
        let (interrupts, alters) = match (subject, action) {
            (Self::Attachment(_), _) if matches!(address.root(), Segment::Address(_)) => (Interruption::Connections, DataEffect::None),
            (Self::Release(_) | Self::MountTarget(_), Action::Remove) => (Interruption::Service, DataEffect::Retained),
            (Self::None, Action::Remove) if matches!(address.segments(), [Segment::Daemon(_)]) => (Interruption::Service, DataEffect::Retained),
            (Self::HostedFilesystem(HostedFilesystem { source, .. }), Action::Remove) if *source.origin() == Origin::Create => (Interruption::Service, DataEffect::Deleted),
            _ => subject.impact(),
        };
        let observed = observation.and_then(|observation| observation.effects);
        match (action, reason) {
            (Action::Keep | Action::Check | Action::Read, _) => None,
            (_, Reason::Declared(_)) if former.is_some_and(|former| work.applies_in_place(former)) && !matches!(change.observed, Some(Observed::Queue(_))) => None,
            (_, Reason::Required(_)) if matches!(work, Self::Release(_)) && former == Some(work) => None,
            (Action::Adopt, Reason::Adopted(_)) => {
                let (interruption, data) = observed.unwrap_or((Interruption::None, DataEffect::Retained));
                Some((interruption.max(Interruption::Connections), data))
            }
            _ if work.deletes(former) => Some((observed.map_or(interrupts, |(interruption, _)| interruption), DataEffect::Deleted)),
            _ if observed.is_some() => observed,
            (Action::Run, _) if matches!(work, Self::Process(_)) => Some((Interruption::None, DataEffect::Unknown)),
            (Action::Create | Action::Adopt | Action::Run, _) | (_, Reason::Missing) => Some((Interruption::None, if alters == DataEffect::Copied { alters } else { DataEffect::None })),
            _ => Some((interrupts, alters)),
        }
    }

    fn applies_in_place(&self, former: &Self) -> bool {
        match (self, former) {
            (Self::Routes(next), Self::Routes(prior)) => next.hostnames == prior.hostnames,
            (Self::Process(next), Self::Process(prior)) => next.run.on == prior.run.on && !next.replaces(prior),
            (Self::Container(next), Self::Container(prior)) => {
                let container::Container { memory, cpus, keep_running, .. } = next.declared;
                let declared = container::Container { memory, cpus, keep_running, ..prior.declared.clone() };
                (memory == prior.declared.memory || memory.is_some()) && (cpus == prior.declared.cpus || cpus.is_some()) && *next == Container { declared, ..prior.clone() }
            }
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
                let prior = prior.or_else(|| matches!(next.origin, Origin::Adopt { .. }).then_some(&unlimited));
                let held = former.and_then(Self::of::<Share>).into_iter().flat_map(|share| share.kind.messages()).map(|held| (&held.name, &held.delivery)).collect::<BTreeMap<_, _>>();
                next.policy().zip(prior).is_some_and(|(next, prior)| is_tighter(next.expire, prior.expire) || prior.lock && !next.lock)
                    || next.kind.messages().any(|binding| held.get(&binding.name).is_some_and(|prior| shortens(&binding.delivery, prior)))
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
            Self::Detachment(detachment) if detachment.mount.is_some() => (Interruption::Service, DataEffect::Retained),
            Self::Network(NetworkPart { spec: PartSpec::NatGateway { .. }, .. }) => (Interruption::None, DataEffect::None),
            Self::Share(share) => match &share.kind {
                ShareKind::Database { structure, .. } => (Interruption::Unknown, permitted_loss(structure.as_ref())),
                ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_) => self.usual_effects(),
            },
            _ => self.usual_effects(),
        }
    }
}

impl Process {
    pub(crate) fn replaces(&self, former: &Self) -> bool {
        let Run { memory, cpus, on, keep, .. } = &self.run;
        let is_updated = (*memory == former.run.memory || memory.is_some()) && (*cpus == former.run.cpus || cpus.is_some());
        let routed = self.routed && (former.routed || keep.live.is_some());
        let run = Run { on: on.clone(), memory: *memory, cpus: *cpus, ..former.run.clone() };
        !is_updated || *self != Self { run, api: self.api.clone(), routed, ..former.clone() }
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
        match (&self.declared.kind, &self.declared.origin) {
            (ShareKind::Bucket(policy), Origin::Create | Origin::Adopt { .. }) => Some(policy),
            (ShareKind::Bucket(_), Origin::Existing(_)) | (ShareKind::Database { .. } | ShareKind::Prefix | ShareKind::Identity(_), _) => None,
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
