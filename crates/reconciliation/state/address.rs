use core::str::FromStr;

use zirbana_document::error::{Refusal, Rule};
use zirbana_document::identity::Kind;
use zirbana_document::names::Name;

// --- [CONSTANTS] -----------------------------------------------------------------------

const ACCOUNT: &str = "account";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum StateUnit {
    #[display("{ACCOUNT}")]
    Account,
    #[display("{}/{_0}", Kind::Machine)]
    Machine(Name),
    #[display("{}/{_0}", Kind::Environment)]
    Environment(Name),
    #[display("{}/{_0}", Kind::App)]
    App(Name),
}

impl FromStr for StateUnit {
    type Err = Refusal;

    fn from_str(text: &str) -> Result<Self, Refusal> {
        match text.split_once('/').and_then(|(kind, name)| Some((kind.parse::<Kind>().ok()?, name))) {
            Some((Kind::Machine, name)) => Name::try_new(name).map(Self::Machine),
            Some((Kind::Environment, name)) => Name::try_new(name).map(Self::Environment),
            Some((Kind::App, name)) => Name::try_new(name).map(Self::App),
            None if text == ACCOUNT => Ok(Self::Account),
            Some((Kind::Container | Kind::Daemon | Kind::Instance, _)) | None => Err(Refusal::Value { rule: Rule::Unit, found: text.to_owned() }),
        }
    }
}
