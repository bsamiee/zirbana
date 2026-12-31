use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use secrecy::SecretString;

use crate::installation::{Fraction, RoleNames};
use crate::roles::{Client, IssuedLogin, LoginSpec, connection_limits::Demand, privileges::PrivilegeScope};
use crate::schema::Desired;

// --- [MODULES] -------------------------------------------------------------------------

mod execution;
mod observation;
mod planning;
pub(crate) mod settings;
mod templates;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DATABASES]

#[derive(Debug, Clone, Copy)]
pub enum Acquisition<'spec> {
    Create(Contents<'spec>),
    Adopt(Contents<'spec>),
    Contents(Contents<'spec>),
    Read,
    Retain { schema: bool },
}

#[derive(Debug, Clone, Copy)]
pub struct Contents<'spec> {
    pub extensions: &'spec BTreeMap<String, Option<String>> = const { &BTreeMap::new() },
    pub settings: &'spec BTreeMap<String, String> = const { &BTreeMap::new() },
    pub undeclared_settings: UndeclaredSettings = UndeclaredSettings::Reset,
    pub schema: Option<Desired<'spec>> = None,
}

impl<'spec> Contents<'spec> {
    pub(crate) const fn configuration(&self) -> Settings<'spec> { Settings { declared: self.settings, undeclared: self.undeclared_settings } }

    fn setting(&self, name: &str) -> Option<&'spec String> { self.settings.iter().find(|(declared, _)| declared.eq_ignore_ascii_case(name)).map(|(_, value)| value) }
}

#[derive(Debug, Clone, Copy)]
pub struct DatabaseSpec<'spec> {
    pub name: &'spec str,
    pub roles: &'spec RoleNames,
    pub acquisition: Acquisition<'spec> = Acquisition::Create(Contents { .. }),
    pub demand: Demand = Demand { .. },
    pub temp_files: Option<Fraction> = None,
}

impl<'spec> DatabaseSpec<'spec> {
    pub(crate) const fn contents(&self) -> Option<&Contents<'spec>> {
        match &self.acquisition {
            Acquisition::Create(contents) | Acquisition::Adopt(contents) | Acquisition::Contents(contents) => Some(contents),
            Acquisition::Read | Acquisition::Retain { .. } => None,
        }
    }

    const fn owned(&self) -> Option<&Contents<'spec>> {
        match &self.acquisition {
            Acquisition::Create(contents) | Acquisition::Adopt(contents) => Some(contents),
            Acquisition::Contents(_) | Acquisition::Read | Acquisition::Retain { .. } => None,
        }
    }

    pub(crate) const fn app(&self) -> Option<&'spec RoleNames> {
        match self.acquisition {
            Acquisition::Create(_) | Acquisition::Adopt(_) | Acquisition::Read | Acquisition::Retain { .. } => Some(self.roles),
            Acquisition::Contents(_) => None,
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
    pub revoked: BTreeSet<&'spec str> = BTreeSet::new(),
    pub retirement: Retirement = Retirement::Due,
    pub other_sessions: u32 = 0,
}

impl<'spec> ServerSpec<'spec> {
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

impl<'spec> Tenants<'spec> {
    const fn is_used(&self) -> bool { self.manager.is_some() || !self.readers.is_empty() || !self.guests.is_empty() }

    fn sharing(&self, current: Option<&Database>) -> impl Iterator<Item = (&'spec RoleNames, PrivilegeScope)> {
        let owner = self.manager.filter(|manager| manager.owned().is_some()).map(|manager| (manager.roles, PrivilegeScope::Managed));
        let readers = self.readers.iter().map(|roles| (*roles, PrivilegeScope::Access));
        let guests = self.guests.iter().map(move |roles| (*roles, current.map_or(PrivilegeScope::Access, |current| PrivilegeScope::of_group(current, roles))));
        chain!(owner, readers, guests).unique_by(|(roles, _)| roles.writer.as_str())
    }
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
            let manager = declared.iter().copied().find(|database| database.contents().is_some());
            let readers = declared.iter().filter(|database| matches!(database.acquisition, Acquisition::Read)).map(|database| database.roles).collect::<Vec<_>>();
            let is_settled = if declared.is_empty() { *retirement == Retirement::Due } else { manager.is_some() || !readers.is_empty() };
            Tenants { manager, readers, guests: guests.collect(), is_settled }
        };

        let retained = databases.iter().filter(|database| matches!(database.acquisition, Acquisition::Retain { .. })).map(|database| database.roles.writer.as_str()).collect::<BTreeSet<_>>();
        let preserved = spec.known().filter(|(_, roles)| retained.contains(roles.writer.as_str())).flat_map(|(_, roles)| roles.iter()).collect::<BTreeSet<_>>();
        let owned = databases.iter().filter_map(|database| Some((database.name, database.app()?))).flat_map(|(name, roles)| roles.iter().map(move |role| (role, Some(name))));
        let recorded = recorded.iter().flat_map(|(name, roles)| {
            let is_withdrawn = revoked.contains(roles.writer.as_str());
            let left = roles.iter().filter(move |role| !is_withdrawn || roles.additional.iter().any(|further| further == *role));
            left.map(move |role| (role, Some(name.as_str())))
        });
        let pooled = logins.iter().flat_map(|login| login.pooled_clients.keys().map(move |database| (login.role, Some(*database))));
        let alone = logins.iter().map(|login| login.role).chain(recorded_logins.iter().copied()).map(|role| (role, None));
        let used = owned.chain(recorded).chain(pooled).chain(alone).filter(|(role, _)| !preserved.contains(role) && !revoked.contains(*role)).into_group_map();
        let guests = spec.clients.iter().flat_map(Client::logins).filter_map(|login| Some((login.principal.group()?, login.database)));
        let lent = guests.flat_map(|(roles, database)| roles.iter().map(move |role| (role, database))).into_group_map();
        Self {
            databases: spec.known().map(|(name, _)| (name, tenants(name))).collect(),
            roles: used.into_iter().map(|(role, databases)| (role, databases.into_iter().flatten().chain(lent.get(role).into_iter().flatten().copied()).collect())).collect(),
            preserved,
        }
    }

    fn users(&self, role: &str) -> BTreeSet<&'spec str> { self.roles.get(role).cloned().unwrap_or_default() }

    fn settles(&self, database: &str) -> bool { self.databases.get(database).is_none_or(|tenants| tenants.is_settled) }

    fn manager(&self, database: &str) -> Option<&'spec DatabaseSpec<'spec>> { self.databases.get(database)?.manager }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::execution::Prepared;
pub use self::observation::{Database, LiveState, SchemaState, Subject, TempFileLimit};
pub use self::planning::{DatabaseChange, DatabasePlan, Effect, Refusal, RolePlan, ServerPlan, Stage};
pub use self::settings::{Settings, UndeclaredSettings};
pub use crate::ownership::Claim;
