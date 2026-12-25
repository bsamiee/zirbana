use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use strum::VariantArray;
use zirbana::app::source::ImageDigest;
use zirbana::resource::postgres::{Extension, Setting};
use zirbana_postgres::installation::{Installation, InvalidSettings};
use zirbana_postgres::roles::RoleNames;

use crate::catalog::{IMAGES, ServiceEngine};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const MAX_IDENTIFIER_LENGTH: usize = 63;

pub const POOLER: &str = "pgbouncer";

pub const PORT: NonZero<u16> = NonZero::new(5432).unwrap();

pub const POOLER_PORT: NonZero<u16> = NonZero::new(6432).unwrap();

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
    installation.parameters(&settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect())
}

#[must_use]
pub fn image(installation: &Installation) -> ImageDigest { if installation.is_spatial() { &IMAGES.postgres_spatial } else { ServiceEngine::Postgres.image() }.clone() }

pub(crate) fn longest_name() -> usize { MAX_IDENTIFIER_LENGTH - EngineRole::VARIANTS.iter().map(|&role| engine_role("", role).len()).max().unwrap_or_default() }

#[must_use]
pub fn engine_role(login: &str, role: EngineRole) -> String {
    match role {
        EngineRole::Migrator => RoleNames::derived(login).owner,
        EngineRole::Mover => format!("{login}_mover"),
        EngineRole::Reader => RoleNames::derived(login).reader,
    }
}
