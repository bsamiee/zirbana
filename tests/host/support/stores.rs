use core::error::Error;
use core::num::NonZero;
use core::time::Duration;

use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Cmd, FromRedisValue, IntoConnectionInfo, RedisConnectionInfo, RedisResult, ToRedisArgs};
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use zirbana::app::process::Ready;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_object_storage::tenants::{self, Tenancy, TenantChange, UserChange};
use zirbana_object_storage::{Endpoint, ObjectStorage};
use zirbana_placement::catalog::REGION;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBJECTS]

pub(crate) async fn archive_store(bucket: &str, lock: bool) -> Result<(ObjectStorage, String, [[(&'static str, &'static str); 2]; 2]), Box<dyn Error>> {
    let [administrator, writer, deletion] = [("admin", "admin-trial"), ("writer", "write-trial"), ("deletion", "remove-trial")].map(|(id, secret)| AccessKey { id, secret, session_token: None });
    let endpoint = zirbana_docker_tests::Service::seaweedfs(administrator.id, administrator.secret)?.url();
    let server = tenants::Server::connect(tenants::Engine::Seaweedfs, &Endpoint::compatible(&endpoint, REGION), administrator, Duration::from_secs(30));
    server.storage().s3().create_bucket().bucket(bucket).object_lock_enabled_for_bucket(lock).send().await?;
    let resource = format!("arn:aws:s3:::{bucket}");
    let shared = ["s3:ListBucket", "s3:ListBucketVersions", "s3:GetObject", "s3:GetObjectVersion", "s3:GetObjectRetention", "s3:GetObjectLegalHold"];
    let prune = ["s3:PutObject", "s3:DeleteObject", "s3:DeleteObjectVersion", "s3:ListBucketMultipartUploads", "s3:ListMultipartUploadParts", "s3:AbortMultipartUpload"];
    let changes = [(writer, &["s3:PutObject"][..]), (deletion, prune.as_slice())]
        .into_iter()
        .map(|(key, access)| {
            let policy = json!({ "Version": "2012-10-17", "Statement": [{
            "Effect": "Allow", "Action": shared.iter().chain(access).collect::<Vec<_>>(), "Resource": [resource, format!("{resource}/*")]
        }] });
            (Tenancy { user: key.id, bucket }, [UserChange::Create, UserChange::PutPolicy(policy), UserChange::CreateKey(key)].map(TenantChange::ChangeUser).into())
        })
        .collect();
    server.apply(&changes, NonZero::<usize>::MIN).await.into_values().try_for_each(|(_, error)| Err(error))?;
    let writing = [("S3_ACCESS_KEY_ID", writer.id), ("S3_SECRET_ACCESS_KEY", writer.secret)];
    let removing = [("ARCHIVE_DELETE_S3_ACCESS_KEY_ID", deletion.id), ("ARCHIVE_DELETE_S3_SECRET_ACCESS_KEY", deletion.secret)];
    Ok((server.storage().clone(), endpoint, [writing, removing]))
}

// --- [KEYS]

pub(crate) async fn login(port: NonZero<u16>, user: &str, password: &SecretString) -> RedisResult<MultiplexedConnection> {
    let credentials = RedisConnectionInfo::default().set_username(user).set_password(password.expose_secret());
    let address = ("127.0.0.1", port.get()).into_connection_info()?.set_redis_settings(credentials);
    let timeout = Some(Ready::within().into());
    redis::Client::open(address)?.get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_connection_timeout(timeout).set_response_timeout(timeout)).await
}

pub(crate) async fn call<T: FromRedisValue>(session: &MultiplexedConnection, words: impl ToRedisArgs) -> RedisResult<T> { Cmd::new().arg(words).query_async(&mut session.clone()).await }
