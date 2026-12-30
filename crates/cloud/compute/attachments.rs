use std::path::PathBuf;

use serde::{Deserialize, Serialize, Serializer};
use zirbana_accounts::{Location, Observation, Provider, is_same};

use crate::machines::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ATTACHMENTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Attachment {
    pub machine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location> = None,
    pub interface: Option<String> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<GuestDevice> = None,
}

impl Attachment {
    #[must_use]
    pub fn is_at(&self, provider: Provider, slot: Slot<'_>) -> bool {
        self.slot().is_on(provider, slot) && slot.interface.is_none_or(|requested| self.interface.as_deref().is_some_and(|current| is_same(provider, requested, current)))
    }

    #[must_use]
    pub fn slot(&self) -> Slot<'_> { Slot { machine: &self.machine, location: self.location.as_ref(), interface: self.interface.as_deref() } }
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

impl<'input> Placement<'input> {
    #[must_use]
    pub const fn slot(&self) -> Slot<'input> { Slot { machine: self.machine.identity.id.as_str(), location: Some(&self.machine.location), interface: self.interface } }

    pub(crate) fn requested(&self, attached: &[Attachment]) -> Slot<'input> {
        Slot { location: attached.iter().any(|attachment| attachment.location.is_some()).then_some(&self.machine.location), ..self.slot() }
    }

    pub(crate) fn occupied<'current>(&self, attached: &'current [Attachment]) -> Vec<Slot<'current>> {
        attached.iter().map(|attachment| Slot { interface: attachment.interface.as_deref().filter(|_| self.interface.is_some()), ..attachment.slot() }).collect()
    }
}

impl Serialize for Placement<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        self.slot().serialize(serializer)
    }
}

// --- [SLOTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Slot<'input> {
    pub machine: &'input str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<&'input Location> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface: Option<&'input str> = None,
}

impl Slot<'_> {
    pub(crate) fn is_on(self, provider: Provider, other: Slot<'_>) -> bool {
        is_same(provider, self.machine, other.machine) && self.location.zip(other.location).is_none_or(|(one, another)| one.contains(provider, another))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Move<'input> {
    pub source: Option<Slot<'input>>,
    pub target: Option<Slot<'input>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Free,
    Source,
    Target,
    Elsewhere,
    Several,
}

impl Move<'_> {
    pub(crate) fn position(&self, attached: &[Attachment], is_at: impl Fn(Slot<'_>) -> bool) -> Position {
        match attached {
            [] => Position::Free,
            [_, _, ..] => Position::Several,
            [_] if self.target.is_some_and(&is_at) => Position::Target,
            [_] if self.source.is_some_and(&is_at) => Position::Source,
            [_] => Position::Elsewhere,
        }
    }
}
