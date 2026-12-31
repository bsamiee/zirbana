use crate::errors::PostgresError;
use crate::installation::ADMINISTRATOR;
use crate::roles::{Login, RoleEntry, login_statement};
use crate::server::{LOCAL_COMMIT, Server, execute, identifier};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Administration,
    Replication,
    Routing,
}

#[derive(Debug, Clone, Copy)]
pub struct ServiceLogin<'record> {
    pub service: Service,
    pub login: Login<'record>,
}

impl ServiceLogin<'_> {
    pub(crate) fn statement(self, entry: Option<&RoleEntry>, owner: &str) -> String {
        const FUNCTIONS: &str =
            "pg_ls_dir(text, boolean, boolean), pg_read_binary_file(text), pg_read_binary_file(text, bigint, bigint, boolean), pg_read_file(text, boolean), pg_stat_file(text, boolean)";
        let Self { service, login: Login { user, password } } = self;
        let name = identifier(user);
        let rights = match service {
            Service::Administration => format!("ALTER ROLE {name} SUPERUSER; ALTER ROLE {name} SET role TO {ADMINISTRATOR}"),
            Service::Replication =>
                format!("ALTER ROLE {name} REPLICATION; GRANT pg_monitor TO {name}; GRANT CONNECT ON DATABASE {ADMINISTRATOR} TO {name}; GRANT EXECUTE ON FUNCTION {FUNCTIONS} TO {name}"),
            Service::Routing => format!(
                "GRANT pg_read_all_stats TO {name}; GRANT CONNECT ON DATABASE {ADMINISTRATOR} TO {name};
                ALTER ROLE {name} SET log_min_duration_statement = -1; ALTER ROLE {name} SET pg_stat_statements.track = 'none'"
            ),
        };
        format!("{}; {rights}", login_statement(entry.map_or("CREATE", |_| "ALTER"), user, password, owner))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub async fn issue_service_login(&self, login: ServiceLogin<'_>) -> Result<(), PostgresError> {
        self.with_cluster(ADMINISTRATOR, async |connection| {
            let entry = self.own_role(connection, login.login.user).await?;
            Ok(execute(connection, format!("{LOCAL_COMMIT}; {}", login.statement(entry.as_ref(), self.owner))).await?)
        })
        .await
    }
}
