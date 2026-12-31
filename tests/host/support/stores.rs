use core::num::NonZero;
use core::time::Duration;
use std::io;

use aws_sdk_s3::error::{DisplayErrorContext, ProvideErrorMetadata};
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::ServerSideEncryption;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Cmd, ErrorKind, FromRedisValue, IntoConnectionInfo, RedisConnectionInfo, RedisResult, ToRedisArgs};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sqlx::PgConnection;
use zirbana::app::process::Ready;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::aws_sdk::policies::{Policy, Statement};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{S3Compatible, s3_compatible};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::record::Instance;
use zirbana_docker::ProjectClient;
use zirbana_docker::containers::exec::Limits;
#[cfg(target_os = "linux")]
use zirbana_docker_tests::Network;
use zirbana_docker_tests::Service;
use zirbana_object_storage::servers::{Access, Desired, Engine, Grant, Server};
use zirbana_object_storage::{Endpoint, ObjectStorage, REGION};
use zirbana_placement::catalog::Generated;

#[cfg(target_os = "linux")]
use super::machines::Machine;
#[cfg(target_os = "linux")]
use super::services::recorded_port;

// --- [VALUES] --------------------------------------------------------------------------

const ADMINISTRATOR: AccessKey<'static> = AccessKey { id: "admin", secret: "admin-trial", session_token: None };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Answer {
    Holds(String),
    Nothing,
    Refused,
}

impl From<Option<String>> for Answer {
    fn from(mark: Option<String>) -> Self { mark.map_or(Self::Nothing, Self::Holds) }
}

#[derive(Debug, Clone)]
struct Login {
    object: String,
    port: NonZero<u16>,
    user: String,
    password: SecretString,
}

impl Login {
    fn issued(state: &Snapshot, share: &str) -> io::Result<Self> {
        Self::found(state, share, share.to_owned(), |server| {
            let key = || Some((server.share_secret(share, Generated::AccessKeyId)?.expose_secret(), server.share_secret(share, Generated::SecretAccessKey)?));
            server.login(share).or_else(key)
        })
    }

    #[cfg(target_os = "linux")]
    fn administrator(state: &Snapshot, beside: &str, object: String) -> io::Result<Self> {
        Self::found(state, beside, object, |server| {
            let is_database = recorded_port(server, zirbana_postgres::installation::PORT).is_ok();
            Some((if is_database { zirbana_postgres::installation::ADMINISTRATOR } else { zirbana_valkey::ADMINISTRATOR }, server.secrets.get(&Generated::Password)?))
        })
    }

    fn found(state: &Snapshot, beside: &str, object: String, login: impl for<'record> Fn(&'record Instance) -> Option<(&'record str, &'record SecretString)>) -> io::Result<Self> {
        let found = state.services.instances.values().find(|server| server.shares.contains_key(beside)).and_then(|server| {
            let ((_, &port), (user, password)) = server.members.values().find_map(|member| member.ports.first_key_value()).zip(login(server))?;
            Some((port, user.to_owned(), password.clone()))
        });
        let (port, user, password) = found.ok_or_else(|| io::Error::other(format!("no server recorded for {beside} has a login for {object}")))?;
        Ok(Self { object, port, user, password })
    }

    #[cfg(target_os = "linux")]
    async fn through(self, machine: &Machine) -> Outcome<Self> { Ok(Self { port: machine.forward(self.port).await?, ..self }) }
}

#[derive(Debug, Clone)]
pub(crate) struct Bucket(Login);

impl Bucket {
    pub(crate) fn recorded(state: &Snapshot, app: &str) -> io::Result<Self> { Login::issued(state, &format!("{app}-files")).map(Self) }

    pub(crate) async fn administrator(docker: &ProjectClient, state: &Snapshot, neighbor: &str, app: &str) -> Outcome<Self> {
        let beside = format!("{neighbor}-files");
        let found = state.services.instances.iter().find(|(_, server)| server.shares.contains_key(&beside));
        let found = found.and_then(|(name, server)| Some((docker.project.container_name(name), *server.members.values().find_map(|member| member.ports.first_key_value())?.1)));
        let (container, port) = found.ok_or_else(|| format!("no recorded server has the files of {neighbor}"))?;
        let password = docker.read_file(&container, "/etc/root-password", Limits { .. }).await?.ok_or_else(|| format!("{container} has no root login"))?;
        Ok(Self(Login { object: format!("{app}-files"), port, user: "Administrator".to_owned(), password: String::from_utf8(password)?.into() }))
    }

    pub(crate) fn beside(self, owner: &Self) -> Self { Self(Login { object: owner.0.object.clone(), ..self.0 }) }

    pub(crate) fn name(&self) -> &str { &self.0.object }

