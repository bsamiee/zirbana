use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use secrecy::SecretString;

use crate::installation::{Fraction, RoleNames};
use crate::roles::{Client, IssuedLogin, LoginSpec, connection_limits::Demand};
use crate::schema::{Declaration, Desired};

// --- [MODULES] -------------------------------------------------------------------------

mod execution;
mod observation;
mod planning;
pub(crate) mod settings;
mod templates;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DATABASES]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Acquisition {
    #[default]
    Create,
    Adopt,
    Read,
    Retain {
        schema: bool,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct DatabaseSpec<'spec> {
    pub name: &'spec str,
    pub acquisition: Acquisition = Acquisition::Create,
    pub roles: &'spec RoleNames,
    pub extensions: &'spec BTreeMap<String, Option<String>>,
    pub settings: &'spec BTreeMap<String, String>,
    pub undeclared_settings: UndeclaredSettings = UndeclaredSettings::Reset,
    pub schema: Option<Desired<'spec>>,
    pub demand: Demand,
    pub temp_files: Option<Fraction> = None,
}

impl<'spec> DatabaseSpec<'spec> {
    const fn is_retained(&self) -> bool { matches!(self.acquisition, Acquisition::Retain { .. }) }

    const fn is_managed(&self) -> bool { matches!(self.acquisition, Acquisition::Create | Acquisition::Adopt) }

    pub(crate) fn schema_owner(&self) -> Option<&'spec str> {
        let managed = match self.acquisition {
            Acquisition::Retain { schema } => schema,
            Acquisition::Create | Acquisition::Adopt | Acquisition::Read => self.schema.is_some(),
        };
        managed.then_some(self.roles.owner.as_str())
    }

    fn setting(&self, name: &str) -> Option<&'spec String> { self.settings.iter().find(|(declared, _)| declared.eq_ignore_ascii_case(name)).map(|(_, value)| value) }

    fn declaration(&self) -> Option<Declaration<'spec>> {
        match self.schema? {
            Desired::Declared { declaration, .. } => self.is_managed().then_some(declaration),
            Desired::Unchanged | Desired::Restored => None,
        }
    }
}

// --- [SERVERS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Retirement {
    #[default]
    Due,
    Deferred,
}

#[derive(Debug, Clone)]
pub struct ServerSpec<'spec> {
    pub databases: Vec<DatabaseSpec<'spec>> = Vec::new(),
    pub logins: Vec<LoginSpec<'spec>> = Vec::new(),
    pub issued: Vec<IssuedLogin<'spec>> = Vec::new(),
    pub clients: Vec<Client<'spec>> = Vec::new(),
    pub credentials: BTreeMap<&'spec str, &'spec SecretString> = BTreeMap::new(),
    pub recorded: &'spec [(String, RoleNames)] = &[],
    pub recorded_logins: Vec<&'spec str> = Vec::new(),
    pub revoked: &'spec BTreeSet<String> = const { &BTreeSet::new() },
    pub retirement: Retirement = Retirement::Due,
    pub other_sessions: u32 = 0,
}

impl<'spec> ServerSpec<'spec> {
    fn selected(&self) -> impl Iterator<Item = &DatabaseSpec<'spec>> { self.databases.iter().filter(|database| !database.is_retained()) }

    fn known(&self) -> impl Iterator<Item = (&str, &RoleNames)> {
        let declared = self.databases.iter().map(|database| (database.name, database.roles));
        declared.chain(self.recorded.iter().map(|(name, roles)| (name.as_str(), roles)))
    }

    fn issued_logins(&self) -> impl Iterator<Item = &IssuedLogin<'spec>> { self.issued.iter().chain(self.clients.iter().flat_map(Client::logins)) }
}

// --- [TENANTS]

#[derive(Debug)]
struct Tenants<'spec> {
    manager: Option<&'spec DatabaseSpec<'spec>>,
    readers: Vec<&'spec RoleNames>,
    guests: Vec<&'spec RoleNames>,
    is_settled: bool,
}

#[derive(Debug)]
struct Tenancy<'spec> {
    databases: BTreeMap<&'spec str, Tenants<'spec>>,
    roles: BTreeMap<&'spec str, BTreeSet<&'spec str>>,
    preserved: BTreeSet<&'spec str>,
}

impl<'spec> Tenancy<'spec> {
    fn new(spec: &'spec ServerSpec<'spec>) -> Self {
        let ServerSpec { databases, logins, recorded, recorded_logins, revoked, retirement, .. } = spec;
        let declared = databases.iter().into_group_map_by(|database| database.name);
        let tenants = |name: &str| {
            let declared = declared.get(name).map_or(&[][..], Vec::as_slice);
            let guests = spec.clients.iter().flat_map(Client::logins).filter(|login| login.database == name).filter_map(|login| login.principal.group());
            Tenants {
                manager: declared.iter().copied().find(|database| database.is_managed()),
                readers: declared.iter().filter(|database| database.acquisition == Acquisition::Read).map(|database| database.roles).collect(),
                guests: guests.collect(),
                is_settled: if declared.is_empty() { *retirement == Retirement::Due } else { declared.iter().any(|database| !database.is_retained()) },
            }
        };

        let retained = databases.iter().filter(|database| database.is_retained()).map(|database| database.roles.writer.as_str()).collect::<BTreeSet<_>>();
        let preserved = spec.known().filter(|(_, roles)| retained.contains(roles.writer.as_str())).flat_map(|(_, roles)| roles.iter()).collect::<BTreeSet<_>>();
        let owned = databases.iter().flat_map(|database| database.roles.iter().map(move |role| (role, Some(database.name))));
        let recorded = recorded.iter().flat_map(|(name, roles)| {
            let is_withdrawn = revoked.contains(&roles.writer);
            let left = roles.iter().filter(move |role| !is_withdrawn || roles.additional.iter().any(|further| further == *role));
            left.map(move |role| (role, Some(name.as_str())))
        });
        let pooled = logins.iter().flat_map(|login| login.pooled_clients.keys().map(move |database| (login.role, Some(*database))));
        let alone = logins.iter().map(|login| login.role).chain(recorded_logins.iter().copied()).map(|role| (role, None));
        let used = owned.chain(recorded).chain(pooled).chain(alone).filter(|(role, _)| !preserved.contains(role) && !revoked.contains(*role)).into_group_map();
        Self {
            databases: spec.known().map(|(name, _)| (name, tenants(name))).collect(),
            roles: used.into_iter().map(|(role, databases)| (role, databases.into_iter().flatten().collect())).collect(),
            preserved,
        }
    }

    fn users(&self, role: &str) -> BTreeSet<&'spec str> { self.roles.get(role).cloned().unwrap_or_default() }

    fn settles(&self, database: &str) -> bool { self.databases.get(database).is_none_or(|tenants| tenants.is_settled) }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::execution::Applied;
pub use self::observation::{Database, LiveState, SchemaState, Subject, TempFileLimit};
pub use self::planning::{DatabaseChange, DatabasePlan, Effect, LoginPlan, Refusal, ServerPlan};
pub use self::settings::{Settings, UndeclaredSettings};
pub use crate::ownership::Claim;
