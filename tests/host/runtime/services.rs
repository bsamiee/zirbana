use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::{io, slice};

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, ObjectLockRetentionMode};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use bollard::models::ExecConfig;
use futures::{StreamExt, stream};
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, ConnectionAddr, ErrorKind, IntoConnectionInfo, RedisConnectionInfo, RedisError};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};
use zirbana::app::process::Ready;
use zirbana::errors::Subject;
use zirbana::hosting::{ResourceKind, SelfHostedService, ServiceKind};
use zirbana::reference::Kind;
use zirbana_deployment::DeploymentError;
use zirbana_docker::DockerError;
use zirbana_placement::catalog::{Generated, REGION, ServiceEngine};
use zirbana_valkey::ValkeyError;

use crate::support::services::{LocalServices, credential, deployment_failure, recorded_port, secret, shared};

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

#[rstest]
#[case::redis(ServiceEngine::Redis, Some(SelfHostedService::Redis))]
#[case::valkey(ServiceEngine::Valkey, None)]
#[tokio::test]
async fn cache_grants_survive_a_failed_sibling_and_acl_save_retry(#[case] engine: ServiceEngine, #[case] selection: Option<SelfHostedService>) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-cache").await?;
    let [owner, peer] = ["portfolio_cache", "shop_cache"];
    let grant = async |apps: &[&str]| case.apply(apps.iter().map(|app| ((*app).to_owned(), json!({"cache": { "cache": {} }}))).collect(), shared(ResourceKind::Cache, selection.as_slice())).await;
    let both = ["portfolio", "shop"];
    grant(&both).await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Cache)).await?;
    let port = recorded_port(&held, REDIS)?;
    let password = credential(&held, owner, Generated::Password)?;
    let peer_password = credential(&held, peer, Generated::Password)?;
    let admin = secret(&held, Generated::Password)?;

    let own_key = format!("{owner}:a");
    let peer_key = format!("{peer}:a");
    let mut user = login(port, owner, password).await?;
    let mut other = login(port, peer, peer_password).await?;
    let make = |key: &str, value: &str| {
        let mut command = redis::cmd("SET");
        command.arg(key).arg(value);
        command
    };
    assert_eq!(make(&own_key, "kept").query_async::<String>(&mut user).await?, "OK");
    assert_eq!(make(&peer_key, "peer").query_async::<String>(&mut other).await?, "OK");
    let channel = format!("{owner}:events");
    let peer_channel = format!("{peer}:events");
    let subscribing = async {
        let mut listener = client(port, owner, password)?.get_async_pubsub().await?;
        listener.subscribe(&channel).await?;
        let rejected = listener.subscribe(&peer_channel).await;
        assert_matches!(rejected, Err(error) if error.code() == Some("NOPERM"), "{engine} refused the peer's subscription");
        let delivered = redis::cmd("PUBLISH").arg((&channel, "owner notice")).query_async::<u64>(&mut user).await?;
        assert_eq!(delivered, 1);
        let message = listener.on_message().next().await.ok_or_else(|| io::Error::other("the owner subscription closed without delivering its notice"))?;
        assert_eq!((message.get_channel_name(), message.get_payload_bytes()), (channel.as_str(), &b"owner notice"[..]));
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(Ready::within().into(), subscribing).await??;
    let replication = redis::cmd("INFO").arg("replication").query_async::<String>(&mut user).await?;
    assert!(replication.lines().any(|line| line == "role:master"), "the share may read replication information");
    let denied: [(&str, &[&str]); 6] =
        [("GET", &[&peer_key]), ("SET", &[&peer_key, "changed"]), ("PUBLISH", &[&peer_channel, "notice"]), ("CONFIG", &["GET", "appendonly"]), ("FLUSHALL", &[]), ("SCRIPT", &["DEBUG", "SYNC"])];
    stream::iter(denied)
        .for_each(async |(command, arguments)| {
            let mut connection = user.clone();
            let response = redis::cmd(command).arg(arguments).query_async::<redis::Value>(&mut connection).await;
            assert_matches!(response, Err(error) if error.code() == Some("NOPERM"), "{engine} refused {command} {arguments:?}");
        })
        .await;
    assert_eq!(redis::cmd("GET").arg(&peer_key).query_async::<String>(&mut other).await?, "peer", "a denied write or flush preserves the peer's data");

    let program = format!("{engine}-cli");
    let auth = if engine == ServiceEngine::Redis { "REDISCLI_AUTH" } else { "VALKEYCLI_AUTH" };
    let probe = [program.as_str(), "-e", "ping"];
    assert_matches!(command(&case, ServiceKind::Resource(ResourceKind::Cache), &probe, Some(vec![format!("{auth}=wrong")])).await, Err(DockerError::Exited { status: 1, stderr, .. }) if stderr.contains("WRONGPASS"));
    assert_eq!(str::from_utf8(&command(&case, ServiceKind::Resource(ResourceKind::Cache), &probe, None).await?)?.trim(), "PONG");
    if engine == ServiceEngine::Redis {
        let mut administrator = login(port, "default", admin).await?;
        for (command, arguments) in [
            ("TS.QUERYINDEX", &["room=study"][..]),
            ("TS.QUERYLABELS", &["LABELS"][..]),
            ("TS.MGET", &["FILTER", "room=study"][..]),
            ("TS.MRANGE", &["-", "+", "FILTER", "room=study"][..]),
            ("TS.MREVRANGE", &["-", "+", "FILTER", "room=study"][..]),
        ] {
            let detail = redis::cmd("ACL").arg(("DRYRUN", owner, command)).arg(arguments).query_async::<String>(&mut administrator).await?;
            assert_eq!(detail, format!("User {owner} has no permissions to run the '{}' command", command.to_ascii_lowercase()));
        }
        let series = format!("{owner}:temperature");
        assert_eq!(redis::cmd("TS.ADD").arg((&series, 123, 21)).query_async::<u64>(&mut user).await?, 123);
        assert_eq!(redis::cmd("TS.GET").arg(&series).query_async::<(u64, f64)>(&mut user).await?, (123, 21.0));
        let document = format!("{owner}:document");
        assert_eq!(redis::cmd("JSON.SET").arg((&document, "$", "42")).query_async::<String>(&mut user).await?, "OK");
        assert_eq!(redis::cmd("JSON.GET").arg(&document).query_async::<String>(&mut user).await?, "42");
        let bloom = format!("{owner}:seen");
        assert!(redis::cmd("BF.ADD").arg((&bloom, "item")).query_async::<bool>(&mut user).await?);
        assert!(redis::cmd("BF.EXISTS").arg((&bloom, "item")).query_async::<bool>(&mut user).await?);
    }
    let restart = async || restarted(&case, ServiceKind::Resource(ResourceKind::Cache), engine, port, admin).await;
    restart().await?;
    assert!(logged(port, owner, password).await?, "the native ACL file restores the grant after restart");
    let mut default = login(port, "default", admin).await?;
    let config = redis::cmd("CONFIG").arg("GET").arg(&["maxmemory-policy", "appendonly", "aclfile"][..]).query_async::<BTreeMap<String, String>>(&mut default).await?;
    assert_eq!(config.get("maxmemory-policy").map(String::as_str), Some("allkeys-lru"));
    assert_eq!(config.get("appendonly").map(String::as_str), Some("no"));
    assert_eq!(
        redis::cmd("MGET").arg(&[own_key.as_str(), peer_key.as_str()][..]).query_async::<Vec<Option<String>>>(&mut default).await?,
        [None, None],
        "cache restart keeps the grants and discards their cached values"
    );
    assert_eq!(make(&own_key, "kept").query_async::<String>(&mut default).await?, "OK");
    let edited = SecretString::from("temporary-acl-password");
    assert_eq!(redis::cmd("ACL").arg("SETUSER").arg(owner).arg(format!(">{}", edited.expose_secret())).query_async::<String>(&mut default).await?, "OK");
    assert!(logged(port, owner, &edited).await?, "the handwritten password worked before repair");
    grant(&both).await?;
    assert_eq!((logged(port, owner, &edited).await?, logged(port, owner, password).await?), (false, true));

    let acl = config.get("aclfile").ok_or_else(|| io::Error::other("the server returned no ACL file"))?;
    let acl_file = async || command(&case, ServiceKind::Resource(ResourceKind::Cache), &["cat", acl], None).await;
    let logins_on_disk = |contents: Vec<u8>| {
        let contents = String::from_utf8(contents)?;
        Ok::<_, Box<dyn Error>>(contents.lines().filter_map(|line| Some(line.strip_prefix("user ")?.split_once(' ')?.0.to_owned())).collect::<BTreeSet<_>>())
    };
    let users = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<_>>();
    assert_eq!(logins_on_disk(acl_file().await?)?, users(&["default", owner, peer]));
    grant(&["shop"]).await?;
    assert_eq!(logins_on_disk(acl_file().await?)?, users(&["default", peer]));
    assert!(!logged(port, owner, password).await?);
    grant(&both).await?;
    let mut returned = login(port, owner, password).await?;
    assert_eq!(redis::cmd("GET").arg(&own_key).query_async::<String>(&mut returned).await?, "kept", "retiring a user preserves its keyspace");

    let persisted = acl_file().await?;
    let directory = Path::new(acl).parent().and_then(Path::to_str).ok_or_else(|| io::Error::other("the ACL file has no parent directory"))?;
    let mode = command(&case, ServiceKind::Resource(ResourceKind::Cache), &["stat", "-c", "%a", directory], None).await?;
    command(&case, ServiceKind::Resource(ResourceKind::Cache), &["chmod", "a-w", directory], None).await?;
    let unsaved = deployment_failure(grant(&["portfolio"]).await);
    command(&case, ServiceKind::Resource(ResourceKind::Cache), &["chmod", str::from_utf8(&mode)?.trim(), directory], None).await?;
    assert_matches!(
        unsaved,
        Some(DeploymentError::At { subject: Subject::Declared(instance), source })
            if instance.kind() == Kind::Instance
                && matches!(source.as_ref(), DeploymentError::Foreign(failed)
                    if matches!(failed.downcast_ref(), Some(ValkeyError::Command { user: login, command: "ACL SAVE", failure: refused }) if login == "default" && refused.code() == Some("ERR"))),
        "deployment attributes only the failed native ACL SAVE after the retirement",
    );
    assert!(!logged(port, peer, peer_password).await?, "the in-memory retirement already took effect");
    assert_eq!(acl_file().await?, persisted, "the failed save leaves the former ACL intact on disk");
    grant(&["portfolio"]).await?;
    assert_eq!(logins_on_disk(acl_file().await?)?, users(&["default", owner]), "a retry saves the current ACL even when no further changes are needed");
    restart().await?;
    assert_eq!((logged(port, peer, peer_password).await?, logged(port, owner, password).await?), (false, true));
    assert!(logged(port, "default", admin).await?, "a refused retirement preserves administrator access through restart");
    Ok(())
}

