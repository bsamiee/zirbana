use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use secrecy::SecretString;

use crate::installation::{Fraction, RoleNames};
use crate::ownership::Principal;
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

#[derive(Debug, Clone, Copy)]
pub struct ServerSpec<'spec> {
    pub databases: &'spec [DatabaseSpec<'spec>] = &[],
    pub logins: &'spec [LoginSpec<'spec>] = &[],
    pub issued: &'spec [IssuedLogin<'spec>] = &[],
    pub clients: &'spec [Client<'spec>] = &[],
    pub credentials: &'spec BTreeMap<String, &'spec SecretString> = const { &BTreeMap::new() },
    pub recorded: &'spec [(String, RoleNames)] = &[],
    pub recorded_logins: &'spec [&'spec str] = &[],
    pub revoked: &'spec BTreeSet<String> = const { &BTreeSet::new() },
    pub retirement: Retirement = Retirement::Due,
    pub other_sessions: u32 = 0,
}

impl<'spec> ServerSpec<'spec> {
    // --- [DATABASES]

    fn selected(&self) -> impl Iterator<Item = &'spec DatabaseSpec<'spec>> { self.databases.iter().filter(|database| !database.is_retained()) }

    fn manager(&self, database: &str) -> Option<&'spec DatabaseSpec<'spec>> { self.databases.iter().find(|spec| spec.name == database && spec.is_managed()) }

    fn readers(&self, database: &str) -> impl Iterator<Item = &'spec RoleNames> {
        self.databases.iter().filter(move |spec| spec.name == database && spec.acquisition == Acquisition::Read).map(|spec| spec.roles)
    }

    fn known(&self) -> impl Iterator<Item = (&'spec str, &'spec RoleNames)> {
        let declared = self.databases.iter().map(|database| (database.name, database.roles));
        declared.chain(self.recorded.iter().map(|(name, roles)| (name.as_str(), roles)))
    }

    fn known_databases(&self) -> impl Iterator<Item = &'spec str> { self.known().map(|(name, _)| name).unique() }

    fn settles(&self, database: &str) -> bool {
        let mut declared = self.databases.iter().filter(|spec| spec.name == database).peekable();
        match declared.peek() {
            Some(_) => declared.any(|spec| !spec.is_retained()),
            None => self.retirement == Retirement::Due,
        }
    }

    // --- [ROLES]

    fn preserved_roles(&self) -> BTreeSet<&'spec str> {
        let writers = self.databases.iter().filter(|database| database.is_retained()).map(|database| database.roles.writer.as_str()).collect::<BTreeSet<_>>();
        self.known().filter(|(_, roles)| writers.contains(roles.writer.as_str())).flat_map(|(_, roles)| roles.iter()).collect()
    }

    fn required_roles(&self) -> BTreeSet<&'spec str> {
        let preserved = self.preserved_roles();
        let own = self.selected().flat_map(|database| database.roles.runtime().into_iter().chain(database.schema_owner()));
        own.chain(self.logins.iter().map(|login| login.role)).filter(|role| !preserved.contains(role)).collect()
    }

    fn known_roles(&self) -> impl Iterator<Item = &'spec str> {
        let (preserved, revoked) = (self.preserved_roles(), self.revoked);
        let declared = self.databases.iter().flat_map(|database| database.roles.iter()).chain(self.logins.iter().map(|login| login.role));
        let recorded = self.recorded.iter().flat_map(move |(_, roles)| {
            let is_withdrawn = revoked.contains(&roles.writer);
            roles.iter().filter(move |role| !is_withdrawn || roles.additional.iter().any(|further| further == *role))
        });
        declared.chain(recorded).chain(self.recorded_logins.iter().copied()).filter(move |role| !preserved.contains(role) && !revoked.contains(*role)).unique()
    }

    fn issued_logins(&self) -> impl Iterator<Item = (&'spec IssuedLogin<'spec>, Principal<'spec>)> {
        let own = self.issued.iter().map(|login| (login, Principal::Assumed(login.principal)));
        own.chain(self.clients.iter().flat_map(Client::logins).map(|login| (login, Principal::Inherited(login.principal))))
    }

    fn client_roles(&self, database: &str) -> impl Iterator<Item = &'spec RoleNames> {
        self.clients.iter().flat_map(Client::logins).filter(move |login| login.database == database).filter_map(|login| self.roles_of_group(login.principal))
    }

    fn users(&self, role: &str) -> BTreeSet<&'spec str> {
        let owning = self.known().filter(|(_, roles)| roles.iter().any(|name| name == role)).map(|(name, _)| name);
        owning.chain(self.logins.iter().filter(|login| login.role == role).flat_map(|login| login.pooled_clients.keys().copied())).collect()
    }

    fn roles_of_group(&self, group: &str) -> Option<&'spec RoleNames> { self.known().map(|(_, roles)| roles).find(|roles| roles.groups().contains(&group)) }

    fn password(&self, role: &str) -> Option<&'spec SecretString> { self.credentials.get(role).copied() }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::execution::Applied;
pub use self::observation::{Database, LiveState, SchemaState, Subject, TempFileLimit};
pub use self::planning::{Creation, DatabaseChanges, DatabasePlan, DatabaseRefusal, Effect, ExtensionUpdate, Grant, LoginChange, LoginPlan, Refusal, ServerPlan, TempFileChange};
pub use self::settings::{Settings, UndeclaredSettings};
pub use crate::ownership::Claim;
