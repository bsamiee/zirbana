use core::error::Error;
use core::num::NonZero;
use std::borrow::Cow;
use std::io;

use aws_sdk_s3::error::{DisplayErrorContext, ProvideErrorMetadata};
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::ServerSideEncryption;
#[cfg(target_os = "linux")]
use itertools::Itertools;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Cmd, FromRedisValue, IntoConnectionInfo, RedisConnectionInfo, RedisResult, ToRedisArgs};
use secrecy::{ExposeSecret, SecretString};
use sqlx::error::DatabaseError;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use url::Url;
use zirbana::app::process::Lifecycle;
use zirbana_accounts::Provider;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts_tests::Outcome;
use zirbana_backup::Repository;
use zirbana_backup_tests::ArchiveStore;
use zirbana_declarations::{S3Compatible, s3_compatible};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::work::servers::ServedShare;
use zirbana_docker::ProjectClient;
use zirbana_object_storage::{ObjectStorage, REGION};
use zirbana_placement::connection::Credential;
use zirbana_postgres_tests::options;
use zirbana_resources::{KeyValue, RelationalDatabase};

use super::checkout::Workspace;
#[cfg(target_os = "linux")]
use super::containers::Containers;
#[cfg(target_os = "linux")]
use super::machines::Machine;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const WRITER: [(&str, &str); 2] = [("S3_ACCESS_KEY_ID", ArchiveStore::WRITER.id), ("S3_SECRET_ACCESS_KEY", ArchiveStore::WRITER.secret)];
pub(crate) const REMOVER: [(&str, &str); 2] = [("ARCHIVE_DELETE_S3_ACCESS_KEY_ID", ArchiveStore::REMOVER.id), ("ARCHIVE_DELETE_S3_SECRET_ACCESS_KEY", ArchiveStore::REMOVER.secret)];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Answer {
    Holds(String),
    Nothing,
    Refused,
    Denied,
}

impl Answer {
    fn told(code: Option<&str>, refusal: impl Into<Box<dyn Error>>) -> Outcome<Self> {
        match code {
            Some("28P01" | "WRONGPASS" | "InvalidAccessKeyId") => Ok(Self::Refused),
            Some("42P01" | "NoSuchKey") => Ok(Self::Nothing),
            Some("25006" | "42501" | "NOPERM" | "AccessDenied") => Ok(Self::Denied),
            _ => Err(refusal.into()),
        }
    }

    fn row(asked: Result<Option<String>, sqlx::Error>) -> Outcome<Self> {
        asked.map_or_else(|refusal| Self::told(refusal.as_database_error().and_then(DatabaseError::code).map(Cow::into_owned).as_deref(), refusal), |mark| Ok(mark.into()))
    }

    fn value(asked: RedisResult<Option<String>>) -> Outcome<Self> { asked.map_or_else(|refusal| Self::told(refusal.code().map(str::to_owned).as_deref(), refusal), |mark| Ok(mark.into())) }
}

impl From<Option<String>> for Answer {
    fn from(mark: Option<String>) -> Self { mark.map_or(Self::Nothing, Self::Holds) }
}

#[derive(Debug, Clone)]
pub(crate) struct Bucket(Login);

impl Bucket {
    pub(crate) fn leased(zirbana_resources::ObjectStorage { endpoint, bucket, access_key_id, secret_access_key, .. }: &zirbana_resources::ObjectStorage) -> Outcome<Self> {
        let port = endpoint.parse::<Url>()?.port().and_then(NonZero::new).ok_or_else(|| format!("{endpoint} has no port"))?;
        Ok(Self(Login { object: bucket.clone(), port, user: access_key_id.clone(), password: secret_access_key.to_string().into() }))
    }

    pub(crate) fn recorded(state: &Snapshot, app: &str) -> Outcome<Self> { Login::issued(state, &format!("{app}-files")).map(Self) }

    pub(crate) async fn administrator(docker: &ProjectClient, state: &Snapshot, neighbor: &str, app: &str) -> Outcome<Self> {
        let ServedShare { server, endpoint, .. } = served(state, &format!("{neighbor}-files"))?;
        let container = docker.project.container_name(server);
        let password = docker.read_file(&container, "/etc/root-password").await?.ok_or_else(|| format!("{container} has no root login"))?;
        Ok(Self(Login { object: format!("{app}-files"), port: endpoint.port, user: "Administrator".to_owned(), password: String::from_utf8(password)?.into() }))
    }

    pub(crate) fn asked_by(&self, other: &Self) -> Self { Self(self.0.asked_by(&other.0)) }
    pub(crate) fn name(&self) -> &str { &self.0.object }

    pub(crate) fn storage(&self) -> ObjectStorage {
        let Login { port, user, password, .. } = &self.0;
        ObjectStorage::open(Provider::Seaweedfs, &AccessKey { id: user, secret: password.expose_secret(), session_token: None }.config(&format!("http://127.0.0.1:{port}"), REGION).build())
    }

