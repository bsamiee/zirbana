use core::str::FromStr;

use jiff::Timestamp;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use uuid::Uuid;
use zirbana_document::error::{Refusal, Rule};
use zirbana_document::identity::Kind;
use zirbana_document::names::Name;

// --- [SCOPE] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Scope {
    Account,
    #[display("{}/{_0}", Kind::Machine)]
    Machine(Name),
    #[display("{}/{_0}", Kind::Environment)]
    Environment(Name),
    #[display("{}/{_0}", Kind::App)]
    App(Name),
}

impl FromStr for Scope {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once('/').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            Some((Ok(Kind::Machine), name)) => Name::try_new(name).map(Self::Machine),
            Some((Ok(Kind::Environment), name)) => Name::try_new(name).map(Self::Environment),
            Some((Ok(Kind::App), name)) => Name::try_new(name).map(Self::App),
            None if s == Self::Account.to_string() => Ok(Self::Account),
            Some((Ok(Kind::Container | Kind::Daemon | Kind::Instance) | Err(_), _)) | None => Err(Refusal::Value { rule: Rule::Unit, found: s.to_owned() }),
        }
    }
}

// --- [IDENTITY] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{at}/{id}")]
pub struct Revision {
    pub at: Timestamp,
    pub id: Uuid,
}

impl Revision {
    #[must_use]
    pub fn new(at: Timestamp) -> Self { Self { at, id: Uuid::new_v4() } }

    #[must_use]
    pub fn object(self, backend: &Name, unit: &Scope) -> String { format!("{backend}/{unit}/history/{}.age", self.id) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("since {started} by {user} on {host}, running `{command}` on engine {engine}")]
pub struct Holder {
    pub user: String,
    pub host: String,
    pub engine: Version,
    pub command: String,
    pub started: Timestamp,
}
