use core::{future::ready, iter, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{self, ErrorKind};

use futures::{StreamExt, TryStreamExt, future::join, stream::TryChunksError};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use redis::aio::MultiplexedConnection;
use redis::{
    AsyncCommands, AsyncConnectionConfig, Client, Cmd, FromRedisValue, IntoConnectionInfo, ParsingError, RedisConnectionInfo, RedisError, RedisResult, ScanOptions, ServerErrorKind, Value, cmd,
    parse_redis_value, pipe,
};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, copy_buf};

use crate::{ServerSample, key_prefix};

// --- [VALUES] --------------------------------------------------------------------------

pub const ADMINISTRATOR: &str = "default";
const SCAN_COUNT: usize = 1_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ValkeyError {
    #[error("connection to port {port} failed: {failure}")]
    Connection {
        port: NonZero<u16>,
        #[source]
        failure: RedisError,
    },
    #[error("`{command}` of user `{user}` failed: {failure}")]
    Command {
        user: String,
        command: &'static str,
        #[source]
        failure: RedisError,
    },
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
            (false, true) => Some(format!(" +{}", name.to_ascii_lowercase())),
            (true, false) => Some(format!(" -{}", name.to_ascii_lowercase())),
            _ => None,
        };
        Ok(Self(subcommands.into_iter().flat_map(|subcommand| subcommand.0).chain(override_rule).collect()))
    }
}

#[derive(Debug, Clone, derive_more::From)]
pub struct Server(MultiplexedConnection);

impl Server {
    // --- [CONNECTIONS]

