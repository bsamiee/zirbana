use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, Serializer};
use zirbana_accounts::{Comparison, Difference, Location, ObjectReference, Observation, Refusal, SyncStatus};

use crate::fencing::Halted;
use crate::machines::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ATTACHMENTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Attachment {
    pub machine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub immutable: Option<String> = None,
    #[serde(default)]
    pub location: Location = Location { .. },
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<GuestDevice> = None,
}

impl Attachment {
    pub fn is_at(&self, place: &Self) -> bool { self.is_on(place) && place.interface.as_deref().is_none_or(|requested| self.interface.as_deref().is_some_and(|current| is_within(requested, current))) }

    pub(crate) fn is_on(&self, place: &Self) -> bool {
        let is_named_alike = || self.machine.eq_ignore_ascii_case(&place.machine) && self.location.contains(&place.location);
        self.immutable.as_ref().zip(place.immutable.as_ref()).map_or_else(is_named_alike, |(one, another)| one.eq_ignore_ascii_case(another))
    }

    pub(crate) fn among<'held>(&self, attached: &'held [Self]) -> Option<&'held Self> { attached.iter().find(|held| held.is_on(self)) }
}

impl From<Placement<'_>> for Attachment {
    fn from(Placement { machine: Observation { identity, location, .. }, interface }: Placement<'_>) -> Self {
        Self { machine: identity.id.clone(), immutable: Some(identity.immutable.clone()), location: location.clone(), interface: interface.map(str::to_owned), .. }
    }
}

impl From<&ObjectReference> for Attachment {
    fn from(ObjectReference { identity, scope, .. }: &ObjectReference) -> Self {
        Self { machine: identity.id.clone(), immutable: Some(identity.immutable.clone()), location: scope.as_ref().map_or_default(|scope| scope.location.clone()), .. }
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Position {
    Free,
    Target,
    Source,
    Elsewhere,
}

impl Position {
    pub fn of(attached: &[Attachment], source: Option<&Attachment>, target: Option<&Attachment>) -> Self {
        let places = [(target, Self::Target), (source, Self::Source)];
        let position = |held: &Attachment| places.iter().find(|(place, _)| place.is_some_and(|place| held.is_at(place))).map_or(Self::Elsewhere, |(_, position)| *position);
        attached.iter().map(position).max().unwrap_or(Self::Free)
    }
}

// --- [CHANGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Change<'input> {
    Attach { to: Placement<'input>, from: Option<&'input Attachment> = None },
    Detach { from: &'input Attachment, #[serde(skip)] halted: Option<&'input Halted> = None },
}

impl<'input> Change<'input> {
    pub(crate) fn compare<T>(&self, found: &Observation<T>, attached: &[Attachment], admit: impl FnOnce(Placement<'input>) -> Result<Placement<'input>, Refusal>) -> Comparison {
        const ELSEWHERE: SyncStatus = SyncStatus::Refused(Refusal::State("it is attached to another machine or interface"));
        const WRITING: SyncStatus = SyncStatus::Refused(Refusal::State("its machine can still write to it"));
        let (status, desired, observed, is_forced) = match *self {
            Self::Attach { to, from } => {
                let admitted = admit(to);
                let position = Position::of(attached, from, Some(&admitted.unwrap_or(to).into()));
                let status = match position {
                    Position::Target => SyncStatus::Synced,
                    Position::Free | Position::Source => admitted.map_or_else(SyncStatus::Refused, |_| SyncStatus::OutOfSync),
                    Position::Elsewhere => ELSEWHERE,
                };
                (status, Position::Target, position, false)
            }
            Self::Detach { from, halted } => {
                let status = match (from.among(attached), halted) {
                    (None, _) => SyncStatus::Synced,
                    (Some(held), None) if !held.is_at(from) => ELSEWHERE,
                    (Some(_), Some(halted)) if !halted.frees(from) => WRITING,
                    (Some(_), _) => SyncStatus::OutOfSync,
                };
                (status, Position::Free, Position::of(attached, Some(from), None), halted.is_some())
            }
        };
        Comparison { is_changing: found.is_pending() && !is_forced, ..Comparison::of(status, Difference::new("attached", desired, observed)) }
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
    let [outer, interface] = [outer, interface].map(str::to_ascii_lowercase);
    outer == interface || outer.starts_with('/') && Path::new(&interface).starts_with(&outer)
}
