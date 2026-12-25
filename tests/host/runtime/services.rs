use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use bollard::models::ExecConfig;
use jiff::Timestamp;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, ConnectionAddr, ErrorKind, FromRedisValue, IntoConnectionInfo, RedisConnectionInfo, RedisError};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};
use zirbana::app::process::Ready;
use zirbana::hosting::{ResourceKind, SelfHostedService, ServiceKind};
use zirbana_deployment::continuity::{self, Rehearsal};
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::Target;
use zirbana_deployment::record::Instance;
use zirbana_docker::DockerError;
use zirbana_placement::catalog::{Generated, REGION, ServiceEngine};
use zirbana_valkey::ValkeyError;

use super::cause;
use crate::support::services::{LocalServices, credential, decoded, deployment_failure, recorded_port, secret, shared};

const REDIS: NonZero<u16> = NonZero::new(6379).unwrap();

const S3: NonZero<u16> = NonZero::new(8333).unwrap();

async fn restarted(case: &LocalServices, category: ServiceKind, engine: ServiceEngine, port: NonZero<u16>, password: &SecretString) -> Result<(), Box<dyn Error>> {
    case.docker.api().restart_container(&case.container(category), None).await?;
    timeout(Ready::within().into(), async {
        while login(port, "default", password).await.is_err() {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .map_err(|_| format!("{engine} did not answer after its restart"))?;
    Ok(())
}

async fn command(case: &LocalServices, category: ServiceKind, words: &[&str], env: Option<Vec<String>>) -> Result<Vec<u8>, DockerError> {
    case.docker.output(&case.container(category), ExecConfig { cmd: Some(words.iter().copied().map(str::to_owned).collect()), env, ..ExecConfig::default() }).await
}

fn client(port: NonZero<u16>, user: &str, password: &SecretString) -> Result<redis::Client, RedisError> {
    let info = ConnectionAddr::Tcp("127.0.0.1".to_owned(), port.get()).into_connection_info()?;
    redis::Client::open(info.set_redis_settings(RedisConnectionInfo::default().set_username(user).set_password(password.expose_secret())))
}

async fn login(port: NonZero<u16>, user: &str, password: &SecretString) -> Result<MultiplexedConnection, RedisError> {
    let timeout = Some(Ready::within().into());
    client(port, user, password)?.get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_connection_timeout(timeout).set_response_timeout(timeout)).await
}

async fn logged(port: NonZero<u16>, user: &str, password: &SecretString) -> Result<bool, RedisError> {
    match login(port, user, password).await {
        Ok(_) => Ok(true),
        Err(refused) if refused.kind() == ErrorKind::AuthenticationFailed => Ok(false),
        Err(failed) => Err(failed),
    }
}

async fn cache(engine: ServiceEngine, apps: &[&str], case: &LocalServices) -> Result<(), Box<dyn Error>> {
    let selection = (engine == ServiceEngine::Redis).then_some(SelfHostedService::Redis);
    case.apply(apps.iter().map(|app| ((*app).to_owned(), json!({ "cache": { "cache": {} } }))).collect(), shared(ResourceKind::Cache, selection.as_slice())).await
}

async fn call<T: FromRedisValue>(connection: &MultiplexedConnection, words: &[&str]) -> Result<T, RedisError> {
    let mut command = redis::Cmd::new();
    command.arg(words).query_async(&mut connection.clone()).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::valkey(ServiceEngine::Valkey, &[])]
#[case::redis(ServiceEngine::Redis, &[&["TS.QUERYINDEX", "room=study"][..], &["TS.MGET", "FILTER", "room=study"], &["TS.MRANGE", "-", "+", "FILTER", "room=study"]])]
#[tokio::test]
async fn an_app_reaches_its_own_keys_and_channels_of_a_shared_cache_alone(#[case] engine: ServiceEngine, #[case] global: &[&[&str]]) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-cache").await?;
    cache(engine, &["portfolio", "shop"], &case).await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Cache)).await?;
    let [owner, peer] = ["portfolio_cache", "shop_cache"];
    let port = recorded_port(&held, REDIS)?;
    let (user, other) = (login(port, owner, credential(&held, owner, Generated::Password)?).await?, login(port, peer, credential(&held, peer, Generated::Password)?).await?);
    assert_eq!(call::<String>(&other, &["SET", "shop_cache:a", "peer"]).await?, "OK");
    assert_eq!(call::<String>(&user, &["SET", "portfolio_cache:a", "own"]).await?, "OK");
    let mut listener = client(port, owner, credential(&held, owner, Generated::Password)?)?.get_async_pubsub().await?;
    listener.subscribe("portfolio_cache:events").await?;
    assert_eq!(call::<u64>(&user, &["PUBLISH", "portfolio_cache:events", "notice"]).await?, 1);
    assert_matches!(listener.subscribe("shop_cache:events").await, Err(refused) if refused.code() == Some("NOPERM"));

    let denied: [&[&str]; 8] = [
        &["GET", "shop_cache:a"],
        &["SET", "shop_cache:a", "changed"],
        &["PUBLISH", "shop_cache:events", "notice"],
        &["EVAL", "return redis.call('GET', 'shop_cache:a')", "0"],
        &["RANDOMKEY"],
        &["KEYS", "*"],
        &["CONFIG", "GET", "appendonly"],
        &["FLUSHALL"],
    ];
    for words in denied.into_iter().chain(global.iter().copied()) {
        let refused = call::<redis::Value>(&user, words).await;
        assert!(matches!(&refused, Err(error) if error.to_string().contains("NOPERM") || error.to_string().contains("permission")), "{words:?} answered {refused:?}");
    }
    assert_eq!(call::<String>(&other, &["GET", "shop_cache:a"]).await?, "peer");
    Ok(())
}

