use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::files::{Upload, UploadChange};

use super::containers::{ADMINISTRATOR_FILE, PASSWORD_FILE, upload};
use crate::connection::{Endpoints, Server, execute, identifier};
use crate::databases::Claim;
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, MAX_IDENTIFIER_LENGTH};
use crate::ownership::{ClusterCatalog, unowned};
use crate::roles::login;

pub(super) fn bootstrap(active: (&str, &SecretString), former: Option<(&str, &SecretString)>, owner: &str) -> [Upload; 3] {
    let initial = former.filter(|(role, _)| *role == ADMINISTRATOR).unwrap_or(active);
    let logins = core::iter::once(active).chain(former).filter(|(role, _)| *role != ADMINISTRATOR);
    let retired = (initial.0 != ADMINISTRATOR).then(|| format!("ALTER ROLE {ADMINISTRATOR} PASSWORD NULL"));
    let sql = logins.map(|(role, password)| administrator("CREATE", role, password, owner)).chain(retired).format_with("", |statement, write| write(&format_args!("{statement};\n"))).to_string();
    [upload(PASSWORD_FILE, initial.1.expose_secret()), upload(ADMINISTRATOR_FILE, initial.0), upload("/docker-entrypoint-initdb.d/administrator.sql", sql)]
        .map(|file| Upload { on_change: UploadChange::Keep, ..file })
}

fn administrator(verb: &str, role: &str, password: &SecretString, owner: &str) -> String {
    let name = identifier(role);
    format!("{}; ALTER ROLE {name} SUPERUSER; ALTER ROLE {name} SET role TO {ADMINISTRATOR}", login(verb, role, password, owner))
}

impl Server<'_> {
    pub async fn issue_administrator(&self, (role, password): (&str, &SecretString)) -> Result<(), PostgresError> {
        let prior = self.endpoints;
        let representable = role.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') && !password.expose_secret().contains(['\n', '\r', '\0']);
        let distinct = role != prior.administrator && !role.is_empty() && role.len() <= MAX_IDENTIFIER_LENGTH;
        (distinct && (prior.pooler.is_none() || representable)).ok_or_else(|| PostgresError::refused(role, "must be a different login representable by the service configuration"))?;
        prior
            .with_session(prior.database, async |connection| {
                self.recorded_cluster(connection).await?;
                let cluster = ClusterCatalog::read(connection, true, (&[], &[role])).await?;
                let verb = match cluster.roles.get(role) {
                    None => "CREATE",
                    Some(held) if held.claim(self.owner) == Claim::Own => "ALTER",
                    Some(_) => return Err(unowned("role", role)),
                };
                Ok(execute(connection, administrator(verb, role, password, self.owner)).await?)
            })
            .await?;
        let next = Endpoints { administrator: role, password, ..prior };
        next.with_session(next.database, async |_| Ok(())).await?;
        self.pooler_administration(next, Some(prior)).await
    }

    pub async fn retire_administrator(&self, former: &str) -> Result<(), PostgresError> {
        let active = self.endpoints;
        (former != active.administrator).ok_or_else(|| PostgresError::refused(former, "is the current administrator"))?;
        active
            .with_session(active.database, async |connection| {
                self.recorded_cluster(connection).await?;
                let cluster = ClusterCatalog::read(connection, true, (&[], &[former])).await?;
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
        self.pooler_administration(active, None).await?;
        match former {
            ADMINISTRATOR => active.with_session(active.database, async |connection| self.disconnect_role(connection, former).await).await?,
            _ => self.remove_login(former).await?,
        }
        if let Some(container) = active.container {
            for file in bootstrap((active.administrator, active.password), None, self.owner) {
                container.docker.replace_file(&container.project.namespace, &container.primary_name(), file).await?;
            }
        }
        Ok(())
    }

    async fn pooler_administration(&self, next: Endpoints<'_>, former: Option<Endpoints<'_>>) -> Result<(), PostgresError> {
        if next.pooler.is_none() {
            return Ok(());
        }
        let container = self.container()?;
        let (docker, pooler) = (container.docker, container.pooler_name());
        for file in container.pooler_files((next.administrator, next.password), former.map(|held| (held.administrator, held.password))) {
            docker.replace_file(&container.project.namespace, &pooler, file).await?;
        }
        former.unwrap_or(next).with_pooler(async |connection| Ok(execute(connection, "RELOAD".to_owned()).await?)).await?;
        next.with_pooler(async |_| Ok(())).await.map(drop)
    }
}