    pub(crate) fn storage(&self) -> ObjectStorage {
        let Login { port, user, password, .. } = &self.0;
        Endpoint::new(&format!("http://127.0.0.1:{port}"), REGION).open(AccessKey { id: user, secret: password.expose_secret(), session_token: None })
    }

    pub(crate) async fn put(&self, mark: &str) -> Result<(), String> {
        let body = ByteStream::from(mark.as_bytes().to_vec());
        let written = self.storage().s3().put_object().bucket(self.name()).key("kept").server_side_encryption(ServerSideEncryption::Aes256).body(body).send().await;
        written.map(drop).map_err(|refusal| refusal.code().map_or_else(|| DisplayErrorContext(&refusal).to_string(), str::to_owned))
    }

    pub(crate) async fn read(&self) -> Outcome<Answer> {
        match self.storage().s3().get_object().bucket(self.name()).key("kept").send().await {
            Ok(found) => Ok(Answer::Holds(String::from_utf8(found.body.collect().await?.to_vec())?)),
            Err(refusal) => match refusal.code() {
                Some("InvalidAccessKeyId") => Ok(Answer::Refused),
                Some("NoSuchKey") => Ok(Answer::Nothing),
                _ => Err(refusal.into()),
            },
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Tenant {
    database: Login,
    keys: Login,
    pub(crate) files: Bucket,
}

impl Tenant {
    pub(crate) fn resources(bucket: &Value) -> Value { json!({ "db": { "postgres": {} }, "cart": { "kv": {} }, "files": { "bucket": bucket } }) }

    pub(crate) fn recorded(state: &Snapshot, app: &str) -> io::Result<Self> {
        Ok(Self { database: Login::issued(state, &format!("{app}_db"))?, keys: Login::issued(state, &format!("{app}_cart"))?, files: Bucket::recorded(state, app)? })
    }

    pub(crate) fn borrowed(&self, state: &Snapshot) -> io::Result<Self> {
        let beside = |held: &Login, separator: char| Ok::<_, io::Error>(Login { object: held.object.clone(), ..Login::issued(state, &format!("{}{separator}shared", held.object))? });
        Ok(Self { database: beside(&self.database, '_')?, files: Bucket(beside(&self.files.0, '-')?), ..self.clone() })
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn administrator(docker: &ProjectClient, state: &Snapshot, neighbor: &str, app: &str) -> Outcome<Self> {
        let at = |suffix: &str| Login::administrator(state, &format!("{neighbor}{suffix}"), format!("{app}{suffix}"));
        Ok(Self { database: at("_db")?, keys: at("_cart")?, files: Bucket::administrator(docker, state, neighbor, app).await? })
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn through(self, machine: &Machine) -> Outcome<Self> {
        Ok(Self { database: self.database.through(machine).await?, keys: self.keys.through(machine).await?, files: Bucket(self.files.0.through(machine).await?) })
    }

    // --- [CONTENTS]

    pub(crate) async fn session(&self, pooler: Option<NonZero<u16>>) -> Result<PgConnection, sqlx::Error> {
        let Login { object, port, user, password } = &self.database;
        zirbana_postgres_tests::login(pooler.unwrap_or(*port), user, password, object).await
    }

    pub(crate) async fn write(&self, mark: &str) -> Outcome {
        const EMPTY: &str = "DO $$ BEGIN IF to_regclass('kept') IS NULL THEN CREATE TABLE kept (mark text PRIMARY KEY); END IF; END $$; DELETE FROM kept";
        let mut session = self.session(None).await?;
        sqlx::raw_sql(EMPTY).execute(&mut session).await?;
        sqlx::query("INSERT INTO kept (mark) VALUES ($1)").bind(mark).execute(&mut session).await?;

        self.set("kept", mark).await?;
        Ok(self.files.put(mark).await.map_err(|code| format!("{code} for a write to {}", self.files.name()))?)
    }

    pub(crate) async fn read(&self) -> Outcome<[Answer; 3]> {
        let row = async { sqlx::query_scalar::<_, String>("SELECT mark FROM kept").fetch_optional(&mut self.session(None).await?).await };
        let row = match row.await {
            Err(sqlx::Error::Database(refusal)) if refusal.code().as_deref() == Some("28P01") => Answer::Refused,
            Err(sqlx::Error::Database(refusal)) if refusal.code().as_deref() == Some("42P01") => Answer::Nothing,
            mark => mark?.into(),
        };
        let value = async { call::<Option<String>>(&login(self.keys.port, &self.keys.user, &self.keys.password).await?, &["GET", &self.key("kept")]).await };
        let value = match value.await {
            Err(refusal) if refusal.kind() == ErrorKind::AuthenticationFailed => Answer::Refused,
            mark => mark?.into(),
        };
        Ok([row, value, self.files.read().await?])
    }

    pub(crate) async fn set(&self, name: &str, value: &str) -> Outcome {
        let keys = login(self.keys.port, &self.keys.user, &self.keys.password).await?;
        call::<()>(&keys, &["SET", &self.key(name), value]).await?;
        let (flushed, _) = call::<(u64, u64)>(&keys, ("WAITAOF", 1, 0, u64::try_from(Duration::from_secs(10).as_millis())?)).await?;
        Ok((flushed == 1).ok_or_else(|| format!("{} acknowledged a write it had not flushed", self.keys.object))?)
    }

    fn key(&self, name: &str) -> String { format!("{}:{name}", self.keys.object) }
}

// --- [ARCHIVES]

pub(crate) struct Archives {
    pub(crate) storage: ObjectStorage,
    pub(crate) endpoint: String,
    pub(crate) writer: [(&'static str, &'static str); 2],
    pub(crate) deletion: [(&'static str, &'static str); 2],
    #[cfg(target_os = "linux")]
    pub(crate) joined: Option<zirbana_docker_tests::Endpoint>,
    bucket: String,
}

impl Archives {
    async fn open(endpoint: String, bucket: &str, lock: bool) -> Outcome<Self> {
        let [writer, deletion] = [("writer", "write-trial"), ("deletion", "remove-trial")].map(|(id, secret)| AccessKey { id, secret, session_token: None });
        let server = Server::connect(Engine::Seaweedfs, &Endpoint::new(&endpoint, REGION), ADMINISTRATOR, Duration::from_secs(30));
        server.storage().s3().create_bucket().bucket(bucket).object_lock_enabled_for_bucket(lock).send().await?;
        let resource = format!("arn:aws:s3:::{bucket}");
        let shared = ["s3:ListBucket", "s3:ListBucketVersions", "s3:GetObject", "s3:GetObjectVersion", "s3:GetObjectRetention", "s3:GetObjectLegalHold"];
        let prune = ["s3:PutObject", "s3:DeleteObject", "s3:DeleteObjectVersion", "s3:ListBucketMultipartUploads", "s3:ListMultipartUploadParts", "s3:AbortMultipartUpload"];
        let policy = |access: &[&str]| {
            let action = shared.iter().chain(access).map(|action| (*action).to_owned()).collect();
            Policy::from(vec![Statement { action, resource: vec![resource.clone(), format!("{resource}/*")], ..Statement::default() }])
        };
        let [writes, prunes] = [&["s3:PutObject"][..], &prune].map(policy);
        let granted = [(writer, &writes), (deletion, &prunes)].map(|(key, policy)| (key.id, Some(Grant { bucket, access: Access::Policy(policy), key, .. })));
        let desired = Desired { users: granted.into(), ..Desired::default() };
        server.converge(&desired, NonZero::<usize>::MIN).await?;
        Ok(Self {
            storage: server.storage().clone(),
            endpoint,
            writer: [("S3_ACCESS_KEY_ID", writer.id), ("S3_SECRET_ACCESS_KEY", writer.secret)],
            deletion: [("ARCHIVE_DELETE_S3_ACCESS_KEY_ID", deletion.id), ("ARCHIVE_DELETE_S3_SECRET_ACCESS_KEY", deletion.secret)],
            #[cfg(target_os = "linux")]
            joined: None,
            bucket: bucket.to_owned(),
        })
    }

    pub(crate) fn store(&self) -> S3Compatible { s3_compatible(&self.bucket, &self.endpoint, REGION) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STARTS]

pub(crate) async fn archive_store(bucket: &str, lock: bool) -> Outcome<Archives> {
    let endpoint = Service::seaweedfs(ADMINISTRATOR.id, ADMINISTRATOR.secret)?.url();
    Archives::open(endpoint, bucket, lock).await
}

#[cfg(target_os = "linux")]
pub(crate) async fn archive_store_on(network: &Network, bucket: &str) -> Outcome<Archives> {
    let service = Service::seaweedfs(ADMINISTRATOR.id, ADMINISTRATOR.secret)?;
    let joined = network.join(&service.container)?;
    let archives = Archives::open(format!("http://{}:{}", joined.address, service.port), bucket, false).await?;
    Ok(Archives { joined: Some(joined), ..archives })
}

// --- [KEYS]

pub(crate) async fn login(port: NonZero<u16>, user: &str, password: &SecretString) -> RedisResult<MultiplexedConnection> {
    let credentials = RedisConnectionInfo::default().set_username(user).set_password(password.expose_secret());
    let address = ("127.0.0.1", port.get()).into_connection_info()?.set_redis_settings(credentials);
    let timeout = Some(Ready::within().into());
    redis::Client::open(address)?.get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_connection_timeout(timeout).set_response_timeout(timeout)).await
}

pub(crate) async fn call<T: FromRedisValue>(session: &MultiplexedConnection, words: impl ToRedisArgs) -> RedisResult<T> { Cmd::new().arg(words).query_async(&mut session.clone()).await }