#[rstest]
#[case::valkey(ServiceEngine::Valkey)]
#[case::redis(ServiceEngine::Redis)]
#[tokio::test]
async fn logins_of_a_shared_cache_are_repaired_withdrawn_and_kept_through_a_failed_save_and_a_restart(#[case] engine: ServiceEngine) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-cache").await?;
    let [owner, peer] = ["portfolio_cache", "shop_cache"];
    cache(engine, &["portfolio", "shop"], &case).await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Cache)).await?;
    let (port, admin) = (recorded_port(&held, REDIS)?, secret(&held, Generated::Password)?);
    let [password, peer_password] = [credential(&held, owner, Generated::Password)?, credential(&held, peer, Generated::Password)?];
    let logins = async || Ok::<_, RedisError>([logged(port, owner, password).await?, logged(port, peer, peer_password).await?]);

    let administrator = login(port, "default", admin).await?;
    assert_eq!(call::<String>(&administrator, &["ACL", "SETUSER", owner, "resetpass", ">by-hand"]).await?, "OK");
    assert_eq!((logins().await?, logged(port, owner, &"by-hand".to_owned().into()).await?), ([false, true], true), "a password changed by hand");
    cache(engine, &["portfolio", "shop"], &case).await?;
    assert_eq!((logins().await?, logged(port, owner, &"by-hand".to_owned().into()).await?), ([true, true], false), "the recorded password is the only one again");

    assert_eq!(call::<String>(&administrator, &["SET", "portfolio_cache:a", "kept"]).await?, "OK");
    cache(engine, &["shop"], &case).await?;
    assert_eq!(logins().await?, [false, true], "an app that is gone cannot log in");
    cache(engine, &["portfolio", "shop"], &case).await?;
    assert_eq!(call::<String>(&login(port, owner, password).await?, &["GET", "portfolio_cache:a"]).await?, "kept", "an app that returns finds its keys");

    command(&case, ServiceKind::Resource(ResourceKind::Cache), &["chmod", "a-w", "/data"], None).await?;
    let unsaved = deployment_failure(cache(engine, &["portfolio"], &case).await);
    command(&case, ServiceKind::Resource(ResourceKind::Cache), &["chmod", "u+w", "/data"], None).await?;
    assert_matches!(unsaved.as_ref().and_then(cause), Some(ValkeyError::Command { command: "ACL SAVE", .. }), "the unsaved withdrawal is reported");
    cache(engine, &["portfolio"], &case).await?;
    restarted(&case, ServiceKind::Resource(ResourceKind::Cache), engine, port, admin).await?;
    assert_eq!(logins().await?, [true, false], "a repeated apply saved the withdrawal, which the restart keeps");
    Ok(())
}