    pub async fn connect(port: NonZero<u16>, (user, password): (&str, &SecretString), timeout: Duration) -> Result<Self, ValkeyError> {
        let opened = async {
            let settings = RedisConnectionInfo::default().set_username(user).set_password(password.expose_secret());
            let client = Client::open((Ipv4Addr::LOCALHOST.to_string(), port.get()).into_connection_info()?.set_redis_settings(settings))?;
            client.get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_connection_timeout(Some(timeout)).set_response_timeout(Some(timeout))).await
        };
        opened.await.map(Self).map_err(|failure| match failure.kind() {
            redis::ErrorKind::AuthenticationFailed => ValkeyError::command(user, "AUTH")(failure),
            _ => ValkeyError::Connection { port, failure },
        })
    }

    pub async fn statistics(&self) -> Result<ServerSample, ValkeyError> {
        let info = cmd("INFO").arg("ALL").query_async::<String>(&mut self.0.clone()).await.map_err(ValkeyError::command(ADMINISTRATOR, "INFO ALL"))?;
        Ok(ServerSample::from_info(&info, Timestamp::now()))
    }

    // --- [ADMINISTRATORS]

    pub async fn issue_administrator(&self, user: &str, password: &SecretString) -> Result<(), ValkeyError> {
        let rules = acl_rules(None, &[password]);
        let mut client = self.0.clone();
        Cmd::acl_setuser(user).arg("reset").arg(rules.split_whitespace().collect::<Vec<_>>()).query_async::<()>(&mut client).await.map_err(ValkeyError::command(user, "ACL SETUSER"))?;
        Cmd::acl_save().query_async(&mut client).await.map_err(ValkeyError::command(user, "ACL SAVE"))
    }

    pub async fn retire_administrator(&self, user: &str) -> Result<(), ValkeyError> {
        let mut client = self.0.clone();
        match user {
            ADMINISTRATOR => {
                Cmd::acl_setuser(user).arg("reset").query_async::<()>(&mut client).await.map_err(ValkeyError::command(user, "ACL SETUSER"))?;
                cmd("CLIENT").arg(("KILL", "USER", user)).query_async::<u64>(&mut client).await.map_err(ValkeyError::command(user, "CLIENT KILL USER"))?;
            }
            _ => Cmd::acl_deluser(&[user]).query_async::<u64>(&mut client).await.map(drop).map_err(ValkeyError::command(user, "ACL DELUSER"))?,
        }
        Cmd::acl_save().query_async(&mut client).await.map_err(ValkeyError::command(user, "ACL SAVE"))
    }

    // --- [USERS]

    pub async fn users(&self) -> Result<BTreeSet<Vec<u8>>, ValkeyError> { self.0.clone().acl_users().await.map_err(ValkeyError::command(ADMINISTRATOR, "ACL USERS")) }

    pub async fn reconcile<'user>(
        &self,
        users: impl IntoIterator<Item = (&'user str, &'user str, &'user [&'user SecretString])>,
        removed: impl IntoIterator<Item = &'user str>,
    ) -> Result<(), NEVec<ValkeyError>> {
        let (commands, listed) = join(cmd("COMMAND").query_async::<Vec<CommandRules>>(&mut self.0.clone()), self.0.clone().acl_list::<Vec<Vec<u8>>>()).await;
        let commands = commands.map_err(ValkeyError::command(ADMINISTRATOR, "COMMAND")).map_err(NEVec::new)?;
        let exceptions = commands.into_iter().flat_map(|command| command.0).collect::<BTreeSet<_>>().into_iter().collect::<String>();
        let entries = listed.map_err(ValkeyError::command(ADMINISTRATOR, "ACL LIST")).map_err(NEVec::new)?;
        let existing = entries
            .iter()
            .filter_map(|line| {
                let mut fields = line.strip_prefix(b"user ")?.splitn(2, |&byte| byte == b' ');
                Some((fields.next()?, fields.next()?))
            })
            .collect::<BTreeMap<_, _>>();
        let retired = removed.into_iter().map(|namespace| pattern(namespace).into_bytes()).collect::<HashSet<_>>();
        let changes = users.into_iter().map(|(user, namespace, passwords)| (user.as_bytes(), (namespace, passwords))).collect::<BTreeMap<_, _>>();
        let former = existing.iter().filter_map(|(&user, &acl)| (!changes.contains_key(user) && retired.contains(scope(acl)?)).then_some((user, None)));
        let desired = changes.iter().map(|(&user, &(namespace, passwords))| {
            let scope = (user != ADMINISTRATOR.as_bytes()).then_some((namespace, exceptions.as_str()));
            (user, (!passwords.is_empty()).then(|| acl_rules(scope, passwords)))
        });
        let mut batch = pipe();
        batch.atomic().ignore_errors();
        let queued = desired.chain(former).flat_map(|(user, desired)| {
            let current = existing.get(user).map(|acl| acl.split(|&byte| byte == b' ').filter(|&rule| rule != b"sanitize-payload"));
            match (desired, current) {
                (None, None) => [None, None],
                (Some(rules), Some(acl)) if acl.clone().eq(rules.split_ascii_whitespace().map(str::as_bytes)) => [None, None],
                (None, Some(_)) => {
                    batch.acl_deluser(&[user]);
                    [Some((user, "ACL DELUSER")), None]
                }
                (Some(rules), current) => {
                    let rules = rules.split_ascii_whitespace().map(str::as_bytes).collect::<Vec<_>>();
                    let revoked = current.is_some_and(|mut acl| acl.any(|rule| rule == b"nopass" || (rule.starts_with(b"#") && !rules.contains(&rule))));
                    batch.acl_setuser(user).arg("reset").arg(rules);
                    let disconnect = revoked.then(|| {
                        batch.cmd("CLIENT").arg(("KILL", "USER", user));
                        (user, "CLIENT KILL USER")
                    });
                    [Some((user, "ACL SETUSER")), disconnect]
                }
            }
        });
        let sent = queued.flatten().chain([(ADMINISTRATOR.as_bytes(), "ACL SAVE")]).collect::<Vec<_>>();
        let replies = batch.acl_save().query_async::<Vec<RedisResult<Value>>>(&mut self.0.clone()).await.map_err(|failure| NEVec::new(ValkeyError::command(ADMINISTRATOR, "EXEC")(failure)))?;
        let failures = iter::zip(sent, replies).filter_map(|((user, command), reply)| {
            let failure = reply.err()?;
            let user = str::from_utf8(user).map_or_else(|_| user.escape_ascii().to_string(), str::to_owned);
            Some(ValkeyError::Command { failure, user, command })
        });
        NEVec::try_from_vec(failures.collect()).map_or(Ok(()), Err)
    }

    // --- [NAMESPACES]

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

    pub async fn clear(&self, namespace: &str) -> Result<(), ValkeyError> {
        self.reconcile([], [namespace]).await.map_err(|failures| failures.into_nonempty_iter().next().0)?;
        let mut scanning = self.0.clone();
        let matching = ScanOptions::default().with_pattern(pattern(namespace)).with_count(SCAN_COUNT);
        let keys = scanning.scan_options::<Vec<u8>>(matching).await.map_err(ValkeyError::command(ADMINISTRATOR, "SCAN"))?;
        let batches = keys.try_chunks(SCAN_COUNT).map_err(|TryChunksError(_, source)| ValkeyError::command(ADMINISTRATOR, "SCAN")(source));
        batches.try_for_each(async |batch| Cmd::unlink(batch).query_async::<()>(&mut self.0.clone()).await.map_err(ValkeyError::command(ADMINISTRATOR, "UNLINK"))).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCESS_CONTROL]

