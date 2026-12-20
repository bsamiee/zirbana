use nutype::nutype;
use oci_spec::distribution::Reference;

use crate::error::{Refusal, Rule};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const DOCKER_AUTH_CONFIG: &str = "DOCKER_AUTH_CONFIG";
pub const HUB_KEY: &str = "https://index.docker.io/v1/";

// --- [MODELS] --------------------------------------------------------------------------

#[nutype(validate(with = registered, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Display))]
pub struct Registry(String);

fn registered(host: &str) -> Result<(), Refusal> {
    format!("{host}/a").parse::<Reference>().is_ok_and(|reference| reference.registry() == host).ok_or_else(|| Refusal::Value { rule: Rule::Registry, found: host.to_owned() })
}

impl From<&Reference> for Registry {
    #[expect(clippy::expect_used, reason = "A parsed reference names a registry its own grammar holds, `index.docker.io` already read as `docker.io`")]
    fn from(value: &Reference) -> Self { Self::try_new(value.registry()).expect("a registry of a parsed reference") }
}
