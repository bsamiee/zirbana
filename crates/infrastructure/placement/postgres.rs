use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use strum::VariantArray;
use zirbana::app::source::ImageDigest;
use zirbana::resource::postgres::{self as definition, Extension, Setting, check_settings};
use zirbana_postgres::installation::{Installation, InvalidSetting, InvalidSettings};

use crate::catalog::{IMAGES, ServiceEngine};
use crate::errors::none;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ENGINE_ROLE_SUFFIX: usize = {
    const fn longest(roles: &[EngineRole]) -> usize {
        match roles {
            [] => 0,
            [role, rest @ ..] => {
                let (length, remaining) = (suffix(*role).len(), longest(rest));
                if length > remaining { length } else { remaining }
            }
        }
    }
    longest(EngineRole::VARIANTS)
};

pub(crate) const MAX_IDENTIFIER_LENGTH: usize = 63;

pub const POOLER: &str = "pgbouncer";

pub const PORT: NonZero<u16> = NonZero::new(5432).unwrap();

pub const POOLER_PORT: NonZero<u16> = NonZero::new(6432).unwrap();

pub(crate) const PORTS: [NonZero<u16>; 2] = [PORT, POOLER_PORT];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum EngineRole {
    Migrator,
    Mover,
    Reader,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn installation<'request>(requests: impl IntoIterator<Item = (&'request str, &'request BTreeSet<Extension>)>) -> Result<Installation, InvalidSettings> {
    Installation::requested(requests.into_iter().map(|(database, extensions)| (database, extensions.iter().map(Extension::name))))
}

pub fn parameters(installation: &Installation, settings: &BTreeMap<String, Setting>) -> Result<BTreeMap<String, String>, InvalidSettings> {
    let refused = check_settings(settings).map(|definition::InvalidSetting { name, reason }| InvalidSetting { name, reason: reason.into_owned() });
    let outcome = installation.parameters(&settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect());
    let (parameters, conflicts) = outcome.map_or_else(|InvalidSettings(conflicts)| (BTreeMap::new(), conflicts.into()), |parameters| (parameters, Vec::new()));
    none(refused.chain(conflicts)).map(|()| parameters).map_err(InvalidSettings)
}

#[must_use]
#[expect(clippy::expect_used, reason = "The bundled catalog declares every release image")]
pub fn image(installation: &Installation) -> ImageDigest {
    if installation.is_spatial() { IMAGES.get("postgres_spatial").expect("a published OCI image") } else { ServiceEngine::Postgres.image() }.clone()
}

#[must_use]
pub fn engine_role(native_name: &str, role: EngineRole) -> String { format!("{native_name}{}", suffix(role)) }

const fn suffix(role: EngineRole) -> &'static str {
    match role {
        EngineRole::Migrator => "_owner",
        EngineRole::Mover => "_mover",
        EngineRole::Reader => "_read",
    }
}
