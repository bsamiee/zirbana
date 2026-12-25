use core::future::ready;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::join;
use futures::stream::TryChunksError;
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use redis::aio::MultiplexedConnection;
use redis::{AsyncCommands, AsyncConnectionConfig, Client, Cmd, ErrorKind, FromRedisValue, IntoConnectionInfo, ParsingError, RedisConnectionInfo, RedisError, RedisResult, ScanOptions, Value};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};

use crate::statistics::ServerSample;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ADMINISTRATOR: &str = "default";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ValkeyError {
    #[error("connection to port {port} failed: {failure}")]
    Connection { port: NonZero<u16>, failure: RedisError },
    #[error("`{command}` of user `{user}` failed: {failure}")]
    Command { user: String, command: &'static str, failure: RedisError },
    #[error("could not copy the server's dataset")]
    Snapshot { source: io::Error },
}

impl ValkeyError {
    pub(crate) fn command(user: &str, command: &'static str) -> impl FnOnce(RedisError) -> Self { move |failure| Self::Command { user: user.to_owned(), command, failure } }
}

#[derive(Debug, Clone, derive_more::From)]
pub struct Server(MultiplexedConnection);

struct Exceptions(Vec<String>);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server {
    pub async fn connect(port: NonZero<u16>, password: &SecretString, timeout: Duration) -> Result<Self, ValkeyError> {
        let opened = async {
            let settings = RedisConnectionInfo::default().set_username(ADMINISTRATOR).set_password(password.expose_secret());
            let client = Client::open((Ipv4Addr::LOCALHOST.to_string(), port.get()).into_connection_info()?.set_redis_settings(settings))?;
            client.get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_connection_timeout(Some(timeout)).set_response_timeout(Some(timeout))).await
        };
        opened.await.map(Self).map_err(|failure| match failure.kind() {
            ErrorKind::AuthenticationFailed => ValkeyError::command(ADMINISTRATOR, "AUTH")(failure),
            _ => ValkeyError::Connection { port, failure },
        })
    }

    async fn ask<T: FromRedisValue>(&self, command: &'static str) -> Result<T, ValkeyError> {
        request(command).query_async(&mut self.0.clone()).await.map_err(ValkeyError::command(ADMINISTRATOR, command))
    }

    pub async fn reconcile(&self, users: &BTreeMap<&str, Vec<&SecretString>>) -> Result<(), NEVec<ValkeyError>> {
        let (commands, listed) = join(self.ask::<Vec<Exceptions>>("COMMAND"), self.ask::<Vec<Vec<u8>>>("ACL LIST")).await;
        let exceptions = commands.map_err(NEVec::new)?.into_iter().flat_map(|command| command.0).collect::<BTreeSet<_>>().into_iter().collect::<String>();
        let standing = listed.map_err(NEVec::new)?.into_iter().map(|line| String::from_utf8_lossy(&line).replace(" sanitize-payload", "")).collect::<Vec<_>>();
        let changes = users.iter().flat_map(|(&user, passwords)| {
            let held = standing.iter().find_map(|line| line.strip_prefix("user ")?.strip_prefix(user)?.strip_prefix(' '));
            let stated = (!passwords.is_empty()).then(|| rules(user, passwords, &exceptions));
            match stated {
                stated if stated.as_deref() == held => Vec::new(),
                None => vec![(user, "ACL DELUSER", String::new())],
                Some(stated) => {
                    let is_revoked = held.is_some_and(|held| held.split(' ').any(|rule| rule == "nopass" || (rule.starts_with('#') && !stated.contains(rule))));
                    iter::chain([(user, "ACL SETUSER", format!("reset {stated}"))], is_revoked.then(|| (user, "CLIENT KILL USER", String::new()))).collect()
                }
            }
        });
        let mut batch = redis::pipe();
        batch.atomic().ignore_errors();
        let queued = changes.inspect(|(user, command, stated)| _ = batch.add_command(request(command).arg(*user).arg(stated.split_whitespace().collect::<Vec<_>>()).take()));
        let sent = queued.map(|(user, command, _)| (user, command)).collect::<Vec<_>>();
        let replies = batch.acl_save().query_async::<Vec<RedisResult<Value>>>(&mut self.0.clone()).await.map_err(|failure| NEVec::new(ValkeyError::command(ADMINISTRATOR, "EXEC")(failure)))?;
        let failures = iter::zip(sent.into_iter().chain([(ADMINISTRATOR, "ACL SAVE")]), replies).filter_map(|((user, command), reply)| reply.err().map(ValkeyError::command(user, command)));
        NEVec::try_from_vec(failures.collect()).map_or(Ok(()), Err)
    }

    pub async fn statistics(&self) -> Result<ServerSample, ValkeyError> { Ok(ServerSample::from_info(&self.ask::<String>("INFO ALL").await?, Timestamp::now())) }

    pub async fn other_data(&self, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, ValkeyError> {
        let prefixes = known.iter().map(|user| key_prefix(user)).collect::<Vec<_>>();
        let mut scanning = self.0.clone();
        let scanned = scanning.scan_options::<Vec<u8>>(ScanOptions::default().with_count(1_000)).await.map_err(ValkeyError::command(ADMINISTRATOR, "SCAN"))?;
        let foreign = scanned.try_filter(|key| ready(!prefixes.iter().any(|prefix| key.starts_with(prefix.as_bytes()))));
        let names = foreign.map_ok(|key| String::from_utf8_lossy(&key).split(':').next().unwrap_or_default().to_owned());
        names.take(8).try_collect().await.map_err(ValkeyError::command(ADMINISTRATOR, "SCAN"))
    }

    pub async fn clear(&self, user: &str) -> Result<(), ValkeyError> {
        const BATCH: usize = 1_000;
        self.reconcile(&BTreeMap::from([(user, Vec::new())])).await.map_err(|failures| failures.into_nonempty_iter().next().0)?;
        let mut scanning = self.0.clone();
        let matching = ScanOptions::default().with_pattern(format!("{}*", key_prefix(user))).with_count(BATCH);
        let keys = scanning.scan_options::<Vec<u8>>(matching).await.map_err(ValkeyError::command(user, "SCAN"))?;
        let batches = keys.try_chunks(BATCH).map_err(|TryChunksError(_, source)| ValkeyError::command(user, "SCAN")(source));
        batches.try_for_each(async |held| Cmd::unlink(held).query_async::<()>(&mut self.0.clone()).await.map_err(ValkeyError::command(user, "UNLINK"))).await
    }
}

impl FromRedisValue for Exceptions {
    fn from_redis_value(command: Value) -> Result<Self, ParsingError> {
        let (name, .., categories, _, places, nested) = <(String, Value, Value, Value, Value, Value, Vec<String>, Value, Vec<BTreeMap<String, Value>>, Vec<Self>)>::from_redis_value(command)?;
        let is_granted = categories.iter().any(|category| matches!(category.as_str(), "@read" | "@write"));
        let names_key = |flags: &[Value]| !flags.contains(&Value::SimpleString("not_key".to_owned()));
        let is_keyed = places.iter().any(|place| place.get("flags").and_then(Value::as_sequence).is_some_and(names_key));
        let own = (is_keyed != is_granted).then(|| format!(" {}{}", if is_keyed { '+' } else { '-' }, name.to_lowercase()));
        Ok(Self(nested.into_iter().flat_map(|held| held.0).chain(own).collect()))
    }
}

fn request(command: &str) -> Cmd { Cmd::new().arg(command.split(' ').collect::<Vec<_>>()).take() }

#[must_use]
pub fn key_prefix(user: &str) -> String {
    const RESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
    format!("{}:", utf8_percent_encode(user, RESERVED))
}

fn rules(user: &str, passwords: &[&SecretString], exceptions: &str) -> String {
    let hashes = passwords.iter().map(|password| format!(" #{}", password_hash(password))).collect::<BTreeSet<_>>().into_iter().collect::<String>();
    let (prefix, granted) = (key_prefix(user), "-@all +@read +@write +@hash +@connection +@transaction +@pubsub");
    match user {
        ADMINISTRATOR => format!("on{hashes} ~* &* +@all"),
        _ => format!("on{hashes} ~{prefix}* resetchannels &{prefix}* {granted}{exceptions} -@dangerous -pubsub -client|tracking +script|load +script|exists +info +time"),
    }
}

pub(crate) fn password_hash(password: &SecretString) -> String { hex::encode(Sha256::digest(password.expose_secret().as_bytes())) }
