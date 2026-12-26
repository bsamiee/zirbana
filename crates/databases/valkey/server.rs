use core::{future::ready, iter, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{self, ErrorKind};

use futures::{StreamExt, TryStreamExt, future::join, stream::TryChunksError};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use redis::aio::MultiplexedConnection;
use redis::{
    AsyncCommands, AsyncConnectionConfig, Client, Cmd, FromRedisValue, IntoConnectionInfo, ParsingError, RedisConnectionInfo, RedisError, RedisResult, ScanOptions, Value, cmd, parse_redis_value, pipe,
};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::{ServerSample, key_prefix};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ADMINISTRATOR: &str = "default";
const SCAN_COUNT: usize = 1_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ValkeyError {
    #[error("connection to port {port} failed: {failure}")]
    Connection { port: NonZero<u16>, failure: RedisError },
    #[error("`{command}` of user `{user}` failed: {failure}")]
    Command { user: String, command: &'static str, failure: RedisError },
    #[error("could not copy the server's dataset")]
    Snapshot { source: io::Error },
}

impl ValkeyError {
    fn command(user: &str, command: &'static str) -> impl FnOnce(RedisError) -> Self { move |failure| Self::Command { user: user.to_owned(), command, failure } }
}

struct CommandRules(Vec<String>);

impl FromRedisValue for CommandRules {
    fn from_redis_value(command: Value) -> Result<Self, ParsingError> {
        let (name, .., categories, _, keys, subcommands) = <(String, Value, Value, Value, Value, Value, Vec<String>, Value, Vec<BTreeMap<String, Value>>, Vec<Self>)>::from_redis_value(command)?;
        let is_granted = categories.iter().any(|category| matches!(category.as_str(), "@read" | "@write"));
        let is_key = |flags: &[Value]| !flags.iter().any(|flag| matches!(flag, Value::SimpleString(label) if label == "not_key"));
        let has_keys = keys.iter().any(|spec| spec.get("flags").and_then(Value::as_sequence).is_some_and(is_key));
        let override_rule = match (is_granted, has_keys) {
            (false, true) => Some(format!(" +{}", name.to_lowercase())),
            (true, false) => Some(format!(" -{}", name.to_lowercase())),
            _ => None,
        };
        Ok(Self(subcommands.into_iter().flat_map(|subcommand| subcommand.0).chain(override_rule).collect()))
    }
}

#[derive(Debug, Clone, derive_more::From)]
pub struct Server(MultiplexedConnection);

impl Server {
    pub async fn connect(port: NonZero<u16>, password: &SecretString, timeout: Duration) -> Result<Self, ValkeyError> {
        let opened = async {
            let settings = RedisConnectionInfo::default().set_username(ADMINISTRATOR).set_password(password.expose_secret());
            let client = Client::open((Ipv4Addr::LOCALHOST.to_string(), port.get()).into_connection_info()?.set_redis_settings(settings))?;
            client.get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_connection_timeout(Some(timeout)).set_response_timeout(Some(timeout))).await
        };
        opened.await.map(Self).map_err(|failure| match failure.kind() {
            redis::ErrorKind::AuthenticationFailed => ValkeyError::command(ADMINISTRATOR, "AUTH")(failure),
            _ => ValkeyError::Connection { port, failure },
        })
    }

    async fn query<T: FromRedisValue>(&self, command: &'static str) -> Result<T, ValkeyError> {
        Cmd::new().arg(command.split(' ').collect::<Vec<_>>()).query_async(&mut self.0.clone()).await.map_err(ValkeyError::command(ADMINISTRATOR, command))
    }

    pub async fn statistics(&self) -> Result<ServerSample, ValkeyError> { Ok(ServerSample::from_info(&self.query::<String>("INFO ALL").await?, Timestamp::now())) }

    pub async fn reconcile(&self, users: &BTreeMap<&str, Vec<&SecretString>>) -> Result<(), NEVec<ValkeyError>> {
        let (commands, listed) = join(self.query::<Vec<CommandRules>>("COMMAND"), self.query::<Vec<Vec<u8>>>("ACL LIST")).await;
        let exceptions = commands.map_err(NEVec::new)?.into_iter().flat_map(|command| command.0).collect::<BTreeSet<_>>().into_iter().collect::<String>();
        let entries = listed.map_err(NEVec::new)?.into_iter().map(|line| String::from_utf8_lossy(&line).replace(" sanitize-payload", "")).collect::<Vec<_>>();
        let existing = entries.iter().rev().filter_map(|line| line.strip_prefix("user ")?.split_once(' ')).collect::<HashMap<_, _>>();
        let mut batch = pipe();
        batch.atomic().ignore_errors();
        let queued = users.iter().flat_map(|(&user, passwords)| {
            let current = existing.get(user).copied();
            let desired = (!passwords.is_empty()).then(|| acl_rules(user, passwords, &exceptions));
            match desired {
                desired if desired.as_deref() == current => [None, None],
                None => {
                    batch.acl_deluser(&[user]);
                    [Some((user, "ACL DELUSER")), None]
                }
                Some(rules) => {
                    batch.acl_setuser(user).arg("reset").arg(rules.split_whitespace().collect::<Vec<_>>());
                    let revoked = current.is_some_and(|acl| acl.split(' ').any(|rule| rule == "nopass" || (rule.starts_with('#') && !rules.contains(rule))));
                    let disconnect = revoked.then(|| {
                        batch.cmd("CLIENT").arg(("KILL", "USER", user));
                        (user, "CLIENT KILL USER")
                    });
                    [Some((user, "ACL SETUSER")), disconnect]
                }
            }
        });
        let sent = queued.flatten().chain([(ADMINISTRATOR, "ACL SAVE")]).collect::<Vec<_>>();
        let replies = batch.acl_save().query_async::<Vec<RedisResult<Value>>>(&mut self.0.clone()).await.map_err(|failure| NEVec::new(ValkeyError::command(ADMINISTRATOR, "EXEC")(failure)))?;
        let failures = iter::zip(sent, replies).filter_map(|((user, command), reply)| reply.err().map(ValkeyError::command(user, command)));
        NEVec::try_from_vec(failures.collect()).map_or(Ok(()), Err)
    }

    pub async fn other_data(&self, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, ValkeyError> {
        let prefixes = known.iter().map(|user| key_prefix(user).into_bytes()).collect::<HashSet<_>>();
        let mut scanning = self.0.clone();
        let keys = scanning.scan_options::<Vec<u8>>(ScanOptions::default().with_count(SCAN_COUNT)).await.map_err(ValkeyError::command(ADMINISTRATOR, "SCAN"))?;
        let unknown = keys.try_filter_map(|key| {
            let prefix = key.split_inclusive(|&byte| byte == b':').next().unwrap_or_default();
            ready(Ok((!prefixes.contains(prefix)).then(|| String::from_utf8_lossy(prefix.strip_suffix(b":").unwrap_or(prefix)).into_owned())))
        });
        unknown.take(8).try_collect().await.map_err(ValkeyError::command(ADMINISTRATOR, "SCAN"))
    }

    pub async fn clear(&self, user: &str) -> Result<(), ValkeyError> {
        self.reconcile(&BTreeMap::from([(user, Vec::new())])).await.map_err(|failures| failures.into_nonempty_iter().next().0)?;
        let mut scanning = self.0.clone();
        let matching = ScanOptions::default().with_pattern(format!("{}*", key_prefix(user))).with_count(SCAN_COUNT);
        let keys = scanning.scan_options::<Vec<u8>>(matching).await.map_err(ValkeyError::command(user, "SCAN"))?;
        let batches = keys.try_chunks(SCAN_COUNT).map_err(|TryChunksError(_, source)| ValkeyError::command(user, "SCAN")(source));
        batches.try_for_each(async |batch| Cmd::unlink(batch).query_async::<()>(&mut self.0.clone()).await.map_err(ValkeyError::command(user, "UNLINK"))).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCESS_CONTROL]

pub(crate) fn acl_rules(user: &str, passwords: &[&SecretString], exceptions: &str) -> String {
    let hash = |password: &SecretString| format!(" #{}", hex::encode(Sha256::digest(password.expose_secret().as_bytes())));
    let hashes = passwords.iter().copied().map(hash).collect::<BTreeSet<_>>().into_iter().collect::<String>();
    match user {
        ADMINISTRATOR => format!("on{hashes} ~* &* +@all"),
        _ => {
            let prefix = key_prefix(user);
            let grants = "-@all +@read +@write +@hash +@connection +@transaction +@pubsub";
            format!("on{hashes} ~{prefix}* resetchannels &{prefix}* {grants}{exceptions} -@dangerous -pubsub -client|tracking +script|load +script|exists +info +time")
        }
    }
}

// --- [REPLICATION]

pub async fn copy_dataset(server: impl AsyncRead + AsyncWrite + Unpin, password: &SecretString, output: &mut (impl AsyncWrite + Unpin)) -> Result<u64, ValkeyError> {
    let mut server = BufReader::new(server);
    let handshake = pipe().cmd("AUTH").arg((ADMINISTRATOR, password.expose_secret())).cmd("REPLCONF").arg(("capa", "eof", "rdb-only", 1, "version", "255.255.255")).get_packed_pipeline();
    exchange(&mut server, &handshake).await.map_err(ValkeyError::command(ADMINISTRATOR, "AUTH"))?;
    drop(exchange(&mut server, &[]).await);
    let header = exchange(&mut server, &cmd("SYNC").get_packed_command()).await.map_err(ValkeyError::command(ADMINISTRATOR, "SYNC"))?;
    let copying = async {
        let (delimiter, length) = match header.strip_prefix("$EOF:") {
            Some(marker) => (marker, u64::MAX),
            None => ("", header.trim_start_matches('$').parse().map_err(|source| io::Error::new(ErrorKind::InvalidData, source))?),
        };
        let mut dataset = server.take(length);
        let (mut buffer, mut copied) = (Vec::with_capacity(1 << 16), 0);
        while dataset.read_buf(&mut buffer).await? > 0 {
            let bytes = buffer.len().saturating_sub(delimiter.len());
            output.write_all(buffer.drain(..bytes).as_slice()).await?;
            copied += bytes as u64;
        }
        output.flush().await?;
        (buffer == delimiter.as_bytes() && (length == u64::MAX || length == copied)).then_some(copied).ok_or_else(|| io::Error::from(ErrorKind::UnexpectedEof))
    };
    copying.await.map_err(|source| ValkeyError::Snapshot { source })
}

async fn exchange(server: &mut (impl AsyncBufRead + AsyncWrite + Unpin), request: &[u8]) -> RedisResult<String> {
    server.write_all(request).await?;
    server.flush().await?;
    let mut line = String::new();
    while server.read_line(&mut line).await? > 0 && line == "\n" {
        line.clear();
    }
    match parse_redis_value(line.as_bytes()).and_then(Value::extract_error) {
        Err(refusal) if !line.starts_with('$') => Err(refusal),
        Ok(_) | Err(_) => Ok(line.trim_end().to_owned()),
    }
}
