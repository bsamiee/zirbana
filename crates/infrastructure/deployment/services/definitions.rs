use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana::app::process::{Ready, Stop};
use zirbana::names::Name;
use zirbana::service::ServiceKind;
use zirbana_docker::containers::files::Upload;
use zirbana_placement::catalog::{Generated, Member, ports, requirements};

// --- [MODULES] -------------------------------------------------------------------------

pub mod postgres;
pub mod seaweedfs;
pub mod traefik;
pub mod valkey;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceMode {
    Deployed,
    Fixture,
}

#[derive(Debug)]
pub struct ServiceDefinition {
    pub name: Option<&'static str> = None,
    pub command: NEVec<String>,
    pub env: BTreeMap<Generated, (&'static str, SecretString)> = BTreeMap::new(),
    pub variables: &'static [(&'static str, &'static str)] = &[],
    pub user: Option<&'static str> = None,
    pub port: NonZero<u16>,
    pub volume: Option<&'static str> = None,
    pub ready: Ready<NonZero<u16>>,
    pub stop: Stop,
    pub uploads: Vec<Upload> = Vec::new(),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn services(
    (category, member): (ServiceKind, Member),
    instance: &Name,
    mode: ServiceMode,
    secrets: &BTreeMap<Generated, SecretString>,
) -> Result<Option<NEVec<ServiceDefinition>>, NEVec<Generated>> {
    let Some(required) = requirements(category, member) else { return Ok(None) };
    NEVec::try_from_vec(required.secrets.iter().filter(|secret| !secrets.contains_key(secret)).copied().collect()).map_or(Ok(()), Err)?;
    let mut services = match member {
        Member::Postgres => postgres::services(instance, mode, secrets),
        Member::Redis | Member::Valkey => valkey::services(member, category, secrets),
        Member::Seaweedfs => seaweedfs::services(secrets),
        Member::Traefik => traefik::services(),
        Member::Cloudflared | Member::Rustfs | Member::Zitadel => return Ok(None),
    };
    if matches!(mode, ServiceMode::Fixture) {
        services.iter_mut().for_each(|service| service.volume = None);
    }
    Ok(Some(services))
}

#[must_use]
pub fn readiness(member: Member) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> {
    let ports = if member == Member::Traefik { &[traefik::ADMIN_PORT] } else { ports(member) };
    ports.iter().filter_map(|&port| Some((port, ready(member, port)?))).collect()
}

fn ready(member: Member, port: NonZero<u16>) -> Option<Ready<NonZero<u16>>> {
    match member {
        Member::Postgres => Some(postgres::ready(port)),
        Member::Redis | Member::Valkey => Some(valkey::ready(member)),
        Member::Seaweedfs => Some(seaweedfs::ready(port)),
        Member::Traefik => Some(traefik::ready(port)),
        Member::Cloudflared | Member::Rustfs | Member::Zitadel => None,
    }
}