#[rstest]
#[case::valkey(ServiceEngine::Valkey, None)]
#[case::redis(ServiceEngine::Redis, Some(SelfHostedService::Redis))]
#[tokio::test]
async fn a_durable_store_keeps_acknowledged_writes_through_a_restart_and_a_new_container(#[case] engine: ServiceEngine, #[case] selection: Option<SelfHostedService>) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-key-value").await?;
    let user = "portfolio_sessions";
    let key = format!("{user}:lock");
    let document = case.document(&json!({"portfolio": {"sessions": { "kv": {} }}}), &shared(ResourceKind::Kv, selection.as_slice()));
    let apply = async || case.apply_document(&document).await;
    apply().await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Kv)).await?;
    let port = recorded_port(&held, REDIS)?;
    let password = credential(&held, user, Generated::Password)?;
    let admin = secret(&held, Generated::Password)?;
    let container = case.container(ServiceKind::Resource(ResourceKind::Kv));
    let inspect = async || {
        let observed = case.docker.api().inspect_container(&container, None).await?;
        let volume = observed.mounts.into_iter().flatten().find(|mount| mount.destination.as_deref() == Some("/data")).and_then(|mount| mount.name).ok_or("Docker shows no volume at /data")?;
        Ok::<_, Box<dyn Error>>((observed.id.ok_or("Docker omitted the instance ID")?, volume))
    };
    let previous = inspect().await?;
    let mut writer = login(port, user, password).await?;
    let wait = u64::try_from((Duration::from(Ready::within()) / 2).as_millis())?;
    let acknowledge = async |connection: &mut MultiplexedConnection, value: &str| {
        assert_eq!(redis::cmd("SET").arg((&key, value)).query_async::<String>(connection).await?, "OK");
        assert_eq!(redis::cmd("WAITAOF").arg((1, 0, wait)).query_async::<(u64, u64)>(connection).await?, (1, 0), "{engine} acknowledges {value} on its local append-only file");
        Ok::<_, RedisError>(())
    };
    acknowledge(&mut writer, "held").await?;
    drop(writer);
    restarted(&case, ServiceKind::Resource(ResourceKind::Kv), engine, port, admin).await?;
    assert_eq!(inspect().await?, previous);
    let mut after = login(port, user, password).await?;
    assert_eq!(redis::cmd("GET").arg(&key).query_async::<String>(&mut after).await?, "held");
    acknowledge(&mut after, "renewed").await?;
    drop(after);
    case.docker.remove(&container).await?;
    apply().await?;
    let again = case.stored(ServiceKind::Resource(ResourceKind::Kv)).await?;
    let replacement = inspect().await?;
    assert_ne!(replacement.0, previous.0);
    assert_eq!((recorded_port(&again, REDIS)?, replacement.1), (port, previous.1), "recreating the instance retains its port and data volume");
    let mut restored = login(port, user, password).await?;
    assert_eq!(redis::cmd("GET").arg(&key).query_async::<String>(&mut restored).await?, "renewed", "a replacement recovers the subsequent acknowledged write from the same volume");
    let recovery = Box::pin(continuity::recover(&Run::new("restore", Timestamp::now()), &decoded(&document)?, &Target::Local, &case.host, &"app:portfolio/kv:sessions".parse()?)).await?;
    assert_matches!(recovery.rehearsal, Rehearsal::Valkey { keys: 1, .. }, "a copy of the live store loads elsewhere");
    Ok(())
}

#[tokio::test]
async fn a_local_server_whose_volume_was_deleted_starts_empty_on_its_port() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-lost-volume").await?;
    let apply = async || case.apply(json!({"portfolio": {"sessions": { "kv": {} }}}), shared(ResourceKind::Kv, &[])).await;
    apply().await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Kv)).await?;
    let (port, admin, unit) = (recorded_port(&held, REDIS)?, secret(&held, Generated::Password)?, case.container(ServiceKind::Resource(ResourceKind::Kv)));
    assert_eq!(call::<String>(&login(port, "default", admin).await?, &["SET", "kept", "value"]).await?, "OK");
    let made = async || Ok::<_, Box<dyn Error>>(case.state().await?.volumes.0.into_values().find(|kept| kept.volume == unit).and_then(|kept| kept.created));
    let first = made().await?;
    case.docker.remove(&unit).await?;
    case.docker.remove_volume(&unit).await?;
    apply().await?;
    let again = case.stored(ServiceKind::Resource(ResourceKind::Kv)).await?;
    assert_matches!((first, made().await?), (Some(lost), Some(next)) if lost != next, "the record names the volume made after the lost one");
    assert_eq!(recorded_port(&again, REDIS)?, port);
    assert_eq!(call::<Option<String>>(&login(port, "default", secret(&again, Generated::Password)?).await?, &["GET", "kept"]).await?, None);
    Ok(())
}

