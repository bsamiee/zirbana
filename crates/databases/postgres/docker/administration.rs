use itertools::Itertools;
use secrecy::ExposeSecret;
use zirbana_docker::containers::files::{FileUpdate, Upload, UploadChange};

use super::Instance;
use super::containers::{ADMINISTRATOR_FILE, PASSWORD_FILE, upload};
use crate::connection::Connection;
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, MAX_IDENTIFIER_LENGTH};
use crate::roles::{Login, OpenTransactions, Service};
use crate::server::{Server, execute};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn bootstrap(active: Login<'_>, former: Option<Login<'_>>, owner: &str) -> [Upload; 3] {
    let initial = former.filter(|login| login.user == ADMINISTRATOR).unwrap_or(active);
    let logins = core::iter::once(active).chain(former).filter(|login| login.user != ADMINISTRATOR);
    let retired = (initial.user != ADMINISTRATOR).then(|| format!("ALTER ROLE {ADMINISTRATOR} PASSWORD NULL"));
    let closed = format!("REVOKE ALL ON DATABASE {ADMINISTRATOR}, template1 FROM PUBLIC");
    let sql = logins
        .map(|login| Service::Administration.statement(login, false, owner))
        .chain(retired)
        .chain([closed])
        .format_with("", |statement, write| write(&format_args!("{statement};\n")))
        .to_string();
    [upload(PASSWORD_FILE, initial.password.expose_secret()), upload(ADMINISTRATOR_FILE, initial.user), upload("/docker-entrypoint-initdb.d/administrator.sql", sql)]
        .map(|file| Upload { on_change: UploadChange::Keep, ..file })
}

impl Instance<'_> {
    pub async fn issue_administrator(&self, former: &str, next: Login<'_>) -> Result<(), PostgresError> {
        let is_distinct = next.user != former && !next.user.is_empty() && next.user.len() <= MAX_IDENTIFIER_LENGTH;
        is_distinct.ok_or_else(|| PostgresError::refused(next.user, format_args!("must be another name of at most {MAX_IDENTIFIER_LENGTH} bytes")))?;
        self.issue_service_login(Service::Administration, next).await?;
        self.administered_by(next).with_cluster(self.administrator.database, async |_| Ok(())).await
    }

    pub async fn retire_administrator(&self, former: &str) -> Result<(), PostgresError> {
        let Connection { user, password, database, .. } = self.administrator;
        let active = Login { user, password };
        (former != user).ok_or_else(|| PostgresError::refused(former, "is the current administrator"))?;
        if user != ADMINISTRATOR {
            self.with_cluster(database, async |connection| Ok(execute(connection, format!("ALTER ROLE {ADMINISTRATOR} PASSWORD NULL")).await?)).await?;
        }
        match former {
            ADMINISTRATOR => self.with_cluster(database, async |connection| self.disconnect_role(connection, former, OpenTransactions::Await).await).await?,
            _ => self.remove_login(former, OpenTransactions::Await).await?,
        }
        let update = FileUpdate { uploads: bootstrap(active, None, self.owner).into(), .. };
        self.container.docker.update_files(&self.container.primary_name(), update).await?;
        Ok(())
    }

    pub(super) fn administered_by<'login>(&'login self, Login { user, password }: Login<'login>) -> Instance<'login> {
        self.container.server(Server { administrator: self.login(user, password, self.administrator.database), ..self.server })
    }
}
