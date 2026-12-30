use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::files::{FileUpdate, Upload, UploadChange};

use super::Instance;
use super::containers::{ADMINISTRATOR_FILE, PASSWORD_FILE, upload};
use crate::databases::Claim;
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, MAX_IDENTIFIER_LENGTH};
use crate::ownership::unowned;
use crate::roles::{OpenTransactions, login_statement};
use crate::server::{LOCAL_COMMIT, Server, execute, identifier};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn bootstrap(active: (&str, &SecretString), former: Option<(&str, &SecretString)>, owner: &str) -> [Upload; 3] {
    let initial = former.filter(|(role, _)| *role == ADMINISTRATOR).unwrap_or(active);
    let logins = core::iter::once(active).chain(former).filter(|(role, _)| *role != ADMINISTRATOR);
    let retired = (initial.0 != ADMINISTRATOR).then(|| format!("ALTER ROLE {ADMINISTRATOR} PASSWORD NULL"));
    let closed = format!("REVOKE ALL ON DATABASE {ADMINISTRATOR}, template1 FROM PUBLIC");
    let sql = logins
        .map(|(role, password)| administrator("CREATE", role, password, owner))
        .chain(retired)
        .chain([closed])
        .format_with("", |statement, write| write(&format_args!("{statement};\n")))
        .to_string();
    [upload(PASSWORD_FILE, initial.1.expose_secret()), upload(ADMINISTRATOR_FILE, initial.0), upload("/docker-entrypoint-initdb.d/administrator.sql", sql)]
        .map(|file| Upload { on_change: UploadChange::Keep, ..file })
}

pub(super) fn administrator(verb: &str, role: &str, password: &SecretString, owner: &str) -> String {
    let name = identifier(role);
    format!("{}; ALTER ROLE {name} SUPERUSER; ALTER ROLE {name} SET role TO {ADMINISTRATOR}", login_statement(verb, role, password, owner))
}

impl Instance<'_> {
    pub async fn issue_administrator(&self, (role, password): (&str, &SecretString)) -> Result<(), PostgresError> {
        let prior = self.administrator;
        let representable = role.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') && !password.expose_secret().contains(['\n', '\r', '\0']);
        let distinct = role != prior.user && !role.is_empty() && role.len() <= MAX_IDENTIFIER_LENGTH;
        (distinct && (self.hosting.pooler().is_none() || representable)).ok_or_else(|| PostgresError::refused(role, "must be a different login representable by the service configuration"))?;
        self.with_cluster(prior.database, None, async |connection| {
            let cluster = self.catalog(connection, &[], &[role]).await?;
            let verb = match cluster.roles.get(role) {
                None => "CREATE",
                Some(held) if held.claim(self.owner) == Claim::Own => "ALTER",
                Some(_) => return Err(unowned("role", role)),
            };
            Ok(execute(connection, format!("{LOCAL_COMMIT}; {}", administrator(verb, role, password, self.owner))).await?)
        })
        .await?;
        let next = self.container.server(Server { administrator: self.login(role, password, prior.database), ..self.server });
        next.with_cluster(prior.database, None, async |_| Ok(())).await?;
        next.pooler_administration(Some(self)).await
    }

    pub async fn retire_administrator(&self, former: &str) -> Result<(), PostgresError> {
        let active = self.administrator;
        (former != active.user).ok_or_else(|| PostgresError::refused(former, "is the current administrator"))?;
        self.with_cluster(active.database, None, async |connection| {
            let cluster = self.catalog(connection, &[], &[former]).await?;
            match cluster.roles.get(former) {
                Some(held) if former != ADMINISTRATOR && held.claim(self.owner) != Claim::Own => Err(unowned("role", former)),
                Some(_) => {
                    let change = if former == ADMINISTRATOR { "PASSWORD NULL" } else { "NOLOGIN NOSUPERUSER PASSWORD NULL" };
                    Ok(execute(connection, format!("ALTER ROLE {} {change}", identifier(former))).await?)
                }
                None => Ok(()),
            }
        })
        .await?;
        self.pooler_administration(None).await?;
        match former {
            ADMINISTRATOR => {
                self.with_cluster(active.database, None, async |connection| self.disconnect_role(connection, former, OpenTransactions::Await).await).await?;
                self.disconnect_clients(former, self.drain).await?;
            }
            _ => self.follow(self.remove_login(former).await?).await?,
        }
        let update = FileUpdate { uploads: bootstrap((active.user, active.password), None, self.owner).into(), .. };
        self.container.docker.update_files(&self.container.project.namespace, &self.container.primary_name(), &update).await?;
        Ok(())
    }

    async fn pooler_administration(&self, former: Option<&Self>) -> Result<(), PostgresError> {
        if self.hosting.pooler().is_none() {
            return Ok(());
        }
        let container = self.container;
        let (docker, pooler) = (container.docker, container.pooler_name());
        let credentials = |server: &Self| (server.administrator.user, server.administrator.password);
        let files = container.pooler_files(credentials(self), former.map(credentials));
        docker.update_files(&container.project.namespace, &pooler, &FileUpdate { uploads: files.into(), .. }).await?;
        former.unwrap_or(self).with_pooler(async |connection| Ok(execute(connection, "RELOAD".to_owned()).await?)).await?;
        self.with_pooler(async |_| Ok(())).await.map(drop)
    }
}