struct Buckets {
    share: aws_sdk_s3::Client,
    identities: aws_sdk_iam::Client,
}

impl Buckets {
    const OWNER: &str = "portfolio-files";
    const PEER: &str = "shop-files";

    fn open(held: &Instance, share: Option<&str>) -> Result<Self, Box<dyn Error>> {
        let word = |word| share.map_or_else(|| secret(held, word), |share| credential(held, share, word));
        let credentials = Credentials::new(word(Generated::AccessKeyId)?.expose_secret(), word(Generated::SecretAccessKey)?.expose_secret(), None, None, env!("CARGO_PKG_NAME"));
        let shared = SdkConfig::builder()
            .http_client(aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https())
            .region(Region::from_static(REGION))
            .endpoint_url(format!("http://127.0.0.1:{}", recorded_port(held, S3)?))
            .credentials_provider(SharedCredentialsProvider::new(credentials))
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .retry_config(RetryConfig::disabled())
            .timeout_config(aws_sdk_s3::config::timeout::TimeoutConfig::builder().operation_timeout(Duration::from_secs(15)).build())
            .build();
        Ok(Self { share: aws_sdk_s3::Client::from_conf(aws_sdk_s3::config::Builder::from(&shared).force_path_style(true).build()), identities: aws_sdk_iam::Client::new(&shared) })
    }

    async fn write(&self, bucket: &str, contents: &'static str) -> Result<(), Refused> {
        refused(self.share.put_object().bucket(bucket).key("page").body(ByteStream::from_static(contents.as_bytes())).send().await).map(drop)
    }

    async fn read(&self, bucket: &str) -> Result<String, Refused> {
        let found = refused(self.share.get_object().bucket(bucket).key("page").send().await)?;
        Ok(String::from_utf8_lossy(&found.body.collect().await.map_err(|error| (0, error.to_string()))?.into_bytes()).into_owned())
    }

    async fn keys(&self, user: &str) -> Result<Vec<(Option<String>, Option<StatusType>)>, Refused> {
        let listing = refused(self.identities.list_access_keys().user_name(user).send().await)?;
        Ok(listing.access_key_metadata().iter().map(|key| (key.access_key_id().map(str::to_owned), key.status().cloned())).collect())
    }

    async fn expirations(&self) -> Result<BTreeSet<(String, Option<i32>)>, Refused> {
        let held = refused(self.share.get_bucket_lifecycle_configuration().bucket(Self::OWNER).send().await)?;
        let rule = |rule: &LifecycleRule| (rule.filter().and_then(LifecycleRuleFilter::prefix).unwrap_or_default().to_owned(), rule.expiration().and_then(LifecycleExpiration::days));
        Ok(held.rules().iter().map(rule).collect())
    }
}

type Refused = (u16, String);

fn refused<O, E: ProvideErrorMetadata + core::fmt::Debug>(reply: Result<O, SdkError<E, HttpResponse>>) -> Result<O, Refused> {
    reply.map_err(|error| match &error {
        SdkError::ServiceError(context) => (context.raw().status().as_u16(), context.err().code().unwrap_or_default().to_owned()),
        other => (0, format!("{other:?}")),
    })
}

async fn buckets(case: &LocalServices, portfolio: Option<Value>) -> Result<(), Box<dyn Error>> {
    let apps = [("shop", Some(json!({ "lock": true }))), ("portfolio", portfolio)];
    let stated = apps.into_iter().filter_map(|(app, bucket)| Some((app.to_owned(), json!({ "files": { "bucket": bucket? } }))));
    case.apply(stated.collect(), shared(ResourceKind::Bucket, &[])).await
}

