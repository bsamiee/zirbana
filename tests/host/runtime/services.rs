use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, ServerSideEncryption};
use bollard::models::ExecConfig;
use jiff::Timestamp;
use redis::aio::MultiplexedConnection;
use redis::{ErrorKind, RedisError, ServerErrorKind};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use zirbana::app::process::Ready;
use zirbana::hosting::{ResourceKind, SelfHostedService, ServiceKind};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_deployment::continuity::{self, Rehearsal};
use zirbana_deployment::host::Run;
#[cfg(target_os = "linux")]
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::plan::Target;
use zirbana_deployment::record::Instance;
use zirbana_docker::DockerError;
use zirbana_object_storage::tenants::{Engine, Server, Tenancy, TenantChange, UserChange};
#[cfg(target_os = "linux")]
use zirbana_placement::catalog::instance;
use zirbana_placement::catalog::{Generated, REGION, ServiceEngine};
use zirbana_valkey::{PORT, ValkeyError};

use super::cause;
#[cfg(target_os = "linux")]
use crate::support::machine::{Machine, app, internet, unrouted, with};
use crate::support::services::{LocalServices, credential, decoded, deployment_failure, recorded_port, secret, shared};
use crate::support::shared::{call, login};
#[cfg(target_os = "linux")]
use crate::support::succeeded;

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [KEY_VALUE]

async fn restarted(case: &LocalServices, category: ServiceKind) -> Result<(), DockerError> {
    let name = case.container(category);
    case.docker.api().restart_container(&name, None).await?;
    let server = case.docker.container(&name).await?.ok_or(DockerError::Missing { subject: name })?;
    case.docker.wait_ready_as_recorded(&case.project, &server).await
}

