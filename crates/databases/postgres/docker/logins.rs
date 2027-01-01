use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use serde_json::json;

use super::{Instance, programs::Session};
use crate::databases::{Claim, ClusterCatalog, Refusal, Subject};
use crate::errors::PostgresError;
use crate::installation::ADMINISTRATOR;
use crate::ownership::{Verifier, lock_names};
use crate::roles::{Login, RoleEntry, Service, ValidLogin, ValidLogins, login_statement};
use crate::server::{DRAIN, LOCAL_COMMIT, identifier, literal, milliseconds};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct RestoredLogins {
    pub(super) ended: BTreeSet<String>,
    pub(super) withheld: BTreeMap<String, String>,
    pub(super) unmanaged: BTreeMap<String, bool>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Instance<'_> {
    pub async fn restore_logins(&self, valid: &ValidLogins<'_>) -> Result<BTreeSet<String>, PostgresError> {
        let name = self.container.primary_name();
        let RestoredLogins { ended, withheld, .. } = valid.restore(Session { commands: &self.container.docker.commands(&name), .. }, self.owner).await?;
        let absent = withheld.iter().map(|(user, principal)| format!("lacks role `{principal}`, which login `{user}` needs. Apply the database of that role again"));
        PostgresError::unless("server", absent).map(|()| ended)
    }
}

impl ValidLogins<'_> {
    pub(super) async fn restore(&self, session: Session<'_>, owner: &str) -> Result<RestoredLogins, PostgresError> {
        let (query, requests) = (ClusterCatalog::with_passwords(), literal(&json!(self.requests()).to_string()));
        let reading = format!("PREPARE catalog (text, text[], jsonb, boolean, text[]) AS\n{query};\nEXECUTE catalog ({}, '{{}}', {requests}, true, '{{}}');\n", literal(owner));
        let observed = session.read::<ClusterCatalog>(reading.as_bytes()).await?.roles;
        let valid = self.users().collect::<BTreeSet<_>>();
        let foreign = observed.iter().filter(|(role, entry)| valid.contains(role.as_str()) && entry.claim == Claim::Another);
        PostgresError::all(foreign.map(|(role, _)| Refusal::Unowned.of(Subject::Role(role.clone()))))?;

        let ended = RoleEntry::ending(&observed, &valid);
        let unmanaged = observed.iter().filter(|(role, entry)| !valid.contains(role.as_str()) && entry.claim != Claim::Own);
        let unmanaged = unmanaged.map(|(role, entry)| (role.clone(), entry.role.login.is_admitted())).collect();
        let (present, absent): (Vec<_>, Vec<_>) = self.logins.iter().partition(|login| observed.contains_key(login.role()));
        let withheld = absent.into_iter().map(|absent| (absent.login.user.to_owned(), absent.role().to_owned())).collect();

        let is_current = |&Login { user, password }: &Login<'_>| {
            let entry = observed.get(user).filter(|entry| entry.role.login.is_admitted() && entry.claim == Claim::Own);
            entry.is_some_and(|entry| entry.password.is_of(user, password))
        };
        let renewed = present.iter().map(|present| present.login).filter(|login| !is_current(login)).collect::<Vec<_>>();
        let written = renewed.iter().map(|login| login_statement(*login, observed.contains_key(login.user), owner));
        let administrators = chain!([&self.administrator], &self.former_administrator).map(|&login| match login {
            Login { user: ADMINISTRATOR, password } => format!("ALTER ROLE {ADMINISTRATOR} LOGIN PASSWORD {} VALID UNTIL 'infinity'", Verifier::new(ADMINISTRATOR, password).literal()),
            _ => Service::Administration.statement(login, observed.contains_key(login.user), owner),
        });
        let built_in = (!valid.contains(ADMINISTRATOR)).then(|| format!("ALTER ROLE {ADMINISTRATOR} PASSWORD NULL"));
        let services = self.services.iter().filter(|(_, login)| !is_current(login)).map(|&(service, login)| service.statement(login, observed.contains_key(login.user), owner));
        let logins = chain!(administrators, built_in, written, services);
        let endings = ended.iter().map(|role| format!("ALTER ROLE {} NOLOGIN NOSUPERUSER PASSWORD NULL", identifier(role)));
        let locks = lock_names(chain!(valid.iter().copied(), ended.iter().map(String::as_str)));
        let changes = chain!(["BEGIN".to_owned(), LOCAL_COMMIT.to_owned(), locks], logins, endings).format_with("", |statement, write| write(&format_args!("{statement};\n"))).to_string();

        let configured = present.iter().filter_map(|login| configured(login, &observed)).join("");
        let sessions = chain!(ended.iter().map(String::as_str), renewed.iter().map(|login| login.user).filter(|user| observed.contains_key(*user)))
            .map(|role| format!("SELECT pg_terminate_backend(pid, {}) FROM pg_stat_activity WHERE usename = {};\n", milliseconds(DRAIN), literal(role)))
            .join("");
        let configuring = concat!("PREPARE configuration (text, text, boolean) AS\n", include_str!("../roles/login.sql"), ";\n");
        session.psql([changes.as_str(), configuring, &configured, "COMMIT;\n", &sessions].concat().as_bytes(), &[]).await?;
        Ok(RestoredLogins { ended, withheld, unmanaged })
    }
}

fn configured(ValidLogin { login: Login { user, .. }, principal, acts_as_principal }: &ValidLogin<'_>, observed: &BTreeMap<String, RoleEntry>) -> Option<String> {
    let principal = principal.as_deref()?;
    let source = if *acts_as_principal { principal } else { *user };
    let connections = observed.get(source).and_then(|entry| entry.role.connection_limit).unwrap_or(-1);
    let excess = observed.get(*user).into_iter().flat_map(|entry| &entry.role.excess);
    let revocations = excess.map(|excess| format!("{};\n", excess.revocation(user))).join("");
    let limited = format!("ALTER ROLE {} CONNECTION LIMIT {connections};\n", identifier(user));
    Some(format!("{limited}{revocations}EXECUTE configuration ({}, {}, {acts_as_principal}) \\gexec\n", literal(principal), literal(user)))
}
