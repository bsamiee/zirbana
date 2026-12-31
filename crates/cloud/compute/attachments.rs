use core::ops::Deref;
use std::path::PathBuf;

use serde::{Deserialize, Serialize, Serializer};
use zirbana_accounts::{Comparison, Difference, Location, ObjectReference, Observation, Refusal, SyncStatus};
#[cfg(any(feature = "azure", feature = "google", feature = "incus"))]
use zirbana_accounts::{Lookup, ProviderError, Supplier};

use crate::fencing::Halted;
use crate::machines::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ATTACHMENTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Attachment {
    pub machine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<GuestDevice> = None,
}

impl Attachment {
    pub fn is_at(&self, place: &Self) -> bool { self.is_on(place) && place.interface.as_deref().is_none_or(|requested| self.interface.as_deref().is_some_and(|current| is_within(requested, current))) }

    pub(crate) fn is_on(&self, place: &Self) -> bool {
        self.machine.eq_ignore_ascii_case(&place.machine) && self.location.as_ref().zip(place.location.as_ref()).is_none_or(|(one, another)| one.contains(another))
    }
}

impl From<Placement<'_>> for Attachment {
    fn from(Placement { machine, interface }: Placement<'_>) -> Self {
        Self { machine: machine.identity.id.clone(), location: Some(machine.location.clone()), interface: interface.map(str::to_owned), .. }
    }
}

impl From<&ObjectReference> for Attachment {
    fn from(server: &ObjectReference) -> Self { Self { machine: server.identity.id.clone(), location: server.scope.as_ref().map(|scope| scope.location.clone()), .. } }
}

impl From<&Halted> for Attachment {
    fn from(halted: &Halted) -> Self { Self { machine: halted.server.id.clone(), location: Some(halted.location.clone()), .. } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct GuestDevice {
    pub links: Vec<PathBuf>,
    pub serials: Vec<String> = Vec::new(),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement<'input> {
    pub machine: &'input Observation<Machine>,
    pub interface: Option<&'input str>,
}

impl Serialize for Placement<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        Attachment::from(*self).serialize(serializer)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Free,
    Source,
    Target,
    Elsewhere,
}

impl Position {
    pub fn of(attached: &[Attachment], source: Option<&Attachment>, target: Option<&Attachment>) -> Self {
        let is_at = |attachment: &Attachment, place: Option<&Attachment>| place.is_some_and(|place| attachment.is_at(place));
        match attached {
            [] => Self::Free,
            [attachment] if is_at(attachment, target) => Self::Target,
            [attachment] if is_at(attachment, source) => Self::Source,
            [_, ..] => Self::Elsewhere,
        }
    }
}

// --- [CHANGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Change<'input> {
    Attach { to: Placement<'input>, from: Option<&'input Attachment> = None },
    Detach(Placement<'input>),
    Release(#[serde(serialize_with = "server")] &'input Halted),
}

impl<'input> Change<'input> {
    pub fn place(&self) -> Attachment {
        match self {
            Self::Attach { to: place, .. } | Self::Detach(place) => (*place).into(),
            Self::Release(halted) => (*halted).into(),
        }
    }

    pub(crate) const fn placement(&self) -> Option<&Placement<'input>> {
        match self {
            Self::Attach { to: place, .. } | Self::Detach(place) => Some(place),
            Self::Release(_) => None,
        }
    }

    #[cfg(any(feature = "azure", feature = "google", feature = "incus"))]
    pub(crate) async fn server(&self, machines: &dyn Supplier<Machine>) -> Result<Option<Observation<Machine>>, ProviderError> {
        match self {
            Self::Attach { to: Placement { machine, .. }, .. } | Self::Detach(Placement { machine, .. }) =>
                machine.confirm(machines.provider(), machines.find(Lookup::Id(&machine.identity.id)).await?).map(Some),
            Self::Release(halted) => halted.present(machines).await,
        }
    }

    pub(crate) fn compare<T>(&self, found: &Observation<T>, attached: &[Attachment], is_movable: bool, obstacle: Option<Refusal>) -> Comparison {
        const ELSEWHERE: Refusal = Refusal::State("it is attached to another machine or interface");
        const FIXED: Refusal = Refusal::Unsupported("its supplier takes no such object from another machine. Detach it there first");
        let place = self.place();
        let status = match self {
            Self::Attach { from, .. } => match Position::of(attached, *from, Some(&place)) {
                Position::Target => Ok(SyncStatus::Synced),
                Position::Source if !is_movable => Err(FIXED),
                Position::Free | Position::Source => obstacle.map_or(Ok(SyncStatus::OutOfSync), Err),
                Position::Elsewhere => Err(ELSEWHERE),
            },
            Self::Detach(_) | Self::Release(_) => match attached.iter().find(|attachment| attachment.is_on(&place)) {
                None => Ok(SyncStatus::Synced),
                Some(attachment) if attachment.is_at(&place) => obstacle.map_or(Ok(SyncStatus::OutOfSync), Err),
                Some(_) => Err(ELSEWHERE),
            },
        };
        let comparison = Comparison::of(status.unwrap_or_else(SyncStatus::Refused), self.difference(attached, place));
        Comparison { is_changing: found.is_pending() && !matches!(self, Self::Release(_)), ..comparison }
    }

    fn difference(&self, attached: &[Attachment], place: Attachment) -> Difference {
        let shown = |attachment: &Attachment| Attachment { interface: attachment.interface.clone().filter(|_| place.interface.is_some()), device: None, ..attachment.clone() };
        let occupied = attached.iter().map(shown).collect::<Vec<_>>();
        let desired = match self {
            Self::Attach { .. } => vec![Attachment { location: place.location.filter(|_| occupied.iter().any(|current| current.location.is_some())), ..place }],
            Self::Detach(_) | Self::Release(_) => occupied.iter().filter(|current| !current.is_on(&place)).cloned().collect(),
        };
        Difference::new("attached", desired, occupied)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn removal<T>(found: &Observation<T>, attached: &[Attachment]) -> SyncStatus {
    match attached {
        [_, ..] => SyncStatus::Refused(Refusal::State("it is attached to a machine")),
        [] if found.is_pending() => SyncStatus::Progressing,
        [] => SyncStatus::OutOfSync,
    }
}

pub(crate) fn is_within(outer: &str, interface: &str) -> bool {
    let mut parts = interface.split('/');
    outer.split('/').all(|expected| parts.next().is_some_and(|part| part.eq_ignore_ascii_case(expected)))
}

fn server<S>(halted: &impl Deref<Target = Halted>, serializer: S) -> Result<S::Ok, S::Error>
where S: Serializer {
    halted.server.serialize(serializer)
}
