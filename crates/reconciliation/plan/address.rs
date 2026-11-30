use core::str::FromStr;

use derive_more::FromStrError;
use zirbana_document::{Kind, Name, Refusal, Rule};

// --- [CONSTANTS] -----------------------------------------------------------------------

const ACCOUNT: &str = "account";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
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
        let refused = Refusal::Value { rule: Rule::Unit, found: text.to_owned() };
        match text.split_once('/').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            None if text == ACCOUNT => Ok(Self::Account),
            Some((Ok(Kind::Machine), name)) => Name::try_new(name).map(Self::Machine),
            Some((Ok(Kind::Environment), name)) => Name::try_new(name).map(Self::Environment),
            Some((Ok(Kind::App), name)) => Name::try_new(name).map(Self::App),
            Some((Ok(Kind::Container | Kind::Daemon | Kind::Instance) | Err(FromStrError { .. }), _)) | None => Err(refused),
        }
    }
}
