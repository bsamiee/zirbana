use serde::{Deserialize, Serialize};
use zirbana::reference::Address;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum Relation {
    Runs,
    Needs,
    Configures,
    Serves,
    Uses,
    Calls,
    References,
    #[display("starts after")]
    Follows,
    #[display("runs on")]
    RunsOn,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effect {
    Owns,
    Brings,
    Keeps,
    Notifies,
    Waits,
    Connects,
}

impl Relation {
    const fn effects(self) -> &'static [Effect] {
        use Effect::{Brings, Connects, Keeps, Notifies, Owns, Waits};

        match self {
            Self::Runs => &[Owns],
            Self::Needs => &[Owns, Brings, Keeps, Notifies, Waits, Connects],
            Self::Configures => &[Owns, Brings, Keeps],
            Self::Serves => &[Owns, Notifies],
            Self::Uses => &[Brings, Keeps, Notifies, Waits, Connects],
            Self::Calls => &[Brings, Keeps, Notifies, Connects],
            Self::References => &[Keeps, Notifies],
            Self::Follows => &[Waits],
            Self::RunsOn => &[Brings, Keeps],
        }
    }

    pub(crate) fn has(self, effect: Effect) -> bool { self.effects().contains(&effect) }

    pub(crate) const fn is_use(self) -> bool { matches!(self, Self::Uses | Self::Calls | Self::References) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema, zirbana::Rewrite)]
#[display("{from} {relation} {to}")]
pub struct Link {
    pub from: Address,
    pub relation: Relation,
    pub to: Address,
}

impl Link {
    pub(crate) fn new(from: impl Into<Address>, relation: Relation, to: impl Into<Address>) -> Self { Self { from: from.into(), relation, to: to.into() } }
}
