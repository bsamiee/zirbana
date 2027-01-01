use core::{future::ready, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashSet};

use futures::future::{TryFutureExt, join};
use futures::stream::{self, Stream, StreamExt, TryChunksError, TryStreamExt};
use jiff::Timestamp;
use redis::aio::MultiplexedConnection;
use redis::{AsyncCommands, AsyncConnectionConfig, Cmd, ErrorKind, FromRedisValue, RedisConnectionInfo, RedisResult, ScanOptions, ServerErrorKind, Value, pipe};
use secrecy::ExposeSecret;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::acl::{Listing, Request, pattern};
use crate::{Changes, Endpoint, Grant, Login, LoginState, ServerSample, Subject, ValkeyError, key_prefix};

// --- [MODULES] -------------------------------------------------------------------------

mod keys;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::From)]
pub struct Server(MultiplexedConnection);

impl Server {
    const SCAN_COUNT: usize = 1_000;

    pub async fn connect(endpoint: &Endpoint, login: Login<'_>, timeout: Duration) -> Result<Self, ValkeyError> {
        let opening = async { Self::over(endpoint.open().await?, login, Some(timeout)).await };
        tokio::time::timeout(timeout, opening).await.unwrap_or_else(|elapsed| Err(endpoint.unreachable(elapsed.into())))
    }

    pub async fn over(stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static, login: Login<'_>, response_timeout: Option<Duration>) -> Result<Self, ValkeyError> {
        let credentials = RedisConnectionInfo::default().set_username(login.user).set_password(login.password.expose_secret());
        let settings = AsyncConnectionConfig::new().set_response_timeout(response_timeout);
        let (connection, driver) = MultiplexedConnection::new_with_config(&credentials, stream, settings).await.map_err(ValkeyError::sign_in(login))?;
        drop(tokio::spawn(driver));
        Ok(Self(connection))
    }

    pub async fn statistics(&self) -> Result<ServerSample, ValkeyError> {
        let info = self.request::<String>("INFO ALL").await?;
        Ok(ServerSample::from_info(&info, Timestamp::now()))
    }

    async fn request<T: FromRedisValue>(&self, command: &'static str) -> Result<T, ValkeyError> {
        let request = Request { command, .. };
        request.encode().query_async(&mut self.0.clone()).await.map_err(|source| request.refused(source))
    }

    // --- [USERS]

    pub async fn users(&self) -> Result<BTreeSet<Vec<u8>>, ValkeyError> { self.request("ACL USERS").await }
    pub async fn login_states<'name>(&self, grants: &BTreeMap<&'name str, Grant<'_>>) -> Result<BTreeMap<&'name str, LoginState>, ValkeyError> { Ok(self.listing().await?.states(grants)) }

    pub async fn check_prefix(&self, prefix: &str) -> Result<(), ValkeyError> {
        let answer = Cmd::exists(prefix).query_async::<u64>(&mut self.0.clone()).await;
        answer.map(drop).map_err(|source| match source.kind() {
            ErrorKind::Server(ServerErrorKind::NoPerm) => ValkeyError::Prefix { prefix: prefix.to_owned(), source },
            _ => ValkeyError::command("EXISTS")(source),
        })
    }

    pub async fn reconcile(&self, changes: &Changes<'_>) -> Result<(), ValkeyError> {
        let refusals = match (changes.users.len(), changes.retired_namespaces.len()) {
            (0, 0) => Vec::new(),
            _ => self.change_users(changes).await?,
        };
        let is_applied = refusals.iter().all(|refusal| refusal.user().is_none());
        let erasing = stream::iter(changes.erased_namespaces.iter().filter(|_| is_applied)).then(async |&namespace| {
            let erased = self.erase(namespace).await;
            erased.err().map(|source| ValkeyError::Command { command: "UNLINK", subject: Some(Subject::Namespace(namespace.to_owned())), source })
        });
        let unerased = erasing.collect::<Vec<_>>().await;
        ValkeyError::all(refusals.into_iter().chain(unerased.into_iter().flatten()))
    }

    async fn listing(&self) -> Result<Listing, ValkeyError> {
        let (overrides, entries) = join(self.request("COMMAND"), self.request("ACL LIST")).await;
        Ok(Listing { overrides: overrides?, entries: entries? })
    }

    async fn change_users(&self, changes: &Changes<'_>) -> Result<Vec<ValkeyError>, ValkeyError> {
        let (listing, saving) = join(self.listing(), self.saving()).await;
        let (listing, unsaved) = (listing?, saving.is_none().then_some(ValkeyError::Unsaved));
        let requests = listing.requests(changes).into_iter().chain(saving.map(|command| Request { command, .. })).collect::<Vec<_>>();
        let mut batch = pipe();
        requests.iter().for_each(|request| _ = batch.add_command(request.encode()));
        let replies = batch.atomic().ignore_errors().query_async::<Vec<RedisResult<Value>>>(&mut self.0.clone()).await.map_err(ValkeyError::command("EXEC"))?;
        let refusals = iter::zip(requests, replies).filter_map(|(request, reply)| Some(request.refused(reply.err()?)));
        Ok(refusals.chain(unsaved).collect())
    }

    async fn saving(&self) -> Option<&'static str> {
        let (settings, modules) = join(self.request::<BTreeMap<String, String>>("CONFIG GET aclfile"), self.request::<Vec<BTreeMap<String, Value>>>("MODULE LIST")).await;
        let is_from_file = |module: &BTreeMap<String, Value>| module.get("path").is_some_and(|path| *path != Value::BulkString(Vec::new()) && Some(path) != module.get("name"));
        let has_acl_file = !settings.is_ok_and(|settings| settings.get("aclfile").is_some_and(String::is_empty));
        let is_rewritable = modules.is_ok_and(|modules| !modules.iter().any(is_from_file));
        match (has_acl_file, is_rewritable) {
            (true, _) => Some("ACL SAVE"),
            (false, true) => Some("CONFIG REWRITE"),
            (false, false) => None,
        }
    }

    // --- [KEYS]

    pub async fn other_prefixes(&self, namespaces: &BTreeSet<&str>, limit: usize) -> Result<BTreeSet<String>, ValkeyError> {
        let mut connection = self.0.clone();
        let mut prefixes = namespaces.iter().map(|namespace| key_prefix(namespace).into_bytes()).collect::<HashSet<_>>();
        let others = scan(&mut connection, "*", Self::SCAN_COUNT).try_filter_map(|key| {
            let prefix = key.split_inclusive(|&byte| byte == b':').next().unwrap_or_default();
            ready(Ok(prefixes.insert(prefix.to_vec()).then(|| String::from_utf8_lossy(prefix).into_owned())))
        });
        others.take(limit).try_collect().await.map_err(ValkeyError::command("SCAN"))
    }

    async fn erase(&self, namespace: &str) -> RedisResult<()> {
        let mut connection = self.0.clone();
        let batches = scan(&mut connection, &pattern(namespace), Self::SCAN_COUNT).try_chunks(Self::SCAN_COUNT).map_err(|TryChunksError(_, source)| source);
        batches.try_for_each(async |keys| Cmd::unlink(keys).query_async(&mut self.0.clone()).await).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn scan<'scan>(connection: &'scan mut MultiplexedConnection, pattern: &str, count: usize) -> impl Stream<Item = RedisResult<Vec<u8>>> + use<'scan> {
    connection.scan_options(ScanOptions::default().with_pattern(pattern).with_count(count)).try_flatten_stream()
}