async fn command(case: &LocalServices, category: ServiceKind, words: &[&str], env: Option<Vec<String>>) -> Result<Vec<u8>, DockerError> {
    case.docker.output(&case.container(category), ExecConfig { cmd: Some(words.iter().copied().map(str::to_owned).collect()), env, ..ExecConfig::default() }).await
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

// --- [BUCKETS]

struct Buckets(Server);

impl Buckets {
    const OWNER: &str = "portfolio-files";
    const PEER: &str = "shop-files";

    fn endpoint(held: &Instance) -> Result<String, Box<dyn Error>> { Ok(format!("http://127.0.0.1:{}", held.ports.values().next().ok_or("the store has no recorded port")?)) }

    fn open(engine: Engine, held: &Instance, share: Option<&str>) -> Result<Self, Box<dyn Error>> {
        let word = |word| share.map_or_else(|| secret(held, word), |share| credential(held, share, word));
        let key = AccessKey { id: word(Generated::AccessKeyId)?.expose_secret(), secret: word(Generated::SecretAccessKey)?.expose_secret(), session_token: None };
        Ok(Self(Server::connect(engine, &Self::endpoint(held)?, REGION, key, Duration::from_secs(15))))
    }

    async fn write(&self, bucket: &str, contents: &'static str) -> Result<(), Refused> {
        refused(self.0.storage().s3().put_object().bucket(bucket).key("page").server_side_encryption(ServerSideEncryption::Aes256).body(ByteStream::from_static(contents.as_bytes())).send().await)
            .map(drop)
    }

    async fn read(&self, bucket: &str) -> Result<String, Refused> {
        let found = refused(self.0.storage().s3().get_object().bucket(bucket).key("page").send().await)?;
        Ok(String::from_utf8_lossy(&found.body.collect().await.map_err(|error| (0, error.to_string()))?.into_bytes()).into_owned())
    }

    async fn keys(&self, user: &str) -> Result<BTreeMap<String, StatusType>, Box<dyn Error>> {
        let observed = self.0.observe([Tenancy::from(user)], NonZero::<usize>::MIN).await?.into_values().next().ok_or("the user was not observed")??;
        Ok(observed.user.unwrap_or_default().keys)
    }

    async fn expirations(&self) -> Result<BTreeSet<(String, Option<i32>)>, Refused> {
        let held = refused(self.0.storage().s3().get_bucket_lifecycle_configuration().bucket(Self::OWNER).send().await)?;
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

async fn buckets(engine: Engine, case: &LocalServices, portfolio: Option<Value>) -> Result<(), Box<dyn Error>> {
    let apps = [("shop", Some(json!({ "lock": true }))), ("portfolio", portfolio)];
    let stated = apps.into_iter().filter_map(|(app, bucket)| Some((app.to_owned(), json!({ "files": { "bucket": bucket? } }))));
    let selection = (engine == Engine::Rustfs).then_some(SelfHostedService::Rustfs);
    case.apply(stated.collect(), shared(ResourceKind::Bucket, selection.as_slice())).await
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CACHES]

#[rstest]
#[case::valkey(ServiceEngine::Valkey)]
#[case::redis(ServiceEngine::Redis)]
#[tokio::test]
async fn logins_of_a_shared_cache_are_repaired_withdrawn_and_kept_through_a_failed_save_and_a_restart(#[case] engine: ServiceEngine) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-cache").await?;
    let [owner, peer] = ["portfolio_cache", "shop_cache"];
    cache(engine, &["portfolio", "shop"], &case).await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Cache)).await?;
    let (port, admin) = (recorded_port(&held, PORT)?, secret(&held, Generated::Password)?);
    let [password, peer_password] = [credential(&held, owner, Generated::Password)?, credential(&held, peer, Generated::Password)?];
    let logins = async || Ok::<_, RedisError>([logged(port, owner, password).await?, logged(port, peer, peer_password).await?]);

    let (user, other) = (login(port, owner, password).await?, login(port, peer, peer_password).await?);
    call::<()>(&user, &["SET", "portfolio_cache:a", "kept"]).await?;
    let crossed = call::<()>(&other, &["SET", "portfolio_cache:a", "changed"]).await;
    assert_matches!(crossed, Err(refused) if refused.kind() == ErrorKind::Server(ServerErrorKind::NoPerm));
    let administrator = login(port, "default", admin).await?;
    call::<()>(&administrator, &["ACL", "SETUSER", owner, "resetpass", ">by-hand"]).await?;
    assert_eq!((logins().await?, logged(port, owner, &"by-hand".to_owned().into()).await?), ([false, true], true), "a password changed by hand");
    cache(engine, &["portfolio", "shop"], &case).await?;
    assert_eq!((logins().await?, logged(port, owner, &"by-hand".to_owned().into()).await?), ([true, true], false), "the recorded password is the only one again");

    cache(engine, &["shop"], &case).await?;
    assert_eq!(logins().await?, [false, true], "an app that is gone cannot log in");
    cache(engine, &["portfolio", "shop"], &case).await?;
    assert_eq!(call::<String>(&login(port, owner, password).await?, &["GET", "portfolio_cache:a"]).await?, "kept", "an app that returns finds its keys");

    command(&case, ServiceKind::Resource(ResourceKind::Cache), &["chmod", "a-w", "/data"], None).await?;
    let unsaved = deployment_failure(cache(engine, &["portfolio"], &case).await);
    command(&case, ServiceKind::Resource(ResourceKind::Cache), &["chmod", "u+w", "/data"], None).await?;
    assert_matches!(unsaved.as_ref().and_then(cause), Some(ValkeyError::Command { command: "ACL SAVE", .. }), "the unsaved withdrawal is reported");
    cache(engine, &["portfolio"], &case).await?;
    restarted(&case, ServiceKind::Resource(ResourceKind::Cache)).await?;
    assert_eq!(logins().await?, [true, false], "a repeated apply saved the withdrawal, which the restart keeps");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_cache_restart_keeps_logins_without_replaying_an_old_snapshot(#[values(ServiceEngine::Valkey, ServiceEngine::Redis)] engine: ServiceEngine) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("cache-restart").await?;
    cache(engine, &["shop"], &case).await?;
    let category = ServiceKind::Resource(ResourceKind::Cache);
    let held = case.stored(category).await?;
    let (port, admin) = (recorded_port(&held, PORT)?, secret(&held, Generated::Password)?);
    let (user, key) = ("shop_cache", "shop_cache:reservation");
    let password = credential(&held, user, Generated::Password)?;
    let session = login(port, user, password).await?;
    call::<()>(&session, &["SET", key, "pending"]).await?;
    call::<()>(&login(port, "default", admin).await?, &["SAVE"]).await?;
    call::<()>(&session, &["DEL", key]).await?;
    restarted(&case, category).await?;
    assert_eq!(call::<Option<String>>(&login(port, user, password).await?, &["GET", key]).await?, None);
    Ok(())
}

// --- [DURABLE_STORES]

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_selected_release_keeps_a_departing_apps_login_until_the_whole_release() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("shared-keys").await?;
    let keys = json!({ "sessions": { "kv": {} } });
    let declare = |sessions: &Value, version: &str| {
        let shop = app("shop", &keys, &json!({ "serve": unrouted(version) }));
        let resources = with(json!({ "sessions_read": { "kv": {} } }), sessions);
        let blog = app("blog", &resources, &json!({ "serve": unrouted("blog") }));
        machine.define(&json!([shop, blog]), &shared(ResourceKind::Kv, &[]))
    };
    declare(&keys, "before")?;
    machine.converge().await?;
    let state = machine.state().await?;
    let name = instance(ResourceKind::Kv.into());
    let held = state.services.instances.get(&name).ok_or("the shared key-value server is absent")?;
    let port = recorded_port(held, PORT)?;
    let (user, password) = held.login("blog_sessions").ok_or("the blog has no recorded login")?;
    let (peer, peer_password) = held.login("blog_sessions_read").ok_or("the second namespace has no recorded login")?;
    let blog = ["INCR", "blog_sessions:requests"];
    let neighbor = ["INCR", "blog_sessions_read:requests"];
    let before = call::<u64>(&login(port, user, password).await?, &blog).await?;
    let retained = call::<u64>(&login(port, peer, peer_password).await?, &neighbor).await?;
    declare(&json!({}), "after")?;
    succeeded(machine.engine(&["apply", "production", "app:shop"]).envs(internet()).output().await?)?;
    let active = login(port, user, password).await?;
    assert_eq!(call::<u64>(&active, &blog).await?, before + 1);
    machine.converge().await?;
    assert_matches!(login(port, user, password).await, Err(error) if error.kind() == ErrorKind::AuthenticationFailed);
    succeeded(machine.engine(&["destroy", "production", "--delete", "app:blog/kv:sessions", "--apply"]).output().await?)?;
    let remaining = machine.state().await?;
    let (reader, reader_password) = remaining.services.instances.get(&name).and_then(|server| server.login("blog_sessions_read")).ok_or("deleting sessions lost the neighboring login")?;
    assert_eq!(call::<u64>(&login(port, reader, reader_password).await?, &neighbor).await?, retained + 1);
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
    let port = recorded_port(&held, PORT)?;
    let password = credential(&held, user, Generated::Password)?;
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
        redis::cmd("SET").arg((&key, value)).query_async::<()>(connection).await?;
        assert_eq!(redis::cmd("WAITAOF").arg((1, 0, wait)).query_async::<(u64, u64)>(connection).await?, (1, 0), "{engine} acknowledges {value} on its local append-only file");
        Ok::<_, RedisError>(())
    };
    acknowledge(&mut writer, "held").await?;
    drop(writer);
    restarted(&case, ServiceKind::Resource(ResourceKind::Kv)).await?;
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
    assert_eq!((recorded_port(&again, PORT)?, replacement.1), (port, previous.1), "recreating the instance retains its port and data volume");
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
    let (port, admin, unit) = (recorded_port(&held, PORT)?, secret(&held, Generated::Password)?, case.container(ServiceKind::Resource(ResourceKind::Kv)));
    call::<()>(&login(port, "default", admin).await?, &["SET", "kept", "value"]).await?;
    let made = async || Ok::<_, Box<dyn Error>>(case.state().await?.volumes.0.into_values().find(|kept| kept.volume == unit).and_then(|kept| kept.created));
    let first = made().await?;
    case.docker.remove(&unit).await?;
    case.docker.remove_volume(&unit).await?;
    apply().await?;
    let again = case.stored(ServiceKind::Resource(ResourceKind::Kv)).await?;
    assert_matches!((first, made().await?), (Some(lost), Some(next)) if lost != next, "the record names the volume made after the lost one");
    assert_eq!(recorded_port(&again, PORT)?, port);
    assert_eq!(call::<Option<String>>(&login(port, "default", secret(&again, Generated::Password)?).await?, &["GET", "kept"]).await?, None);
    Ok(())
}