#[tokio::test]
async fn an_app_reaches_the_objects_of_its_own_bucket_alone_and_overwrites_them_unless_it_is_locked() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-bucket").await?;
    buckets(&case, Some(json!({ "lock": true }))).await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Bucket)).await?;
    let (own, peer) = (Buckets::open(&held, Some(Buckets::OWNER))?, Buckets::open(&held, Some(Buckets::PEER))?);
    let unsigned = reqwest::Client::new().get(format!("http://127.0.0.1:{}/{}/page", recorded_port(&held, S3)?, Buckets::OWNER));
    (own.write(Buckets::OWNER, "first").await.and(peer.write(Buckets::PEER, "peer").await)).map_err(|refused| format!("{refused:?}"))?;
    let forbidden = Err((403, "AccessDenied".to_owned()));
    assert_eq!(unsigned.send().await?.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!((own.read(Buckets::PEER).await.map(drop), own.write(Buckets::PEER, "foreign").await), (forbidden.clone(), forbidden.clone()));
    assert_eq!(refused(own.share.delete_bucket().bucket(Buckets::OWNER).send().await).map(drop), forbidden, "access to objects deletes no bucket");
    assert_matches!(refused(own.identities.create_user().user_name("intruder").send().await), Err((403, _)));

    let locked = Err((412, "PreconditionFailed".to_owned()));
    assert_eq!(own.write(Buckets::OWNER, "second").await, locked);
    buckets(&case, Some(json!({}))).await?;
    assert_eq!((own.write(Buckets::OWNER, "third").await, own.read(Buckets::OWNER).await), (Ok(()), Ok("third".to_owned())));
    assert_eq!((peer.write(Buckets::PEER, "second").await, peer.read(Buckets::PEER).await), (locked.clone(), Ok("peer".to_owned())), "the lock of a neighbor stays");
    buckets(&case, Some(json!({ "lock": true }))).await?;
    assert_eq!(own.write(Buckets::OWNER, "fourth").await, locked);
    Ok(())
}

#[tokio::test]
async fn an_app_that_leaves_and_returns_finds_its_bucket_its_key_and_the_rules_others_set() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-bucket").await?;
    buckets(&case, Some(json!({ "expire": "11d" }))).await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Bucket)).await?;
    let (own, admin) = (Buckets::open(&held, Some(Buckets::OWNER))?, Buckets::open(&held, None)?);
    let shown = |refused: Refused| format!("{refused:?}");
    own.write(Buckets::OWNER, "kept").await.map_err(shown)?;
    let key = admin.keys(Buckets::OWNER).await.map_err(shown)?;
    assert_matches!(key.as_slice(), [(Some(_), Some(StatusType::Active))]);
    let declared = refused(admin.share.get_bucket_lifecycle_configuration().bucket(Buckets::OWNER).send().await).map_err(shown)?;
    let archive = LifecycleRule::builder()
        .id("by-hand")
        .status(ExpirationStatus::Enabled)
        .filter(LifecycleRuleFilter::builder().prefix("archive/").build())
        .expiration(LifecycleExpiration::builder().days(91).build())
        .build()?;
    let rules = BucketLifecycleConfiguration::builder().set_rules(Some(declared.rules().iter().cloned().chain([archive]).collect())).build()?;
    refused(admin.share.put_bucket_lifecycle_configuration().bucket(Buckets::OWNER).lifecycle_configuration(rules).send().await).map_err(shown)?;

    buckets(&case, None).await?;
    assert_eq!((admin.keys(Buckets::OWNER).await, own.read(Buckets::OWNER).await), (Ok(Vec::new()), Err((403, "InvalidAccessKeyId".to_owned()))));
    assert_eq!(admin.read(Buckets::OWNER).await, Ok("kept".to_owned()), "its objects stay");
    assert_eq!(admin.expirations().await, Ok(BTreeSet::from([("archive/".to_owned(), Some(91))])), "its own rule leaves and the other stays");

    buckets(&case, Some(json!({ "expire": "12d" }))).await?;
    assert_eq!((admin.keys(Buckets::OWNER).await, own.read(Buckets::OWNER).await), (Ok(key), Ok("kept".to_owned())));
    assert_eq!(admin.expirations().await, Ok(BTreeSet::from([(String::new(), Some(12)), ("archive/".to_owned(), Some(91))])));
    Ok(())
}
