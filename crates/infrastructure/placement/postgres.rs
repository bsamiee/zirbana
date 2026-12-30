use std::collections::BTreeSet;

use strum::VariantArray;
use zirbana::resource::postgres::Extension;
use zirbana_postgres::installation::{Installation, InvalidSettings, MAX_IDENTIFIER_LENGTH, RoleNames};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum EngineRole {
    Editor,
    Migrator,
    Mover,
    Reader,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn installation<'request>(requests: impl IntoIterator<Item = (&'request str, &'request BTreeSet<Extension>)>) -> Result<Installation, InvalidSettings> {
    Installation::requested(requests.into_iter().map(|(database, extensions)| (database, extensions.iter().map(Extension::name))))
}

// --- [ROLES]

#[must_use]
pub fn role_names(database: &str) -> RoleNames { RoleNames { additional: vec![engine_role(database, EngineRole::Mover)], ..RoleNames::derived(database) } }

#[must_use]
pub fn engine_role(login: &str, role: EngineRole) -> String {
    match role {
        EngineRole::Editor => RoleNames::derived(login).editor,
        EngineRole::Migrator => RoleNames::derived(login).owner,
        EngineRole::Mover => format!("{login}_mover"),
        EngineRole::Reader => RoleNames::derived(login).reader,
    }
}

pub(crate) fn max_login_length() -> usize { MAX_IDENTIFIER_LENGTH - EngineRole::VARIANTS.iter().map(|&role| engine_role("", role).len()).max().unwrap_or_default() }