    pub(crate) async fn put(&self, mark: &str) -> Result<(), String> {
        let body = ByteStream::from(mark.as_bytes().to_vec());
        let written = self.storage().s3().put_object().bucket(self.name()).key("kept").server_side_encryption(ServerSideEncryption::Aes256).body(body).send().await;
        written.map(drop).map_err(|refusal| refusal.code().map_or_else(|| DisplayErrorContext(&refusal).to_string(), str::to_owned))
    }

    pub(crate) async fn read(&self) -> Outcome<Answer> {
        match self.storage().s3().get_object().bucket(self.name()).key("kept").send().await {
            Ok(found) => Ok(Answer::Holds(String::from_utf8(found.body.collect().await?.to_vec())?)),
            Err(refusal) => Answer::told(refusal.code().map(str::to_owned).as_deref(), refusal),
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
    pub(crate) fn recorded(state: &Snapshot, app: &str) -> Outcome<Self> {
        Ok(Self { database: Login::issued(state, &format!("{app}_db"))?, keys: Login::issued(state, &format!("{app}_cart"))?, files: Bucket::recorded(state, app)? })
    }

    pub(crate) fn leased(database: &RelationalDatabase, keys: &KeyValue, files: &zirbana_resources::ObjectStorage) -> Outcome<Self> {
        let by = |object: &str, port, user: &str, password: &str| Login { object: object.to_owned(), port, user: user.to_owned(), password: password.into() };
        let (database, keys) = (by(&database.database, database.port, &database.user, &database.password), by(keys.prefix.trim_end_matches(':'), keys.port, &keys.user, &keys.password));
        Ok(Self { database, keys, files: Bucket::leased(files)? })
    }

    pub(crate) fn asked_by(&self, other: &Self) -> Self { Self { database: self.database.asked_by(&other.database), keys: self.keys.asked_by(&other.keys), files: self.files.asked_by(&other.files) } }

    pub(crate) fn borrowed(&self, state: &Snapshot) -> Outcome<Self> {
        let shared = |held: &Login, separator: char| Outcome::Ok(held.asked_by(&Login::issued(state, &format!("{}{separator}shared", held.object))?));
        Ok(Self { database: shared(&self.database, '_')?, files: Bucket(shared(&self.files.0, '-')?), ..self.clone() })
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn lent_to(&self, programs: &Containers, app: &str) -> Outcome<Self> {
        const GIVEN: &str = "printenv ZIRBANA_DB_USER ZIRBANA_DB_PASSWORD ZIRBANA_CART_USER ZIRBANA_CART_PASSWORD ZIRBANA_FILES_ACCESS_KEY_ID ZIRBANA_FILES_SECRET_ACCESS_KEY";
        let given = programs.inside(app, GIVEN).await?;
        let [reader, row_password, client, key_password, id, secret] = given.lines().collect_array().ok_or_else(|| format!("{app} lacks a login: {given}"))?;
        let by = |held: &Login, user: &str, password: &str| Login { user: user.to_owned(), password: password.into(), ..held.clone() };
        Ok(Self { database: by(&self.database, reader, row_password), keys: by(&self.keys, client, key_password), files: Bucket(by(&self.files.0, id, secret)) })
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn administrator(docker: &ProjectClient, state: &Snapshot, neighbor: &str, app: &str) -> Outcome<Self> {
        let at = |suffix: &str| Login::administrator(state, &format!("{neighbor}{suffix}"), &format!("{app}{suffix}"));
        Ok(Self { database: at("_db")?, keys: at("_cart")?, files: Bucket::administrator(docker, state, neighbor, app).await? })
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn through(self, machine: &Machine) -> Outcome<Self> {
        Ok(Self { database: self.database.through(machine).await?, keys: self.keys.through(machine).await?, files: Bucket(self.files.0.through(machine).await?) })
    }

    pub(crate) async fn session(&self, pooler: Option<NonZero<u16>>) -> Result<PgConnection, sqlx::Error> {
        Login { port: pooler.unwrap_or(self.database.port), ..self.database.clone() }.database().await
    }

    pub(crate) async fn write(&self, mark: &str) -> Outcome {
        let written = self.attempt(mark).await?;
        (written == holding([mark; 3])).ok_or_else(|| format!("{written:?} answers a write of {mark}").into())
    }

    pub(crate) async fn attempt(&self, mark: &str) -> Outcome<[Answer; 3]> {
        const EMPTY: &str = "DO $$ BEGIN IF to_regclass('kept') IS NULL THEN CREATE TABLE kept (mark text PRIMARY KEY); END IF; END $$; DELETE FROM kept";
        let inserting = async {
            let mut session = self.session(None).await?;
            sqlx::raw_sql(EMPTY).execute(&mut session).await?;
            sqlx::query("INSERT INTO kept (mark) VALUES ($1)").bind(mark).execute(&mut session).await
        };
        let row = Answer::row(inserting.await.map(|_| Some(mark.to_owned())))?;
        let value = Answer::value(self.set("kept", mark).await.map(|()| Some(mark.to_owned())))?;
        let file = self.files.put(mark).await.map_or_else(|code| Answer::told(Some(&code), code.clone()), |()| Ok(Answer::Holds(mark.to_owned())))?;
        Ok([row, value, file])
    }

    pub(crate) async fn read(&self) -> Outcome<[Answer; 3]> {
        let row = async { sqlx::query_scalar::<_, String>("SELECT mark FROM kept").fetch_optional(&mut self.session(None).await?).await };
        let value = async { call::<Option<String>>(&self.keys.keys().await?, &["GET", &self.key("kept")]).await };
        Ok([Answer::row(row.await)?, Answer::value(value.await)?, self.files.read().await?])
    }

    pub(crate) async fn set(&self, name: &str, value: &str) -> RedisResult<()> {
        const PATIENCE: usize = 10_000;
        let keys = self.keys.keys().await?;
        call::<()>(&keys, &["SET", &self.key(name), value]).await?;
        let (flushed, _) = call::<(u64, u64)>(&keys, ("WAITAOF", 1, 0, PATIENCE)).await?;
        (flushed == 1).ok_or_else(|| io::Error::other(format!("{} acknowledged a write it had not flushed", self.keys.object)).into())
    }

    fn key(&self, name: &str) -> String { format!("{}:{name}", self.keys.object) }
}

#[derive(Debug, Clone)]
pub(crate) struct Login {
    pub(crate) object: String,
    pub(crate) port: NonZero<u16>,
    pub(crate) user: String,
    pub(crate) password: SecretString,
}

impl Login {
    pub(crate) fn issued(state: &Snapshot, share: &str) -> Outcome<Self> {
        let ServedShare { endpoint, login, .. } = served(state, share)?;
        Ok(Self::new(share, endpoint.port, login))
    }

    pub(crate) fn administrator(state: &Snapshot, beside: &str, object: &str) -> Outcome<Self> {
        let ServedShare { endpoint, administrator, .. } = served(state, beside)?;
        Ok(Self::new(object, endpoint.port, administrator.ok_or_else(|| format!("the server of {beside} has no administrator"))?))
    }

    fn new(object: &str, port: NonZero<u16>, credential: Credential<'_>) -> Self {
        let (user, password) = match credential {
            Credential::Login(login) => (login.user, login.password),
            Credential::Key { id, secret } => (id.expose_secret(), secret),
        };
        Self { object: object.to_owned(), port, user: user.to_owned(), password: password.clone() }
    }

    pub(crate) fn asked_by(&self, Self { user, password, .. }: &Self) -> Self { Self { user: user.clone(), password: password.clone(), ..self.clone() } }

    #[cfg(target_os = "linux")]
    pub(crate) async fn through(self, machine: &Machine) -> Outcome<Self> { Ok(Self { port: machine.forward(self.port).await?, ..self }) }

    pub(crate) fn options(&self) -> PgConnectOptions { options(self.port, &self.user, &self.password, &self.object) }
    pub(crate) async fn database(&self) -> Result<PgConnection, sqlx::Error> { PgConnection::connect_with(&self.options()).await }

    pub(crate) async fn keys(&self) -> RedisResult<MultiplexedConnection> {
        let credentials = RedisConnectionInfo::default().set_username(&self.user).set_password(self.password.expose_secret());
        let address = ("127.0.0.1", self.port.get()).into_connection_info()?.set_redis_settings(credentials);
        let timeout = Some(Lifecycle::START_TIMEOUT.into());
        redis::Client::open(address)?.get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_connection_timeout(timeout).set_response_timeout(timeout)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Workspace {
    pub(crate) fn repository(&self, store: &ArchiveStore, folder: &str) -> Repository { store.repository(&format!("{}/production/{folder}/", self.backend)) }
}

pub(crate) fn bucket_of(store: &ArchiveStore) -> S3Compatible { s3_compatible(ArchiveStore::BUCKET, store.endpoint(), REGION) }

pub(crate) fn holding(marks: [&str; 3]) -> [Answer; 3] { marks.map(|mark| Answer::Holds(mark.to_owned())) }

pub(crate) async fn call<T: FromRedisValue>(session: &MultiplexedConnection, words: impl ToRedisArgs) -> RedisResult<T> { Cmd::new().arg(words).query_async(&mut session.clone()).await }

fn served<'state>(state: &'state Snapshot, share: &str) -> Outcome<ServedShare<'state>> { Ok(state.served_share(share).ok_or_else(|| format!("no server is recorded for {share}"))?) }
