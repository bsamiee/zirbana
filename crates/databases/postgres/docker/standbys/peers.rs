use core::mem;
use std::{collections::BTreeMap, io};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use sqlx::{ConnectOptions, PgConnection};
use tokio::time::timeout;
use url::Host;
use zirbana_docker::DockerError;
use zirbana_machine::{Endpoint, Forward, Machine};

use crate::connection::Connection;
use crate::errors::PostgresError;
use crate::replication::{Address, DataDirectory, Member, MemberName, Membership, Mode, Verdict};
use crate::server::unbracketed;
use crate::statistics::Sample;

// --- [VALUES] --------------------------------------------------------------------------

const HOLD: &str = "SELECT pg_try_advisory_lock(hashtextextended('writer', 0))";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct WriterLocks(BTreeMap<MemberName, Held>);

#[derive(Debug)]
struct Held {
    session: PgConnection,
    _way: Option<Forward>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Membership {
    pub(super) async fn judge(&self, from: &Machine, data: &DataDirectory, locks: &mut WriterLocks) -> (Verdict, BTreeMap<MemberName, Result<Member, PostgresError>>) {
        let former = mem::take(locks);
        let (held, answers) = match (data.mode, data.is_running) {
            (Mode::Writing, _) | (Mode::Waiting, false) => self.hold(from, former).await,
            (Mode::Waiting, true) | (Mode::Following | Mode::Diverged, _) => (WriterLocks::default(), self.ask(from).await),
        };
        let verdict = data.judge(&answers);
        *locks = if verdict.mode() == Mode::Writing { held } else { WriterLocks::default() };
        (verdict, answers)
    }

    pub(super) async fn ask(&self, from: &Machine) -> BTreeMap<MemberName, Result<Member, PostgresError>> {
        let asking = self.others.iter().map(async |(name, address)| {
            let answer = self.reach(from, address, async |connection| Member::observe(connection).await).await;
            (name.clone(), answer.and_then(|member| identified(name, member)))
        });
        join_all(asking).await.into_iter().collect()
    }

    async fn hold(&self, from: &Machine, WriterLocks(mut sessions): WriterLocks) -> (WriterLocks, BTreeMap<MemberName, Result<Member, PostgresError>>) {
        let others = self.others.iter().map(|(name, address)| (name, address, sessions.remove(name))).collect_vec();
        let holding = others.into_iter().map(async |(name, address, session)| {
            let held = self.within_silence(self.hold_member(from, name, address, session)).await;
            let (session, answer) = held.map_or_else(|failure| (None, Err(failure)), |(session, member)| (Some(session), Ok(member)));
            (session.map(|session| (name.clone(), session)), (name.clone(), answer))
        });
        let (sessions, answers): (Vec<_>, BTreeMap<_, _>) = join_all(holding).await.into_iter().unzip();
        (WriterLocks(sessions.into_iter().flatten().collect()), answers)
    }

    async fn hold_member(&self, from: &Machine, name: &MemberName, address: &Address, held: Option<Held>) -> Result<(Held, Member), PostgresError> {
        let mut held = match held {
            Some(held) => held,
            None => {
                let (connection, way) = self.reached(from, address).await?;
                Held { session: connection.options()?.options([("idle_session_timeout", "0")]).connect().await?, _way: way }
            }
        };
        let is_own = sqlx::query_scalar::<_, bool>(HOLD).fetch_one(&mut held.session).await?;
        let member = identified(name, Member::observe(&mut held.session).await?)?;
        Ok((held, Member { is_held: member.is_held || !is_own, ..member }))
    }

    // --- [WAL]

    pub(super) async fn reserve_wal(&self, from: &Machine, source: &MemberName) -> Result<(), PostgresError> {
        self.reach(from, self.address(source)?, async |connection| {
            let dropping = sqlx::query("SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE slot_name = $1::text AND invalidation_reason IS NOT NULL");
            dropping.bind(self.name.to_string()).execute(&mut *connection).await?;
            let creating = sqlx::query("SELECT pg_create_physical_replication_slot($1::text::name, true) WHERE NOT EXISTS (SELECT FROM pg_replication_slots WHERE slot_name = $1::text)");
            Ok(creating.bind(self.name.to_string()).execute(connection).await.map(drop)?)
        })
        .await
    }

    // --- [CONNECTIONS]

    async fn reached<'member>(&'member self, from: &Machine, address: &'member Address) -> Result<(Connection<'member>, Option<Forward>), PostgresError> {
        let connection = self.connection(address);
        let endpoint = match (connection.address, connection.host) {
            (Some(resolved), _) => Endpoint::Tcp(resolved),
            (None, Host::Ipv4(host)) => Endpoint::Tcp((*host, connection.port.get()).into()),
            (None, Host::Ipv6(host)) => Endpoint::Tcp((*host, connection.port.get()).into()),
            (None, Host::Domain(host)) => Endpoint::Named { host: host.clone(), port: connection.port.get() },
        };
        let way = OptionFuture::from((!from.is_local()).then(|| from.forward(endpoint))).await.transpose().map_err(DockerError::from)?;
        Ok((Connection { address: way.as_ref().map_or(connection.address, |way| Some(way.address)), ..connection }, way))
    }

    async fn reach<T>(&self, from: &Machine, address: &Address, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let reaching = async {
            let (connection, _way) = self.reached(from, address).await?;
            connection.with_session(run).await
        };
        self.within_silence(reaching).await
    }

    async fn within_silence<T>(&self, answering: impl Future<Output = Result<T, PostgresError>>) -> Result<T, PostgresError> {
        timeout(self.silence, Box::pin(answering)).await.unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, format!("no answer within {:?}", self.silence)).into()))
    }

    pub(super) fn conninfo_of(&self, member: &MemberName) -> Result<String, PostgresError> { Ok(self.parameters(&[self.address(member)?], "any", None)) }

    pub(super) fn sender(&self, member: &MemberName) -> Option<String> {
        let address = self.others.get(member)?;
        Some(format!("{}:{}", unbracketed(&address.host), self.connection(address).reached_port()))
    }

    fn address(&self, member: &MemberName) -> Result<&Address, PostgresError> {
        self.others.get(member).ok_or_else(|| PostgresError::refused(format_args!("member `{member}`"), format_args!("has no address at `{}`", self.name)))
    }
}

fn identified(name: &MemberName, member: Member) -> Result<Member, PostgresError> {
    match &member.name {
        Some(other) if other != name => Err(PostgresError::refused(format_args!("member `{name}`"), format_args!("has an address at which `{other}` answers"))),
        Some(_) | None => Ok(member),
    }
}
