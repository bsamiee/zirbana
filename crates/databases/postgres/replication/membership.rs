use core::{iter, net::SocketAddr, num::NonZero, time::Duration};
use std::{collections::BTreeMap, io};

use futures::future::join_all;
use itertools::{Itertools, chain};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use sqlx::{PgConnection, types::Json};
use tokio::time::timeout;
use url::Host;

use super::{LastPosition, Member, MemberName, Mode, Policy};
use crate::connection::{Connection, Tls};
use crate::errors::PostgresError;
use crate::installation::ADMINISTRATOR;
use crate::pgbackrest::Stanza;
use crate::roles::login_statement;
use crate::server::{LOCAL_COMMIT, Server, execute, identifier, milliseconds};
use crate::statistics::Sample;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const AUTHORITY: &str = "/etc/postgresql.authority.pem";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Membership {
    pub name: MemberName,
    pub others: BTreeMap<MemberName, Address>,
    pub login: StandbyLogin,
    pub tls: Tls,
    pub policy: Policy,
    pub stanza: Option<Stanza> = None,
    pub silence: Duration = Duration::from_secs(10),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Address {
    pub host: Host<String>,
    pub resolved: Option<SocketAddr> = None,
    pub port: NonZero<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandbyLogin {
    pub user: String,
    #[serde(serialize_with = "expose")]
    pub password: SecretString,
}

impl StandbyLogin {
    pub(crate) fn privileges(user: &str) -> String {
        const FUNCTIONS: &str =
            "pg_ls_dir(text, boolean, boolean), pg_read_binary_file(text), pg_read_binary_file(text, bigint, bigint, boolean), pg_read_file(text, boolean), pg_stat_file(text, boolean)";
        let name = identifier(user);
        let grants = [format!("pg_monitor TO {name}"), format!("CONNECT ON DATABASE {ADMINISTRATOR} TO {name}"), format!("EXECUTE ON FUNCTION {FUNCTIONS} TO {name}")];
        format!("ALTER ROLE {name} REPLICATION; {}", grants.iter().format_with("; ", |grant, write| write(&format_args!("GRANT {grant}"))))
    }
}

impl Membership {
    #[must_use]
    pub fn connection<'member>(&'member self, address: &'member Address) -> Connection<'member> {
        Connection { host: &address.host, address: address.resolved, port: address.port, tls: &self.tls, user: &self.login.user, password: &self.login.password, .. }
    }

    // --- [SETTINGS]

    #[must_use]
    pub fn settings(&self, mode: Mode) -> BTreeMap<String, String> {
        let silence = format!("{}ms", milliseconds(self.silence));
        let archive = self.stanza.as_ref().map(|stanza| format!(r#"pgbackrest --stanza={stanza} archive-get %f "%p""#));
        let (timeline, sources) = match mode {
            Mode::Waiting | Mode::Diverged => ("current", [None, None]),
            Mode::Writing | Mode::Following => ("latest", [(!self.others.is_empty()).then(|| ("primary_conninfo", self.conninfo())), archive.map(|command| ("restore_command", command))]),
        };
        let shared = [
            ("primary_slot_name", self.name.to_string()),
            ("recovery_target_timeline", timeline.to_owned()),
            ("synchronous_standby_names", self.policy.synchronous_standby_names()),
            ("wal_receiver_timeout", silence.clone()),
            ("wal_sender_shutdown_timeout", silence.clone()),
            ("wal_sender_timeout", silence),
        ];
        let liveness = iter::zip(["tcp_keepalives_idle", "tcp_keepalives_interval", "tcp_keepalives_count", "tcp_user_timeout"], self.liveness());
        chain!(shared, sources.into_iter().flatten(), liveness).map(|(name, value)| (name.to_owned(), value)).collect()
    }

    #[must_use]
    pub fn conninfo(&self) -> String { self.parameters(&self.others.values().collect_vec(), "primary", Some(&self.name)) }

    pub(crate) fn parameters(&self, addresses: &[&Address], session: &str, member: Option<&MemberName>) -> String {
        let connections = addresses.iter().map(|address| self.connection(address)).collect_vec();
        let resolved = connections.iter().any(|connection| connection.address.is_some());
        let resolved = resolved.then(|| connections.iter().map(|connection| connection.address.map_or_default(|address| address.ip().to_string())).join(","));
        let parameters = [
            ("host", Some(connections.iter().map(host).join(","))),
            ("hostaddr", resolved),
            ("port", Some(connections.iter().map(Connection::reached_port).join(","))),
            ("user", Some(self.login.user.clone())),
            ("password", Some(self.login.password.expose_secret().to_owned())),
            ("dbname", Some(ADMINISTRATOR.to_owned())),
            ("application_name", member.map(ToString::to_string)),
            ("sslmode", Some(self.tls.ssl_mode().to_owned())),
            ("sslrootcert", self.tls.roots(AUTHORITY).map(str::to_owned)),
            ("target_session_attrs", Some(session.to_owned())),
            ("load_balance_hosts", Some("random".to_owned())),
            ("connect_timeout", Some(self.silence.as_secs().max(1).to_string())),
        ];
        let liveness = iter::zip(["keepalives_idle", "keepalives_interval", "keepalives_count", "tcp_user_timeout"], self.liveness());
        let stated = parameters.into_iter().filter_map(|(name, value)| Some((name, value?))).chain(liveness);
        stated.map(|(name, value)| format!("{name}='{}'", value.replace('\\', r"\\").replace('\'', r"\'"))).join(" ")
    }

    fn liveness(&self) -> [String; 4] {
        const PROBES: u32 = 3;
        let [idle, interval] = [2, 2 * PROBES].map(|parts| (self.silence / parts).as_secs().max(1).to_string());
        [idle, interval, PROBES.to_string(), milliseconds(self.silence).to_string()]
    }

    // --- [ANSWERS]

    pub async fn ask(&self) -> BTreeMap<MemberName, Result<Member, PostgresError>> {
        let asking = self.others.iter().map(async |(name, address)| {
            let answer = self.reach(address, async |connection| Member::observe(connection).await).await;
            (name.clone(), answer.and_then(|member| identified(name, member)))
        });
        join_all(asking).await.into_iter().collect()
    }

    // --- [CONNECTIONS]

    pub(crate) async fn reach<T>(&self, address: &Address, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let connection = self.connection(address);
        self.within_silence(connection.with_session(run)).await
    }

    pub(crate) async fn within_silence<T>(&self, answering: impl Future<Output = Result<T, PostgresError>>) -> Result<T, PostgresError> {
        timeout(self.silence, Box::pin(answering)).await.unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, format!("no answer within {:?}", self.silence)).into()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn host(connection: &Connection<'_>) -> String {
    match connection.host {
        Host::Domain(name) => name.clone(),
        Host::Ipv4(address) => address.to_string(),
        Host::Ipv6(address) => address.to_string(),
    }
}

pub(crate) fn identified(name: &MemberName, member: Member) -> Result<Member, PostgresError> {
    match &member.name {
        Some(other) if other != name => Err(PostgresError::refused(format_args!("member `{name}`"), format_args!("has an address at which `{other}` answers"))),
        Some(_) | None => Ok(member),
    }
}

pub(crate) fn expose<S: Serializer>(secret: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(secret.expose_secret()) }

impl Server<'_> {
    pub async fn issue_replication_login(&self, StandbyLogin { user, password }: &StandbyLogin) -> Result<(), PostgresError> {
        self.with_cluster(ADMINISTRATOR, None, async |connection| {
            let verb = self.own_role(connection, user).await?.map_or("CREATE", |_| "ALTER");
            let login = login_statement(verb, user, password, self.owner);
            Ok(execute(connection, format!("{LOCAL_COMMIT}; {login}; {}", StandbyLogin::privileges(user))).await?)
        })
        .await
    }

    pub async fn release_wal(&self, member: &MemberName) -> Result<(), PostgresError> {
        self.with_cluster(ADMINISTRATOR, None, async |connection| {
            let dropping = sqlx::query("SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE slot_name = $1::text");
            Ok(dropping.bind(member.to_string()).execute(connection).await.map(drop)?)
        })
        .await
    }
}

impl LastPosition {
    pub async fn saved(connection: &mut PgConnection) -> Result<Option<Self>, PostgresError> {
        let saved = sqlx::query_scalar::<_, Option<Json<Self>>>("SELECT pg_read_file('last_position.json', true)::jsonb").fetch_one(connection).await?;
        Ok(saved.map(|Json(position)| position))
    }
}
