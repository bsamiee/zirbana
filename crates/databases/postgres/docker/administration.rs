use std::collections::BTreeSet;

use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::files::{FileUpdate, Upload, UploadChange};

use super::Instance;
use super::containers::{ADMINISTRATOR_FILE, PASSWORD_FILE, upload};
use crate::connection::Connection;
use crate::databases::Claim;
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, MAX_IDENTIFIER_LENGTH};
use crate::ownership::unowned;
use crate::pgbouncer::answer;
use crate::roles::{Login, OpenTransactions, login_statement};
use crate::server::{LOCAL_COMMIT, Server, execute, identifier};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn bootstrap(active: Login<'_>, former: Option<Login<'_>>, owner: &str) -> [Upload; 3] {
    let initial = former.filter(|login| login.user == ADMINISTRATOR).unwrap_or(active);
    let logins = core::iter::once(active).chain(former).filter(|login| login.user != ADMINISTRATOR);
    let retired = (initial.user != ADMINISTRATOR).then(|| format!("ALTER ROLE {ADMINISTRATOR} PASSWORD NULL"));
    let closed = format!("REVOKE ALL ON DATABASE {ADMINISTRATOR}, template1 FROM PUBLIC");
    let sql = logins
        .map(|Login { user, password }| administrator("CREATE", user, password, owner))
        .chain(retired)
        .chain([closed])
        .format_with("", |statement, write| write(&format_args!("{statement};\n")))
        .to_string();
    [upload(PASSWORD_FILE, initial.password.expose_secret()), upload(ADMINISTRATOR_FILE, initial.user), upload("/docker-entrypoint-initdb.d/administrator.sql", sql)]
        .map(|file| Upload { on_change: UploadChange::Keep, ..file })
}

pub(super) fn administrator(verb: &str, role: &str, password: &SecretString, owner: &str) -> String {
    let name = identifier(role);
    format!("{}; ALTER ROLE {name} SUPERUSER; ALTER ROLE {name} SET role TO {ADMINISTRATOR}", login_statement(verb, role, password, owner))
}

pub(super) async fn with_either_login<'login, T>(active: Login<'login>, former: Option<Login<'login>>, run: impl AsyncFn(Login<'login>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
    match (run(active).await, former) {
        (Err(refused), Some(former)) if matches!(refused.code(), Some("28P01" | "28000" | "08P01")) => run(former).await,
        (outcome, _) => outcome,
    }
}

impl Instance<'_> {
    pub async fn issue_administrator(&self, former: Login<'_>, next: Login<'_>) -> Result<(), PostgresError> {
        let (database, Login { user, password }) = (self.administrator.database, next);
        let representable = user.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') && !password.expose_secret().contains(['\n', '\r', '\0']);
        let distinct = user != former.user && !user.is_empty() && user.len() <= MAX_IDENTIFIER_LENGTH;
        (distinct && (self.hosting.pooler().is_none() || representable)).ok_or_else(|| PostgresError::refused(user, "must be a different login representable by the service configuration"))?;
        self.with_cluster(database, async |connection| {
            let verb = self.own_role(&mut *connection, user).await?.map_or("CREATE", |_| "ALTER");
            Ok(execute(connection, format!("{LOCAL_COMMIT}; {}", administrator(verb, user, password, self.owner))).await?)
        })
        .await?;
        self.administered_by(next).with_cluster(database, async |_| Ok(())).await?;
        self.administer_pooler(next, Some(former)).await
    }

    pub async fn retire_administrator(&self, former: &str) -> Result<(), PostgresError> {
        let Connection { user, password, database, .. } = self.administrator;
        let active = Login { user, password };
        (former != user).ok_or_else(|| PostgresError::refused(former, "is the current administrator"))?;
        self.with_cluster(database, async |connection| {
            let cluster = self.catalog(connection, &[], &[former], &[]).await?;
            let held = cluster.roles.get(former).filter(|_| former != ADMINISTRATOR);
            held.is_none_or(|held| held.claim == Claim::Own).ok_or_else(|| unowned("role", former))?;
            let ended = held.map(|_| format!("ALTER ROLE {} NOLOGIN NOSUPERUSER PASSWORD NULL", identifier(former)));
            let built_in = (user != ADMINISTRATOR).then(|| format!("ALTER ROLE {ADMINISTRATOR} PASSWORD NULL"));
            Ok(execute(connection, ended.into_iter().chain(built_in).join("; ")).await?)
        })
        .await?;
        self.administer_pooler(active, None).await?;
        match former {
            ADMINISTRATOR => {
                self.with_cluster(database, async |connection| self.disconnect_role(connection, former, OpenTransactions::Await).await).await?;
                if let Some(pooler) = self.pooler() {
                    pooler.disconnect(&BTreeSet::from([former.to_owned()]), self.drain).await?;
                }
            }
            _ => self.follow(self.remove_login(former, OpenTransactions::Await).await?).await?,
        }
        let update = FileUpdate { uploads: bootstrap(active, None, self.owner).into(), .. };
        self.container.docker.update_files(&self.container.primary_name(), &update).await?;
        Ok(())
    }

    pub(super) fn administered_by<'login>(&'login self, Login { user, password }: Login<'login>) -> Instance<'login> {
        self.container.server(Server { administrator: self.login(user, password, self.administrator.database), ..self.server })
    }

    async fn administer_pooler(&self, active: Login<'_>, former: Option<Login<'_>>) -> Result<(), PostgresError> {
        if self.pooler().is_none() {
            return Ok(());
        }
        let update = FileUpdate { uploads: self.container.pooler_files(active, former).into(), .. };
        self.container.docker.update_files(&self.container.pooler_name(), &update).await?;
        let reload = async |login: Login<'_>, command: &'static str| match self.administered_by(login).pooler() {
            Some(pooler) => pooler.with_console(async |console| Ok(answer(console, command).await.map(drop)?)).await,
            None => Ok(()),
        };
        with_either_login(active, former, async |login| reload(login, "RELOAD").await).await?;
        reload(active, "SHOW VERSION").await
    }
}
