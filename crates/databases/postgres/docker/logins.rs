use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};

use super::{Instance, administration::administrator, programs::Session, router};
use crate::databases::Claim;
use crate::errors::PostgresError;
use crate::installation::ADMINISTRATOR;
use crate::ownership::{Verifier, lock_names, unowned};
use crate::replication::StandbyLogin;
use crate::roles::{ClientLogin, Login, RoleEntry, ValidLogins, login_statement};
use crate::server::{DRAIN, LOCAL_COMMIT, identifier, literal, milliseconds};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct RestoredLogins {
    pub(super) ended: BTreeSet<String>,
    pub(super) withheld: BTreeMap<String, String>,
    pub(super) unmanaged: BTreeMap<String, bool>,
}

impl ValidLogins<'_> {
    pub(super) async fn restore(&self, session: Session<'_>, owner: &str) -> Result<RestoredLogins, PostgresError> {
        let observed = session.read::<BTreeMap<String, RoleEntry>>(RoleEntry::others("pg_authid", owner, &self.requests()).as_bytes()).await?;
        let valid = self.users().collect::<BTreeSet<_>>();
        let foreign = observed.iter().filter(|(role, entry)| valid.contains(role.as_str()) && entry.claim == Claim::Another);
        PostgresError::all(foreign.map(|(role, _)| unowned("role", role)))?;

        let ended = RoleEntry::ending(&observed, &valid);
        let unmanaged = observed.iter().filter(|(role, entry)| !valid.contains(role.as_str()) && entry.claim != Claim::Own);
        let unmanaged = unmanaged.map(|(role, entry)| (role.clone(), entry.role.login.is_admitted())).collect();
        let (roles, lost): (Vec<&Login<'_>>, Vec<&Login<'_>>) = self.roles.iter().partition(|login| observed.contains_key(login.user));
        let (clients, orphaned): (Vec<_>, Vec<_>) = self.clients.iter().partition(|client| observed.contains_key(&*client.principal));
        let lost = lost.into_iter().map(|login| (login.user.to_owned(), login.user.to_owned()));
        let withheld = lost.chain(orphaned.into_iter().map(|client| (client.login.user.to_owned(), client.principal.to_string()))).collect();

        let write = |login: &Login<'_>| written(login, observed.get(login.user), owner);
        let administrators = chain!([&self.administrator], &self.former_administrator).map(|Login { user, password }| match *user {
            ADMINISTRATOR => format!("ALTER ROLE {ADMINISTRATOR} LOGIN PASSWORD {} VALID UNTIL 'infinity'", Verifier::new(user, password).literal()),
            user => administrator(observed.get(user).map_or("CREATE", |_| "ALTER"), user, password, owner),
        });
        let built_in = (!valid.contains(ADMINISTRATOR)).then(|| format!("ALTER ROLE {ADMINISTRATOR} PASSWORD NULL"));
        let replication = self.replication.iter().filter_map(|login| Some(format!("{}; {}", write(login)?, StandbyLogin::privileges(login.user))));
        let routers = self.router.iter().filter_map(|login| Some(format!("{}; {}", write(login)?, router::privileges(login.user))));
        let logins = chain!(administrators, built_in, roles.iter().filter_map(|login| write(login)), replication, routers, clients.iter().filter_map(|client| write(&client.login)));
        let renewed = chain!(roles.iter().copied(), clients.iter().map(|client| &client.login)).filter(|login| observed.contains_key(login.user) && write(login).is_some());
        let endings = ended.iter().map(|role| format!("ALTER ROLE {} NOLOGIN NOSUPERUSER PASSWORD NULL", identifier(role)));
        let locks = lock_names(chain!(valid.iter().copied(), ended.iter().map(String::as_str)));
        let changes = chain!(["BEGIN".to_owned(), LOCAL_COMMIT.to_owned(), locks], logins, endings).format_with("", |statement, write| write(&format_args!("{statement};\n"))).to_string();

        let configured = clients.iter().map(|client| configured(client, &observed)).join("");
        let sessions = chain!(ended.iter().map(String::as_str), renewed.map(|login| login.user))
            .map(|role| format!("SELECT pg_terminate_backend(pid, {}) FROM pg_stat_activity WHERE usename = {};\n", milliseconds(DRAIN), literal(role)))
            .join("");
        let configuring = concat!("PREPARE configuration (text, text, boolean) AS\n", include_str!("../roles/login.sql"), ";\n");
        session.psql([changes.as_str(), configuring, &configured, "COMMIT;\n", &sessions].concat().as_bytes(), &[]).await?;
        Ok(RestoredLogins { ended, withheld, unmanaged })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Instance<'_> {
    pub async fn restore_logins(&self, valid: &ValidLogins<'_>) -> Result<BTreeSet<String>, PostgresError> {
        let name = self.container.primary_name();
        let RestoredLogins { ended, withheld, .. } = valid.restore(Session { docker: self.container.docker, container: &name, .. }, self.owner).await?;
        let absent = withheld.iter().map(|(user, principal)| format!("lacks role `{principal}`, which login `{user}` needs. Apply the database of that role again"));
        PostgresError::unless("server", absent).map(|()| ended)
    }
}

fn written(Login { user, password }: &Login<'_>, entry: Option<&RoleEntry>, owner: &str) -> Option<String> {
    let is_current = entry.is_some_and(|entry| entry.role.login.is_admitted() && entry.claim == Claim::Own && entry.password.is_of(user, password));
    (!is_current).then(|| login_statement(entry.map_or("CREATE", |_| "ALTER"), user, password, owner))
}

fn configured(ClientLogin { login: Login { user, .. }, principal, acts_as_principal }: &ClientLogin<'_>, observed: &BTreeMap<String, RoleEntry>) -> String {
    let source = if *acts_as_principal { &**principal } else { *user };
    let connections = observed.get(source).and_then(|entry| entry.role.connection_limit).unwrap_or(-1);
    let excess = observed.get(*user).into_iter().flat_map(|entry| &entry.role.excess);
    let revocations = excess.map(|excess| format!("{};\n", excess.revocation(user))).join("");
    let limited = format!("ALTER ROLE {} CONNECTION LIMIT {connections};\n", identifier(user));
    format!("{limited}{revocations}EXECUTE configuration ({}, {}, {acts_as_principal}) \\gexec\n", literal(principal), literal(user))
}
