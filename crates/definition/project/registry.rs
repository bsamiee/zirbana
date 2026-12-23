use core::num::NonZero;

use nutype::nutype;
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;

use crate::errors::{Refusal, Rule};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const DOCKER_AUTH_CONFIG: &str = "DOCKER_AUTH_CONFIG";
pub const HUB_KEY: &str = "https://index.docker.io/v1/";

// --- [MODELS] --------------------------------------------------------------------------

#[nutype(validate(with = registered, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Display))]
pub struct Registry(String);

fn valid_port(host: &str) -> bool { host.split_once(':').is_none_or(|(_, port)| port.parse::<NonZero<u16>>().is_ok()) }

pub(crate) fn referenced(text: &str) -> Result<(Reference, Option<Digest>), Refusal> {
    let invalid = || Refusal::Value { rule: Rule::Image, found: text.to_owned() };
    let reference = text.parse::<Reference>().ok()
        .filter(|reference| valid_port(reference.registry()) && !reference.repository().bytes().any(|byte| byte.is_ascii_uppercase()))
        .ok_or_else(invalid)?;
    let digest = reference.digest().map(str::parse).transpose().map_err(|_| invalid())?;
    Ok((reference, digest))
}

fn registered(host: &str) -> Result<(), Refusal> {
    let valid = valid_port(host)
        && !host.bytes().any(|byte| byte.is_ascii_uppercase())
        && format!("{host}/a").parse::<Reference>().is_ok_and(|reference| reference.registry() == host);
    valid.ok_or_else(|| Refusal::Value { rule: Rule::Registry, found: host.to_owned() })
}

impl TryFrom<&Reference> for Registry {
    type Error = Refusal;

    fn try_from(value: &Reference) -> Result<Self, Self::Error> {
        let host = value.registry().to_ascii_lowercase();
        let canonical = match host.as_str() {
            "index.docker.io" => "docker.io".to_owned(),
            _ => host,
        };
        Self::try_new(canonical)
    }
}
