use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use secrecy::SecretString;

use crate::extensions;
use crate::installation::{Fraction, RoleNames};
use crate::roles::{Client, IssuedLogin, LoginSpec, RoleRequest, connection_limits::Demand, privileges::PrivilegeScope};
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

    fn library_paths(&self, server: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        extensions::PATHS.into_iter().filter_map(|path| Some((path.to_owned(), self.setting(path).or_else(|| server.get(path))?.clone()))).collect()
    }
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
    pub(crate) const fn contents(&self) -> Option<Contents<'spec>> {
        match self.acquisition {
            Acquisition::Create(contents) | Acquisition::Adopt(contents) | Acquisition::Contents(contents) => Some(contents),
            Acquisition::Read | Acquisition::Retain { .. } => None,
        }
    }

    pub(crate) const fn app(&self) -> Option<&'spec RoleNames> {
        match self.acquisition {
            Acquisition::Create(_) | Acquisition::Adopt(_) | Acquisition::Read | Acquisition::Retain { .. } => Some(self.roles),
            Acquisition::Contents(_) => None,
        }
    }

    const fn is_owned(&self) -> bool { self.contents().is_some() && self.app().is_some() }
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
    fn known(&self) -> impl Iterator<Item = (&'spec str, &'spec RoleNames)> {
        let declared = self.databases.iter().map(|database| (database.name, database.roles));
        declared.chain(self.recorded.iter().map(|(name, roles)| (name.as_str(), roles)))
    }

    fn issued_logins(&self) -> impl Iterator<Item = IssuedLogin<'spec>> { self.issued.iter().chain(self.clients.iter().flat_map(Client::logins)).copied() }
}

// --- [TENANTS]

#[derive(Debug)]
struct Tenants<'spec> {
    manager: Option<DatabaseSpec<'spec>>,
    readers: Vec<&'spec RoleNames>,
    guests: Vec<&'spec RoleNames>,
    is_settled: bool,
}

impl<'spec> Tenants<'spec> {
    const fn is_used(&self) -> bool { self.manager.is_some() || !self.readers.is_empty() || !self.guests.is_empty() }
    fn extended(&self) -> Option<Contents<'spec>> { self.manager?.contents().filter(|contents| !contents.extensions.is_empty()) }

    fn sharing(&self, current: Option<&Database>) -> impl Iterator<Item = (&'spec RoleNames, PrivilegeScope)> {
        let owner = self.manager.filter(DatabaseSpec::is_owned).map(|manager| (manager.roles, PrivilegeScope::Managed));
        let readers = self.readers.iter().map(|roles| (*roles, PrivilegeScope::Access));
        let guests = self.guests.iter().map(move |roles| (*roles, current.map_or(PrivilegeScope::Access, |current| PrivilegeScope::of_group(current, roles))));
        chain!(owner, readers, guests).unique_by(|(roles, _)| roles.writer.as_str())
    }
}

#[derive(Debug)]
struct DeclaredRole<'spec> {
    issued: Option<IssuedLogin<'spec>> = None,
    password: Option<&'spec SecretString>,
    databases: BTreeSet<&'spec str>,
    is_managed: bool,
}

impl<'spec> DeclaredRole<'spec> {
    fn request(&self, name: &'spec str) -> RoleRequest<'spec> { self.issued.as_ref().map_or_else(|| RoleRequest { name, databases: self.databases.clone(), .. }, IssuedLogin::request) }
}

#[derive(Debug)]
struct Tenancy<'spec> {
    databases: BTreeMap<&'spec str, Tenants<'spec>>,
    roles: BTreeMap<&'spec str, DeclaredRole<'spec>>,
}

impl<'spec> Tenancy<'spec> {
    fn new(spec: &ServerSpec<'spec>) -> Self {
        let ServerSpec { databases, logins, credentials, recorded, recorded_logins, revoked, retirement, .. } = spec;
        let declared = databases.iter().copied().into_group_map_by(|database| database.name);
        let lent = spec.issued_logins().filter_map(|login| Some((login.database, login.principal.group()?))).collect::<Vec<_>>();
        let tenants = |name: &str| {
            let declared = declared.get(name).map_or(&[][..], Vec::as_slice);
            let guests = lent.iter().filter(|(database, _)| *database == name).map(|(_, roles)| *roles);
            let manager = declared.iter().copied().find(|database| database.contents().is_some());
            let readers = declared.iter().filter(|database| matches!(database.acquisition, Acquisition::Read)).map(|database| database.roles).collect::<Vec<_>>();
            let is_settled = if declared.is_empty() { *retirement == Retirement::Due } else { manager.is_some() || !readers.is_empty() };
            Tenants { manager, readers, guests: guests.collect(), is_settled }
        };

        let retained = databases.iter().filter(|database| matches!(database.acquisition, Acquisition::Retain { .. })).flat_map(|database| database.roles.iter());
        let unchanged = retained.chain(revoked.iter().copied()).collect::<BTreeSet<_>>();
        let apps = databases.iter().filter_map(|database| Some((database.name, database.app()?))).chain(recorded.iter().map(|(name, roles)| (name.as_str(), roles)));
        let owned = apps.flat_map(|(name, roles)| roles.iter().map(move |role| (role, Some(name))));
        let pooled = logins.iter().flat_map(|login| login.databases.iter().map(move |database| (login.role, Some(*database))));
        let alone = logins.iter().map(|login| login.role).chain(recorded_logins.iter().copied()).map(|role| (role, None));
        let used = chain!(owned, pooled, alone).map(|(role, database)| (role, (!unchanged.contains(role), database)));
        let visited = lent.iter().flat_map(|&(database, roles)| roles.iter().map(move |role| (role, (false, Some(database)))));
        let used = used.chain(visited).into_group_map().into_iter().map(|(role, uses)| {
            let is_managed = uses.iter().any(|(is_managed, _)| *is_managed);
            let databases = uses.into_iter().filter_map(|(_, database)| database).collect();
            (role, DeclaredRole { password: credentials.get(role).copied().filter(|_| is_managed), databases, is_managed, .. })
        });
        let issued = spec.issued_logins().map(|login| {
            let databases = login.principal.group().is_none().then_some(login.database).into_iter().collect();
            (login.user, DeclaredRole { issued: Some(login), password: Some(login.password), databases, is_managed: true })
        });
        Self { databases: spec.known().map(|(name, _)| (name, tenants(name))).collect(), roles: used.chain(issued).collect() }
    }

    fn users(&self, role: &str) -> BTreeSet<&'spec str> { self.roles.get(role).map_or_default(|role| role.databases.clone()) }
    fn manages(&self, role: &str) -> bool { self.roles.get(role).is_some_and(|role| role.is_managed) }
    fn settles(&self, database: &str) -> bool { self.databases.get(database).is_none_or(|tenants| tenants.is_settled) }
    fn manager(&self, database: &str) -> Option<DatabaseSpec<'spec>> { self.databases.get(database)?.manager }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::execution::Prepared;
#[cfg(feature = "docker")]
pub(crate) use self::observation::ClusterCatalog;
pub use self::observation::{Database, LiveState, SchemaState, Subject, TempFileLimit};
pub use self::planning::{DatabaseChange, DatabasePlan, Effect, Refusal, RolePlan, ServerPlan, Stage};
pub use self::settings::{Settings, UndeclaredSettings};
pub use crate::ownership::Claim;
