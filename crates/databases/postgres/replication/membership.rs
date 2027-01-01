use core::{net::SocketAddr, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use itertools::{Itertools, chain};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use url::Host;
use zirbana_reachability::paths::Transport;

use super::{MemberName, Mode, Policy};
use crate::connection::{Connection, roots, ssl_mode};
use crate::errors::PostgresError;
use crate::installation::ADMINISTRATOR;
use crate::pgbackrest::Stanza;
use crate::server::{SILENCE, Server, liveness, milliseconds, unbracketed};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const AUTHORITY: &str = "/etc/postgresql.authority.pem";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Address {
    pub host: Host<String>,
    pub resolved: Option<SocketAddr> = None,
    pub port: NonZero<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Membership {
    pub name: MemberName,
    pub others: BTreeMap<MemberName, Address>,
    pub user: String,
    #[serde(serialize_with = "expose")]
    pub password: SecretString,
    pub tls: Transport,
    pub policy: Policy,
    pub votes: bool = true,
    pub stanza: Option<Stanza> = None,
    pub silence: Duration = SILENCE,
}

impl Membership {
    pub fn connection<'member>(&'member self, address: &'member Address) -> Connection<'member> {
        Connection { host: &address.host, address: address.resolved, port: address.port, tls: &self.tls, user: &self.user, password: &self.password, .. }
    }

    pub fn settings(&self, mode: Mode) -> BTreeMap<String, String> {
        let silence = format!("{}ms", milliseconds(self.silence));
        let archive = self.stanza.as_ref().map(|stanza| format!(r#"pgbackrest --stanza={stanza} archive-get %f "%p""#));
        let others = self.others.values().collect_vec();
        let conninfo = (!others.is_empty()).then(|| ("primary_conninfo", self.parameters(&others, "primary", Some(&self.name))));
        let (timeline, sources) = match mode {
            Mode::Waiting | Mode::Diverged => ("current", [None, None]),
            Mode::Writing | Mode::Following => ("latest", [conninfo, archive.map(|command| ("restore_command", command))]),
        };
        let shared = [
            ("primary_slot_name", self.name.to_string()),
            ("recovery_target_timeline", timeline.to_owned()),
            ("synchronous_standby_names", self.policy.synchronous_standby_names()),
            ("wal_receiver_timeout", silence.clone()),
            ("wal_sender_shutdown_timeout", silence.clone()),
            ("wal_sender_timeout", silence),
        ];
        chain!(shared, sources.into_iter().flatten()).map(|(name, value)| (name.to_owned(), value)).collect()
    }

    pub(crate) fn parameters(&self, addresses: &[&Address], session: &str, member: Option<&MemberName>) -> String {
        let connections = addresses.iter().map(|address| self.connection(address)).collect_vec();
        let parameters = [
            ("host", Some(addresses.iter().map(|address| unbracketed(&address.host)).join(","))),
            ("hostaddr", Some(connections.iter().map(|connection| connection.address.map_or_default(|address| address.ip().to_string())).join(","))),
            ("port", Some(connections.iter().map(Connection::reached_port).join(","))),
            ("user", Some(self.user.clone())),
            ("password", Some(self.password.expose_secret().to_owned())),
            ("dbname", Some(ADMINISTRATOR.to_owned())),
            ("application_name", member.map(ToString::to_string)),
            ("sslmode", Some(ssl_mode(&self.tls).to_owned())),
            ("sslrootcert", roots(&self.tls, ["system", AUTHORITY]).map(str::to_owned)),
            ("target_session_attrs", Some(session.to_owned())),
            ("load_balance_hosts", Some("random".to_owned())),
            ("connect_timeout", Some(self.silence.as_secs().max(1).to_string())),
        ];
        let liveness = liveness(["keepalives_idle", "keepalives_interval", "keepalives_count", "tcp_user_timeout"], self.silence);
        let stated = parameters.into_iter().filter_map(|(name, value)| Some((name, value?))).chain(liveness);
        stated.map(|(name, value)| format!("{name}='{}'", value.replace('\\', r"\\").replace('\'', r"\'"))).join(" ")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub async fn release_wal(&self, member: &MemberName) -> Result<(), PostgresError> {
        self.with_cluster(ADMINISTRATOR, async |connection| {
            let dropping = sqlx::query("SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE slot_name = $1::text");
            Ok(dropping.bind(member.to_string()).execute(connection).await.map(drop)?)
        })
        .await
    }
}

pub(crate) fn expose<S: Serializer>(secret: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(secret.expose_secret()) }