// --- [BUCKETS]

#[cfg(target_os = "linux")]
#[tokio::test]
async fn only_a_whole_release_retires_an_undeclared_bucket_on_a_shared_server() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("shared-buckets").await?;
    let files = json!({ "files": { "bucket": {} } });
    let declare = |resources: &Value, version: &str| {
        let portfolio = app("portfolio", resources, &json!({ "serve": unrouted("portfolio") }));
        let shop = app("shop", &files, &json!({ "serve": unrouted(version) }));
        machine.define(&json!([portfolio, shop]), &shared(ResourceKind::Bucket, &[]))
    };
    declare(&files, "before")?;
    machine.converge().await?;
    let state = machine.state().await?;
    let held = state.services.instances.get(&instance(ResourceKind::Bucket.into())).ok_or("missing shared bucket server")?;
    let portfolio = Buckets::open(Engine::Seaweedfs, held, Some(Buckets::OWNER))?;
    assert_eq!(portfolio.write(Buckets::OWNER, "before").await, Ok(()));

    declare(&json!({}), "after")?;
    succeeded(machine.engine(&["apply", "production", "app:shop"]).envs(internet()).output().await?)?;
    assert_eq!(portfolio.write(Buckets::OWNER, "retained").await, Ok(()));
    fs_err::remove_dir_all(EngineHome::User(&machine.path("home")).path(Location::Directory(Directory::Store)))?;
    machine.converge().await?;
    let recovered = machine.state().await?;
    let server = recovered.services.instances.get(&instance(ResourceKind::Bucket.into())).ok_or("missing recovered bucket server")?;
    let admin = Buckets::open(Engine::Seaweedfs, server, None)?;
    let shop = Buckets::open(Engine::Seaweedfs, server, Some(Buckets::PEER))?;
    assert_eq!(admin.keys(Buckets::OWNER).await?, BTreeMap::new());
    assert_eq!(admin.read(Buckets::OWNER).await, Ok("retained".to_owned()));
    assert_eq!(shop.write(Buckets::PEER, "after").await, Ok(()));
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs)]
#[case::rustfs(Engine::Rustfs)]
#[tokio::test]
async fn an_app_reaches_the_objects_of_its_own_bucket_alone_and_overwrites_them_unless_it_is_locked(#[case] engine: Engine) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-bucket").await?;
    buckets(engine, &case, Some(json!({ "lock": true }))).await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Bucket)).await?;
    let (own, peer) = (Buckets::open(engine, &held, Some(Buckets::OWNER))?, Buckets::open(engine, &held, Some(Buckets::PEER))?);
    let unsigned = reqwest::Client::new().get(format!("{}/{}/page", Buckets::endpoint(&held)?, Buckets::OWNER));
    (own.write(Buckets::OWNER, "first").await.and(peer.write(Buckets::PEER, "peer").await)).map_err(|refused| format!("{refused:?}"))?;
    let forbidden = Err((403, "AccessDenied".to_owned()));
    assert_eq!(unsigned.send().await?.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!((own.read(Buckets::PEER).await.map(drop), own.write(Buckets::PEER, "foreign").await), (forbidden.clone(), forbidden.clone()));
    assert_eq!(refused(own.0.storage().s3().delete_bucket().bucket(Buckets::OWNER).send().await).map(drop), forbidden, "access to objects deletes no bucket");
    let intrusion = BTreeMap::from([(Tenancy::from("intruder"), vec![TenantChange::ChangeUser(UserChange::Create)])]);
    let intruded = own.0.apply(&intrusion, NonZero::<usize>::MIN).await.into_values().map(|(_, error)| error.status()).collect::<Vec<_>>();
    assert_eq!(intruded, [Some(reqwest::StatusCode::FORBIDDEN)], "access to objects creates no user");

    let locked = Err((412, "PreconditionFailed".to_owned()));
    assert_eq!(own.write(Buckets::OWNER, "second").await, locked);
    buckets(engine, &case, Some(json!({}))).await?;
    assert_eq!((own.write(Buckets::OWNER, "third").await, own.read(Buckets::OWNER).await), (Ok(()), Ok("third".to_owned())));
    assert_eq!((peer.write(Buckets::PEER, "second").await, peer.read(Buckets::PEER).await), (locked.clone(), Ok("peer".to_owned())), "the lock of a neighbor stays");
    buckets(engine, &case, Some(json!({ "lock": true }))).await?;
    assert_eq!(own.write(Buckets::OWNER, "fourth").await, locked);
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs)]
#[case::rustfs(Engine::Rustfs)]
#[tokio::test]
async fn an_app_that_leaves_and_returns_finds_its_bucket_its_key_and_the_rules_others_set(#[case] engine: Engine) -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-bucket").await?;
    buckets(engine, &case, Some(json!({ "expire": "11d" }))).await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Bucket)).await?;
    let (own, admin) = (Buckets::open(engine, &held, Some(Buckets::OWNER))?, Buckets::open(engine, &held, None)?);
    let shown = |refused: Refused| format!("{refused:?}");
    own.write(Buckets::OWNER, "kept").await.map_err(shown)?;
    let key = admin.keys(Buckets::OWNER).await?;
    assert_eq!(key.values().collect::<Vec<_>>(), [&StatusType::Active]);
    let declared = refused(admin.0.storage().s3().get_bucket_lifecycle_configuration().bucket(Buckets::OWNER).send().await).map_err(shown)?;
    let archive = LifecycleRule::builder()
        .id("by-hand")
        .status(ExpirationStatus::Enabled)
        .filter(LifecycleRuleFilter::builder().prefix("archive/").build())
        .expiration(LifecycleExpiration::builder().days(91).build())
        .build()?;
    let rules = BucketLifecycleConfiguration::builder().set_rules(Some(declared.rules().iter().cloned().chain([archive]).collect())).build()?;
    refused(admin.0.storage().s3().put_bucket_lifecycle_configuration().bucket(Buckets::OWNER).lifecycle_configuration(rules).send().await).map_err(shown)?;

    buckets(engine, &case, None).await?;
    assert_eq!((admin.keys(Buckets::OWNER).await?, admin.read(Buckets::OWNER).await), (BTreeMap::new(), Ok("kept".to_owned())), "its key goes and its objects stay");
    assert_eq!(admin.expirations().await, Ok(BTreeSet::from([("archive/".to_owned(), Some(91))])), "its own rule leaves and the other stays");

    buckets(engine, &case, Some(json!({ "expire": "12d" }))).await?;
    assert_eq!((admin.keys(Buckets::OWNER).await?, own.read(Buckets::OWNER).await), (key, Ok("kept".to_owned())));
    assert_eq!(admin.expirations().await, Ok(BTreeSet::from([(String::new(), Some(12)), ("archive/".to_owned(), Some(91))])));

    buckets(engine, &case, None).await?;
    assert_eq!(own.read(Buckets::OWNER).await, Err((403, "InvalidAccessKeyId".to_owned())), "the key of an app that is gone opens nothing");
    Ok(())
}
