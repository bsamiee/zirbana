use core::{future::ready, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashSet};

use futures::future::join;
use futures::stream::{self, StreamExt, TryChunksError, TryStreamExt};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use redis::aio::MultiplexedConnection;
use redis::{AsyncCommands, AsyncConnectionConfig, Cmd, ErrorKind, FromRedisValue, RedisConnectionInfo, RedisResult, ScanOptions, ServerErrorKind, Value, cmd, pipe};
use secrecy::ExposeSecret;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::acl::{Listing, pattern};
use crate::{Changes, Endpoint, Grant, Login, LoginState, ServerSample, Subject, ValkeyError, key_prefix};

// --- [MODULES] -------------------------------------------------------------------------

mod keys;

// --- [VALUES] --------------------------------------------------------------------------

const SCAN_COUNT: usize = 1_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::From)]
pub struct Server(MultiplexedConnection);

impl Server {
    // --- [CONNECTIONS]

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

    async fn request<T: FromRedisValue>(&self, name: &'static str, request: &Cmd) -> Result<T, ValkeyError> { request.query_async(&mut self.0.clone()).await.map_err(ValkeyError::command(name)) }

    pub async fn statistics(&self) -> Result<ServerSample, ValkeyError> {
        let info = self.request::<String>("INFO ALL", cmd("INFO").arg("ALL")).await?;
        Ok(ServerSample::from_info(&info, Timestamp::now()))
    }

    // --- [USERS]

    pub async fn users(&self) -> Result<BTreeSet<Vec<u8>>, ValkeyError> { self.request("ACL USERS", &Cmd::acl_users()).await }

    pub async fn login_states<'name>(&self, grants: &BTreeMap<&'name str, Grant<'_>>) -> Result<BTreeMap<&'name str, LoginState>, ValkeyError> { Ok(self.listing().await?.states(grants)) }

    pub async fn check_prefix(&self, prefix: &str) -> Result<(), ValkeyError> {
        let answer = Cmd::exists(prefix).query_async::<u64>(&mut self.0.clone()).await;
        answer.map(drop).map_err(|source| match source.kind() {
            ErrorKind::Server(ServerErrorKind::NoPerm) => ValkeyError::Prefix { prefix: prefix.to_owned(), source },
            _ => ValkeyError::command("EXISTS")(source),
        })
    }

    async fn listing(&self) -> Result<Listing, ValkeyError> {
        let (overrides, entries) = join(self.request("COMMAND", &cmd("COMMAND")), self.request("ACL LIST", &Cmd::acl_list())).await;
        Ok(Listing { overrides: overrides?, entries: entries? })
    }

    pub async fn reconcile(&self, changes: &Changes<'_>) -> Result<(), NEVec<ValkeyError>> {
        let refusals = match (changes.users.len(), changes.retired_namespaces.len()) {
            (0, 0) => Vec::new(),
            _ => self.change_users(changes).await.map_err(NEVec::new)?,
        };
        let is_applied = !refusals.iter().any(|refusal| matches!(refusal, ValkeyError::Command { subject: Some(Subject::User(_)), .. }));
        let erasing = stream::iter(changes.erased_namespaces.iter().filter(|_| is_applied)).then(async |&namespace| {
            let erased = self.erase(namespace).await;
            erased.err().map(|source| ValkeyError::Command { command: "UNLINK", subject: Some(Subject::Namespace(namespace.to_owned())), source })
        });
        let unerased = erasing.collect::<Vec<_>>().await;
        NEVec::try_from_vec(refusals.into_iter().chain(unerased.into_iter().flatten()).collect()).map_or(Ok(()), Err)
    }

    async fn change_users(&self, changes: &Changes<'_>) -> Result<Vec<ValkeyError>, ValkeyError> {
        let (listing, saving) = join(self.listing(), self.saving()).await;
        let unsaved = saving.is_none().then_some(ValkeyError::Unsaved);
        let saving = saving.map(|(command, request)| ((command, None), request));
        let (subjects, requests): (Vec<_>, Vec<_>) = listing?.requests(changes).into_iter().chain(saving).unzip();
        let mut batch = pipe();
        requests.into_iter().for_each(|request| _ = batch.add_command(request));
        batch.atomic().ignore_errors();
        let replies = batch.query_async::<Vec<RedisResult<Value>>>(&mut self.0.clone()).await.map_err(ValkeyError::command("EXEC"))?;
        let refusals = iter::zip(subjects, replies).filter_map(|((command, subject), reply)| Some(ValkeyError::Command { command, subject, source: reply.err()? }));
        Ok(refusals.chain(unsaved).collect())
    }

    async fn saving(&self) -> Option<(&'static str, Cmd)> {
        let (settings, modules) =
            join(self.request::<BTreeMap<String, String>>("CONFIG GET", cmd("CONFIG").arg(("GET", "aclfile"))), self.request::<Vec<BTreeMap<String, Value>>>("MODULE LIST", cmd("MODULE").arg("LIST")))
                .await;
        let is_from_file = |module: &BTreeMap<String, Value>| {
            let path = module.get("path").filter(|path| !matches!(path, Value::BulkString(path) if path.is_empty()));
            path.is_some() && path != module.get("name")
        };
        let has_acl_file = !settings.is_ok_and(|settings| settings.get("aclfile").is_some_and(String::is_empty));
        let is_rewritable = modules.is_ok_and(|modules| !modules.iter().any(is_from_file));
        match (has_acl_file, is_rewritable) {
            (true, _) => Some(("ACL SAVE", Cmd::acl_save())),
            (false, true) => Some(("CONFIG REWRITE", cmd("CONFIG").arg("REWRITE").take())),
            (false, false) => None,
        }
    }

    // --- [KEYS]

    pub async fn other_prefixes(&self, namespaces: &BTreeSet<&str>, limit: usize) -> Result<BTreeSet<String>, ValkeyError> {
        let mut prefixes = namespaces.iter().map(|namespace| key_prefix(namespace).into_bytes()).collect::<HashSet<_>>();
        let mut scanning = self.0.clone();
        let keys = scanning.scan_options::<Vec<u8>>(ScanOptions::default().with_count(SCAN_COUNT)).await.map_err(ValkeyError::command("SCAN"))?;
        let others = keys.try_filter_map(|key| {
            let prefix = key.split_inclusive(|&byte| byte == b':').next().unwrap_or_default();
            ready(Ok(prefixes.insert(prefix.to_vec()).then(|| String::from_utf8_lossy(prefix).into_owned())))
        });
        others.take(limit).try_collect().await.map_err(ValkeyError::command("SCAN"))
    }

    async fn erase(&self, namespace: &str) -> RedisResult<()> {
        let mut scanning = self.0.clone();
        let matching = ScanOptions::default().with_pattern(pattern(namespace)).with_count(SCAN_COUNT);
        let batches = scanning.scan_options::<Vec<u8>>(matching).await?.try_chunks(SCAN_COUNT).map_err(|TryChunksError(_, source)| source);
        batches.try_for_each(async |batch| Cmd::unlink(batch).query_async(&mut self.0.clone()).await).await
    }
}