#[rstest]
#[case::valkey(ServiceEngine::Valkey, None)]
#[case::redis(ServiceEngine::Redis, Some(SelfHostedService::Redis))]
#[tokio::test]
async fn durable_storage_preserves_writes_and_logins_after_restart_and_recreation(#[case] engine: ServiceEngine, #[case] selection: Option<SelfHostedService>) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-key-value").await?;
    let user = "portfolio_sessions";
    let key = format!("{user}:lock");
    let apply = async || case.apply(json!({"portfolio": {"sessions": { "kv": {} }}}), shared(ResourceKind::Kv, selection.as_slice())).await;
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
    Ok(())
}

#[tokio::test]
async fn a_bucket_key_can_only_use_its_own_objects_and_can_reactivate_without_losing_data() -> Result<(), Box<dyn Error>> {
    fn clients(endpoint: &str, id: &SecretString, secret: &SecretString) -> (aws_sdk_s3::Client, aws_sdk_iam::Client) {
        let shared = SdkConfig::builder()
            .http_client(aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https())
            .region(Region::from_static(REGION))
            .endpoint_url(endpoint)
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new(id.expose_secret(), secret.expose_secret(), None, None, env!("CARGO_PKG_NAME"))))
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .retry_config(RetryConfig::disabled())
            .timeout_config(aws_sdk_s3::config::timeout::TimeoutConfig::builder().operation_timeout(Duration::from_secs(15)).build())
            .build();
        (aws_sdk_s3::Client::from_conf(aws_sdk_s3::config::Builder::from(&shared).force_path_style(true).build()), aws_sdk_iam::Client::new(&shared))
    }

    fn refusal<O, E: ProvideErrorMetadata + core::fmt::Debug>(reply: Result<O, SdkError<E, HttpResponse>>) -> Option<(u16, Option<String>)>
    where O: core::fmt::Debug {
        match reply {
            Err(SdkError::ServiceError(context)) => Some((context.raw().status().as_u16(), context.err().code().map(str::to_owned))),
            _ => None,
        }
    }

    let case = LocalServices::new("host-bucket").await?;
    let [owner, peer] = ["portfolio-files", "shop-files"];
    let apply = async |portfolio: Option<Value>| {
        let shop = json!({"files": {"bucket": {"lock": true}}});
        let resources = [("shop", Some(shop)), ("portfolio", portfolio.map(|bucket| json!({"files": {"bucket": bucket}})))];
        case.apply(resources.into_iter().filter_map(|(app, resources)| Some((app.to_owned(), resources?))).collect(), shared(ResourceKind::Bucket, &[])).await
    };
    apply(Some(json!({"lock": true}))).await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Bucket)).await?;
    let endpoint = format!("http://127.0.0.1:{}", recorded_port(&held, S3)?);
    let key = credential(&held, owner, Generated::AccessKeyId)?;
    let peer_key = credential(&held, peer, Generated::AccessKeyId)?;
    let (share, iam) = clients(&endpoint, key, credential(&held, owner, Generated::SecretAccessKey)?);
    let (other, _) = clients(&endpoint, peer_key, credential(&held, peer, Generated::SecretAccessKey)?);
    let (admin, directory) = clients(&endpoint, secret(&held, Generated::AccessKeyId)?, secret(&held, Generated::SecretAccessKey)?);
    let anonymous = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    assert_eq!(anonymous.get(&endpoint).send().await?.status(), reqwest::StatusCode::FORBIDDEN, "the gateway refuses an unsigned bucket listing");
    let retention = admin.get_object_lock_configuration().bucket(peer).send().await?.object_lock_configuration.and_then(|lock| lock.rule).and_then(|rule| rule.default_retention);
    assert_matches!(retention, Some(kept) if kept.mode() == Some(&ObjectLockRetentionMode::Governance), "the store keeps every version of a locked bucket");
    let keys = async |user: &str| {
        let listing = directory.list_access_keys().user_name(user).send().await?;
        Ok::<_, Box<dyn Error>>(listing.access_key_metadata().iter().map(|metadata| (metadata.access_key_id().map(str::to_owned), metadata.status().cloned())).collect::<Vec<_>>())
    };
    let before = keys(owner).await?;
    assert_eq!(before, [(Some(key.expose_secret().to_owned()), Some(StatusType::Active))]);

    let object = "same-name.txt";
    let shop = b"independent shop contents";
    let expected = b"original portfolio contents";
    let put = async |client: &aws_sdk_s3::Client, bucket: &str, value: &'static [u8]| client.put_object().bucket(bucket).key(object).body(ByteStream::from_static(value)).send().await;
    let get = async |client: &aws_sdk_s3::Client, bucket: &str| Ok::<_, Box<dyn Error>>(client.get_object().bucket(bucket).key(object).send().await?.body.collect().await?.into_bytes());
    put(&share, owner, expected).await?;
    put(&other, peer, shop).await?;
    assert_eq!(get(&share, owner).await?.as_ref(), expected);
    let forbidden = Some((403, Some("AccessDenied".to_owned())));
    assert_eq!(refusal(share.get_object().bucket(peer).key(object).send().await), forbidden, "a peer object's contents are outside this identity's grants");
    assert_eq!(refusal(put(&share, peer, b"foreign write").await), forbidden);
    assert_eq!(refusal(share.delete_bucket().bucket(owner).send().await), forbidden, "object access cannot delete the bucket");
    let forbidden_identity = refusal(iam.create_user().user_name("intruder").send().await);
    assert_matches!(forbidden_identity, Some((403, Some(code))) if matches!(code.as_str(), "AccessDenied" | "AccessDeniedException"));
    assert_eq!(get(&other, peer).await?.as_ref(), shop);

    let conditional = Some((412, Some("PreconditionFailed".to_owned())));
    assert_eq!(refusal(put(&share, owner, b"protected before routing").await), conditional);
    apply(Some(json!({}))).await?;
    let revised = b"portfolio contents after the route change";
    put(&share, owner, revised).await?;
    assert_eq!(get(&share, owner).await?.as_ref(), revised, "the live route permits an overwrite for the selected bucket");
    assert_eq!(refusal(put(&other, peer, b"locked despite the shared prefix").await), conditional);
    assert_eq!(get(&other, peer).await?.as_ref(), shop);
    apply(Some(json!({"lock": true}))).await?;
    assert_eq!(refusal(put(&share, owner, b"protected again").await), conditional);
    apply(Some(json!({}))).await?;

    let independent = LifecycleRule::builder()
        .id("owner-archive")
        .status(ExpirationStatus::Enabled)
        .filter(LifecycleRuleFilter::builder().prefix("archive/").build())
        .expiration(LifecycleExpiration::builder().days(91).build())
        .build()?;
    admin.put_bucket_lifecycle_configuration().bucket(owner).lifecycle_configuration(BucketLifecycleConfiguration::builder().rules(independent).build()?).send().await?;
    let expiration = async || {
        let answer = admin.get_bucket_lifecycle_configuration().bucket(owner).send().await?;
        Ok::<_, Box<dyn Error>>(
            answer
                .rules()
                .iter()
                .map(|rule| (rule.filter().and_then(LifecycleRuleFilter::prefix).unwrap_or_default().to_owned(), rule.expiration().and_then(LifecycleExpiration::days), rule.status().clone()))
                .collect::<Vec<_>>(),
        )
    };
    let archived = ("archive/".to_owned(), Some(91), ExpirationStatus::Enabled);
    assert_eq!(expiration().await?, slice::from_ref(&archived));
    apply(Some(json!({"expire": "11d"}))).await?;
    let mut effective = expiration().await?;
    effective.sort_by(|(left, ..), (right, ..)| left.cmp(right));
    assert_eq!(effective, [(String::new(), Some(11), ExpirationStatus::Enabled), archived.clone()]);

    apply(None).await?;
    assert_eq!(keys(owner).await?, [], "an app that left the definition keeps no login on the server");
    assert_eq!(keys(peer).await?, [(Some(peer_key.expose_secret().to_owned()), Some(StatusType::Active))]);
    assert_eq!(refusal(put(&share, owner, b"retired key write").await), Some((403, Some("InvalidAccessKeyId".to_owned()))));
    assert_eq!(expiration().await?, [archived], "retirement leaves the independently configured lifecycle rule");
    assert_eq!(get(&admin, owner).await?.as_ref(), revised);
    assert_eq!(get(&other, peer).await?.as_ref(), shop);
    apply(Some(json!({}))).await?;
    assert_eq!(keys(owner).await?, before, "the recorded key opens the bucket again");
    assert_eq!(get(&share, owner).await?.as_ref(), revised);
    let restored = "restored.txt";
    let body = b"original credential";
    share.put_object().bucket(owner).key(restored).body(ByteStream::from_static(body)).send().await?;
    let written = admin.get_object().bucket(owner).key(restored).send().await?.body.collect().await?.into_bytes();
    assert_eq!(written.as_ref(), body);
    Ok(())
}