fn pattern(namespace: &str) -> String { format!("{}*", key_prefix(namespace)) }

fn scope(acl: &[u8]) -> Option<&[u8]> {
    let mut patterns = acl.split(|&byte| byte == b' ').filter(|rule| matches!(rule.first(), Some(b'~' | b'&' | b'%' | b'(')) || rule.starts_with(b"role="));
    match (patterns.next()?, patterns.next()?, patterns.next()) {
        ([b'~', keys @ ..], [b'&', channels @ ..], None) if keys == channels => Some(keys),
        _ => None,
    }
}

pub(super) fn acl_rules(scope: Option<(&str, &str)>, passwords: &[&SecretString]) -> String {
    let hash = |password: &SecretString| format!(" #{}", hex::encode(Sha256::digest(password.expose_secret().as_bytes())));
    let hashes = passwords.iter().copied().map(hash).collect::<BTreeSet<_>>().into_iter().collect::<String>();
    match scope {
        None => format!("on{hashes} ~* &* +@all"),
        Some((namespace, exceptions)) => {
            let pattern = pattern(namespace);
            let grants = "-@all +@read +@write +@hash +@connection +@transaction +@pubsub";
            format!("on{hashes} ~{pattern} resetchannels &{pattern} {grants}{exceptions} -@dangerous -pubsub -client|tracking +script|load +script|exists +info +time")
        }
    }
}

// --- [REPLICATION]

pub async fn copy_dataset(server: impl AsyncRead + AsyncWrite + Unpin, (user, password): (&str, &SecretString), output: &mut (impl AsyncWrite + Unpin)) -> Result<u64, ValkeyError> {
    let mut server = BufReader::new(server);
    let handshake = pipe().cmd("AUTH").arg((user, password.expose_secret())).cmd("REPLCONF").arg(("capa", "eof", "rdb-only", 1, "version", "255.255.255")).get_packed_pipeline();
    exchange(&mut server, &handshake).await.map_err(ValkeyError::command(user, "AUTH"))?;
    match exchange(&mut server, &[]).await {
        Err(failure) if failure.kind() == redis::ErrorKind::Server(ServerErrorKind::ResponseError) => Ok(()),
        reply => reply.map(drop),
    }
    .map_err(ValkeyError::command(user, "REPLCONF"))?;
    let header = exchange(&mut server, &cmd("SYNC").get_packed_command()).await.map_err(ValkeyError::command(user, "SYNC"))?;
    let copying = async {
        let copied = match header.strip_prefix("$EOF:") {
            Some(marker) if !marker.is_empty() => {
                let (mut buffer, mut total) = (Vec::with_capacity(1 << 16), 0);
                loop {
                    (server.read_buf(&mut buffer).await? > 0).then_some(()).ok_or(ErrorKind::UnexpectedEof)?;
                    let end = buffer.windows(marker.len()).position(|part| part == marker.as_bytes());
                    let bytes = end.unwrap_or_else(|| buffer.len().saturating_sub(marker.len() - 1));
                    output.write_all(buffer.drain(..bytes).as_slice()).await?;
                    total += bytes as u64;
                    if end.is_some() {
                        break total;
                    }
                }
            }
            _ => {
                let length = header.strip_prefix('$').ok_or(ErrorKind::InvalidData)?.parse().map_err(|source| io::Error::new(ErrorKind::InvalidData, source))?;
                let bytes = copy_buf(&mut server.take(length), output).await?;
                (bytes == length).then_some(bytes).ok_or(ErrorKind::UnexpectedEof)?
            }
        };
        output.flush().await?;
        Ok(copied)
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
    match line.strip_suffix("\r\n") {
        Some(header) if header.starts_with('$') => Ok(header.to_owned()),
        _ => parse_redis_value(line.as_bytes()).and_then(Value::extract_error).map(|_| line),
    }
}
