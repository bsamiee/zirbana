use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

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
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, ConnectionAddr, ErrorKind, IntoConnectionInfo, RedisConnectionInfo, RedisError};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use tokio::time::timeout;
use zirbana::app::process::Ready;
use zirbana::names::Name;
use zirbana::service::ServiceKind;
use zirbana_deployment::DriverError;
use zirbana_deployment::containers::pinned;
use zirbana_deployment::ingress::proxies::listeners;
use zirbana_deployment::ownership::project;
use zirbana_deployment::record::{CredentialKind, CredentialRequest, Instance, Record, assign_ports, draw_credentials, draw_secrets};
use zirbana_deployment::services::assembly::{Formed, PartLifetime, fronts, parts};
use zirbana_deployment::services::definitions::traefik::{FRONTS, USER};
use zirbana_deployment::services::definitions::valkey::client_auth;
use zirbana_deployment::services::definitions::{self, ServiceMode};
use zirbana_deployment::shares::{self, SharePlan, ShareRequests};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::ports::published;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, Docker, DockerError, ImageReference, Label, Project};
use zirbana_object_storage::seaweedfs::BucketSpec;
use zirbana_placement::catalog::{Generated, Member, REGION, Routing, instance, interface, ports, requirements};
use zirbana_state::errors::StateFailure;
use zirbana_state::file::update;
use zirbana_valkey::{Server, ValkeyError};

use crate::support::cleanup::Cleanup;
use crate::support::endpoint::local_docker;
use crate::support::unique;

struct Case<'case> {
    docker: &'case Docker,
    folder: &'case Path,
    project: Project,
    backend: Name,
    instance: Name,
    category: ServiceKind,
    member: Member,
}

impl Case<'_> {
    async fn started(&self, asks: &[(&str, CredentialKind)]) -> Result<(Instance, ContainerSpec), Box<dyn Error>> {
        const BOUND: NonZero<usize> = NonZero::new(2).unwrap();
        let Self { docker, folder, project, backend, instance, category, member } = self;
        let seen = docker.observe_project(project, BOUND).await.map_err(super::diagnostics)?;
        let (names, publishing) = (seen.volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&seen.containers));
        let front = matches!(interface(*category).routing, Routing::Proxied)
            .then(|| interface(ServiceKind::ReverseProxy).instance.ok_or_else(|| io::Error::other("the catalog has no reverse proxy instance")))
            .transpose()?
            .map(|(kind, member)| (zirbana_placement::catalog::instance(kind), kind, member));
        let forms = iter::chain([(instance.clone(), *category, *member)], front)
            .map(|(instance, kind, member)| {
                let settings = requirements(kind, member).ok_or_else(|| io::Error::other(format!("the catalog gives {member} no {kind} machine requirements")))?;
                let volume = settings.volume.map(|_| project.container_name(&instance));
                Ok::<_, io::Error>((instance, kind, member, settings, volume))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (record, ()) = update(folder, backend, |record: Record| -> Result<_, DeploymentError> {
            let requests =
                forms.iter().map(|(instance, _, _, settings, volume)| CredentialRequest { instance: instance.clone(), volume: volume.as_deref(), secrets: settings.secrets }).collect::<Vec<_>>();
            let drawn = draw_secrets(record, &requests, &names, UnwrapErr(SysRng))?;
            let ports = forms.iter().flat_map(|(instance, _, member, _, _)| ports(*member).iter().map(move |&port| (instance, port)));
            let (bound, _) = assign_ports(drawn, ports, &publishing, &BTreeSet::new())?;
            Ok((draw_credentials(bound, instance, asks.iter().copied(), UnwrapErr(SysRng)), ()))
        })
        .await?;
        let daemon = docker.daemon().await?;
        let images = forms.iter().map(|(_, _, member, _, _)| pinned(member.image())).collect::<Vec<_>>();
        let formed = forms
            .into_iter()
            .zip(&images)
            .map(|((instance, category, member, _, _), pin)| {
                let kept = record.instances.get(&instance).ok_or_else(|| io::Error::other(format!("the store kept no record of {instance}")))?;
                let services = definitions::services((category, member), &instance, ServiceMode::Deployed, &kept.secrets)
                    .map_err(super::diagnostics)?
                    .ok_or_else(|| io::Error::other(format!("no service definition runs {member} as {category}")))?;
                Ok::<_, io::Error>(Formed { instance, image: ImageReference::from(pin), category, member, services, ports: &kept.ports })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (flags, bytes) = listeners(fronts(&formed)?.iter().map(|front| (&front.name, front.listen, front.upstream)))?;
        let (uid, gid) = USER;
        let upload = Upload { path: FRONTS.to_owned(), uid, gid, bytes: bytes.into(), .. };
        let machines = parts(project, formed, &[], &daemon, &flags, &upload, PartLifetime::Durable).map_err(super::diagnostics)?;
        let gated = machines.iter().flatten().find(|spec| spec.name == self.container()).cloned().ok_or_else(|| io::Error::other("the parts hold no container of the instance"))?;
        let plan = Plan::new(project, &[], &machines, &seen)?;
        let acquired = plan.images(&images)?;
        Box::pin(docker.apply_plan(project, plan, acquired, &BTreeSet::new(), BOUND)).await.map_err(super::diagnostics)?;
        Ok((record.instances.get(instance).cloned().ok_or_else(|| io::Error::other("the store kept no record of the instance"))?, gated))
    }

    async fn plan_users(&self, held: &Instance, wanted: &[&str]) -> Result<SharePlan, Box<dyn Error>> {
        Ok(shares::plan(ShareRequests::KeyValue(wanted.to_vec()), self.docker, &self.project, &self.instance, held, NonZero::<usize>::MIN).await.map_err(super::diagnostics)?)
    }

    async fn grant_users(&self, held: &Instance, wanted: &[&str]) -> Result<SharePlan, Box<dyn Error>> {
        let steps = self.plan_users(held, wanted).await?;
        shares::apply(self.docker, &self.project, &self.instance, held, &steps).await.map_err(super::diagnostics)?;
        Ok(steps)
    }

    fn container(&self) -> String { self.project.container_name(&self.instance) }

    fn port(&self, held: &Instance) -> io::Result<NonZero<u16>> {
        let [port] = ports(self.member) else { return Err(io::Error::other(format!("{} must have one service listener", self.member))) };
        held.ports.get(port).copied().ok_or_else(|| io::Error::other(format!("no port kept for {port}")))
    }

    async fn command(&self, words: &[&str], env: Option<Vec<String>>) -> Result<Vec<u8>, DockerError> {
        self.docker.output(&self.container(), ExecConfig { cmd: Some(words.iter().copied().map(str::to_owned).collect()), env, ..ExecConfig::default() }).await
    }
}

fn kept<'record>(held: &'record Instance, share: &str, word: Generated) -> io::Result<&'record SecretString> {
    held.share_secret(share, word).ok_or_else(|| io::Error::other(format!("no secret {word} of {share}")))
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
#[tokio::test]
async fn cache_grants_survive_a_failed_sibling_and_acl_save_retry(#[values(Member::Redis, Member::Valkey)] member: Member) -> Result<(), Box<dyn Error>> {
    let (docker, folder) = (local_docker().await?, tempfile::tempdir()?);
    let backend = Name::try_new(unique("host-cache"))?;
    let project = project(&backend, &Name::try_new("local")?);
    let cleanup = Cleanup::labelled(&docker, Label::Project, project.to_string(), None);
    let case = Case { docker: &docker, folder: folder.path(), backend, project, instance: Name::try_new("cache")?, category: ServiceKind::Cache, member };
    let outcome = async {
        let [owner, peer] = ["portfolio_cache", "portfolio_cache_archive"];
        let both = [owner, peer];
        let (held, gated) = case.started(&[(owner, CredentialKind::Login), (peer, CredentialKind::Login)]).await?;
        let port = case.port(&held)?;
        let password = kept(&held, owner, Generated::Password)?;
        let peer_password = kept(&held, peer, Generated::Password)?;
        case.grant_users(&held, &both).await?;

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
            assert_matches!(rejected, Err(error) if error.code() == Some("NOPERM"), "{member} refused the peer's subscription");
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
                assert_matches!(response, Err(error) if error.code() == Some("NOPERM"), "{member} refused {command} {arguments:?}");
            })
            .await;
        assert_eq!(redis::cmd("GET").arg(&peer_key).query_async::<String>(&mut other).await?, "peer", "a denied write or flush preserves the peer's data");

        let program = format!("{member}-cli");
        let auth = client_auth(member).ok_or_else(|| io::Error::other(format!("{member} has no client auth variable")))?;
        let probe = [program.as_str(), "-e", "ping"];
        assert_matches!(case.command(&probe, Some(vec![format!("{auth}=wrong")])).await, Err(DockerError::Exited { status: 1, stderr, .. }) if stderr.contains("WRONGPASS"));
        assert_eq!(str::from_utf8(&case.command(&probe, None).await?)?.trim(), "PONG");
        let admin = held.secrets.get(&Generated::Password).ok_or_else(|| io::Error::other("the cache has no administrator credential"))?;
        if member == Member::Redis {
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
        let restart = async || {
            docker.api().restart_container(&case.container(), None).await?;
            docker.wait_ready(&gated, &case.container()).await.map_err(super::diagnostics)?;
            Ok::<_, Box<dyn Error>>(())
        };
        restart().await?;
        assert_eq!(case.plan_users(&held, &both).await?, SharePlan::Users(Vec::new()), "the native ACL file restores both grants after restart");
        assert!(logged(port, owner, password).await?);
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
        case.grant_users(&held, &both).await?;
        assert_eq!((logged(port, owner, &edited).await?, logged(port, owner, password).await?), (false, true));

        let service = Server::connect(port, admin, Ready::within().into()).await?;
        let SharePlan::Users(retiring) = case.plan_users(&held, &[peer]).await? else { return Err(io::Error::other("retiring a user returned another service's plan").into()) };
        let invalid = "refused name";
        let operations = service.observe().await?.plan(invalid, Some(admin)).into_iter().chain(retiring).collect::<Vec<_>>();
        let acl = config.get("aclfile").ok_or_else(|| io::Error::other("the server returned no ACL file"))?;
        let acl_file = async || case.command(&["cat", acl], None).await;
        let logins_on_disk = |contents: Vec<u8>| {
            let contents = String::from_utf8(contents)?;
            Ok::<_, Box<dyn Error>>(contents.lines().filter_map(|line| Some(line.strip_prefix("user ")?.split_once(' ')?.0.to_owned())).collect::<BTreeSet<_>>())
        };
        let users = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<_>>();
        assert_eq!(logins_on_disk(acl_file().await?)?, users(&["default", owner, peer]));
        let outcome = service.apply(&operations).await?;
        assert_matches!(
            outcome.users.as_slice(),
            [(name, Err(ValkeyError::Command { user, command: "ACL SETUSER", source })), (completed, Ok(()))]
                if *name == invalid && user == invalid && *completed == owner
                    && source.code() == Some("ERR") && source.detail() == Some("Usernames can't contain spaces or null characters")
        );
        outcome.saved?;
        assert_eq!(logins_on_disk(acl_file().await?)?, users(&["default", peer]), "a refused sibling operation leaves the successful retirement on disk");
        assert!(!logged(port, owner, password).await?);
        case.grant_users(&held, &both).await?;
        let mut returned = login(port, owner, password).await?;
        assert_eq!(redis::cmd("GET").arg(&own_key).query_async::<String>(&mut returned).await?, "kept", "retiring a user preserves its keyspace");

        let persisted = acl_file().await?;
        let retiring = case.plan_users(&held, &[owner]).await?;
        let directory = Path::new(acl).parent().and_then(Path::to_str).ok_or_else(|| io::Error::other("the ACL file has no parent directory"))?;
        let mode = case.command(&["stat", "-c", "%a", directory], None).await?;
        case.command(&["chmod", "a-w", directory], None).await?;
        let unsaved = shares::apply(&docker, &case.project, &case.instance, &held, &retiring).await;
        case.command(&["chmod", str::from_utf8(&mode)?.trim(), directory], None).await?;
        assert_matches!(
            unsaved.as_ref().err().map(|failures| failures.split_first()),
            Some((DriverError::Valkey(ValkeyError::Command { user, command: "ACL SAVE", source }), []))
                if user == "default" && source.code() == Some("ERR"),
            "deployment attributes only the failed native ACL SAVE after the retirement",
        );
        assert!(!logged(port, peer, peer_password).await?, "the in-memory retirement already took effect");
        assert_eq!(acl_file().await?, persisted, "the failed save leaves the former ACL intact on disk");
        assert_eq!(case.grant_users(&held, &[owner]).await?, SharePlan::Users(Vec::new()), "a retry saves the current ACL even when no further changes are needed");
        assert_eq!(logins_on_disk(acl_file().await?)?, users(&["default", owner]));
        restart().await?;
        assert_eq!((logged(port, peer, peer_password).await?, logged(port, owner, password).await?), (false, true));
        assert!(logged(port, "default", admin).await?, "a refused retirement preserves administrator access through restart");
        Ok::<_, Box<dyn Error>>(())
    }
    .await;
    let swept = cleanup.closed().await;
    outcome?;
    swept?;
    Ok(())
}

#[rstest]
#[tokio::test]
async fn durable_storage_preserves_writes_and_logins_after_restart_and_recreation(#[values(Member::Valkey, Member::Redis)] member: Member) -> Result<(), Box<dyn Error>> {
    let (docker, folder) = (local_docker().await?, tempfile::tempdir()?);
    let backend = Name::try_new(unique("host-key-value"))?;
    let project = project(&backend, &Name::try_new("local")?);
    let cleanup = Cleanup::labelled(&docker, Label::Project, project.to_string(), None);
    let case = Case { docker: &docker, folder: folder.path(), backend, project, instance: Name::try_new("sessions")?, category: ServiceKind::KeyValue, member };
    let outcome = async {
        let user = "portfolio_sessions";
        let key = format!("{user}:lock");
        let requests = [(user, CredentialKind::Login)];
        let (held, gated) = case.started(&requests).await?;
        let port = case.port(&held)?;
        let password = kept(&held, user, Generated::Password)?;
        let container = case.container();
        case.grant_users(&held, &[user]).await?;
        let inspect = async || {
            let observed = docker.api().inspect_container(&container, None).await?;
            let id = observed.id.ok_or_else(|| io::Error::other("Docker omitted the instance ID"))?;
            let volume = observed
                .mounts
                .into_iter()
                .flatten()
                .find_map(|mount| match mount.destination.as_deref() {
                    Some("/data") => mount.name,
                    _ => None,
                })
                .ok_or_else(|| io::Error::other("Docker shows no volume at /data"))?;
            Ok::<_, Box<dyn Error>>((id, volume))
        };
        let previous = inspect().await?;
        let mut writer = login(port, user, password).await?;
        let wait = u64::try_from((Duration::from(Ready::within()) / 2).as_millis())?;
        let acknowledge = async |connection: &mut MultiplexedConnection, value: &str| {
            assert_eq!(redis::cmd("SET").arg((&key, value)).query_async::<String>(connection).await?, "OK");
            assert_eq!(redis::cmd("WAITAOF").arg((1, 0, wait)).query_async::<(u64, u64)>(connection).await?, (1, 0), "{member} acknowledges {value} on its local append-only file");
            Ok::<_, RedisError>(())
        };
        acknowledge(&mut writer, "held").await?;
        drop(writer);
        docker.api().restart_container(&container, None).await?;
        docker.wait_ready(&gated, &case.container()).await.map_err(super::diagnostics)?;
        assert_eq!(inspect().await?, previous);
        let mut after = login(port, user, password).await?;
        assert_eq!(redis::cmd("GET").arg(&key).query_async::<String>(&mut after).await?, "held");
        acknowledge(&mut after, "renewed").await?;
        drop(after);
        docker.remove(&container).await?;
        let (again, _) = case.started(&requests).await?;
        let replacement = inspect().await?;
        assert_ne!(replacement.0, previous.0);
        assert_eq!((case.port(&again)?, replacement.1), (port, previous.1), "recreating the instance retains its port and data volume");
        let mut restored = login(port, user, password).await?;
        assert_eq!(redis::cmd("GET").arg(&key).query_async::<String>(&mut restored).await?, "renewed", "a replacement recovers the subsequent acknowledged write from the same volume");
        assert_eq!(case.plan_users(&again, &[user]).await?, SharePlan::Users(Vec::new()), "the replacement restored the saved user without reconciliation");
        Ok::<_, Box<dyn Error>>(())
    }
    .await;
    let swept = cleanup.closed().await;
    outcome?;
    swept?;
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

    fn refusal<O, E: ProvideErrorMetadata + core::fmt::Debug>(reply: Result<O, SdkError<E, HttpResponse>>) -> (u16, Option<String>)
    where O: core::fmt::Debug {
        match reply {
            Err(SdkError::ServiceError(context)) => (context.raw().status().as_u16(), context.err().code().map(str::to_owned)),
            other => panic!("expected a native service refusal, received {other:?}"),
        }
    }

    let (docker, folder) = (local_docker().await?, tempfile::tempdir()?);
    let backend = Name::try_new(unique("host-bucket"))?;
    let project = project(&backend, &Name::try_new("local")?);
    let cleanup = Cleanup::labelled(&docker, Label::Project, project.to_string(), None);
    let case = Case { docker: &docker, folder: folder.path(), backend, project, instance: Name::try_new("seaweedfs")?, category: ServiceKind::ObjectStorage, member: Member::Seaweedfs };
    let outcome = async {
        let [owner, peer] = ["portfolio-files", "portfolio-files-archive"];
        let peers = [owner, peer];
        let (held, _) = case.started(&peers.map(|bucket| (bucket, CredentialKind::Key))).await?;
        let endpoint = format!("http://127.0.0.1:{}", case.port(&held)?);
        let key = kept(&held, owner, Generated::AccessKeyId)?;
        let peer_key = kept(&held, peer, Generated::AccessKeyId)?;
        let (share, iam) = clients(&endpoint, key, kept(&held, owner, Generated::SecretAccessKey)?);
        let (other, _) = clients(&endpoint, peer_key, kept(&held, peer, Generated::SecretAccessKey)?);
        let word = |generated| held.secrets.get(&generated).ok_or_else(|| io::Error::other(format!("no {generated} kept")));
        let (admin, directory) = clients(&endpoint, word(Generated::AccessKeyId)?, word(Generated::SecretAccessKey)?);
        let anonymous = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
        assert_eq!(anonymous.get(&endpoint).send().await?.status(), reqwest::StatusCode::FORBIDDEN, "the gateway refuses an unsigned bucket listing");
        let plan = async |wanted: &[(&str, BucketSpec)]| {
            shares::plan(ShareRequests::Seaweedfs(wanted.to_vec()), &docker, &case.project, &case.instance, &held, NonZero::<usize>::MIN).await.map_err(super::diagnostics)
        };
        let apply = async |wanted: &[(&str, BucketSpec)]| shares::apply(&docker, &case.project, &case.instance, &held, &plan(wanted).await?).await.map_err(super::diagnostics);
        let proxy = instance(ServiceKind::ReverseProxy);
        let routes = async |wanted: &[(Name, String)]| shares::plan(ShareRequests::Traefik(wanted), &docker, &case.project, &proxy, &held, NonZero::<usize>::MIN).await;
        let locked = BucketSpec { append_only: true, ..BucketSpec::default() };
        let private = [(owner, BucketSpec::default()), (peer, locked)];
        apply(&private).await?;
        assert_eq!(plan(&private).await?, SharePlan::Buckets(Vec::new()), "the live bucket and IAM observations converge");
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
        let forbidden = (403, Some("AccessDenied".to_owned()));
        assert_eq!(refusal(share.get_object().bucket(peer).key(object).send().await), forbidden, "a peer object's contents are outside this identity's grants");
        assert_eq!(refusal(put(&share, peer, b"foreign write").await), forbidden);
        assert_eq!(refusal(share.delete_bucket().bucket(owner).send().await), forbidden, "object access cannot delete the bucket");
        let forbidden_identity = refusal(iam.create_user().user_name("intruder").send().await);
        assert_matches!(forbidden_identity, (403, Some(code)) if matches!(code.as_str(), "AccessDenied" | "AccessDeniedException"));
        assert_eq!(get(&other, peer).await?.as_ref(), shop);

        let conditional = (412, Some("PreconditionFailed".to_owned()));
        assert_eq!(refusal(put(&share, owner, b"protected before routing").await), conditional);
        let unlocked = [(case.instance.clone(), owner.to_owned())];
        shares::apply(&docker, &case.project, &proxy, &held, &routes(&unlocked).await.map_err(super::diagnostics)?).await.map_err(super::diagnostics)?;
        let revised = b"portfolio contents after the route change";
        put(&share, owner, revised).await?;
        assert_eq!(get(&share, owner).await?.as_ref(), revised, "the live route permits an overwrite for the selected bucket");
        assert_eq!(refusal(put(&other, peer, b"locked despite the shared prefix").await), conditional);
        assert_eq!(get(&other, peer).await?.as_ref(), shop);
        assert_eq!(routes(&unlocked).await.map_err(super::diagnostics)?, SharePlan::Routers(None), "the file and the live Traefik router agree");
        shares::apply(&docker, &case.project, &proxy, &held, &routes(&[]).await.map_err(super::diagnostics)?).await.map_err(super::diagnostics)?;
        assert_eq!(refusal(put(&share, owner, b"protected again").await), conditional);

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
        assert_eq!(expiration().await?, [archived.clone()]);
        let declared = [(owner, BucketSpec { expiration_days: NonZero::new(11), ..BucketSpec::default() }), (peer, locked)];
        apply(&declared).await?;
        let mut effective = expiration().await?;
        effective.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(effective, [(String::new(), Some(11), ExpirationStatus::Enabled), archived.clone()]);

        apply(&[(peer, locked)]).await?;
        assert_eq!(keys(owner).await?, [(Some(key.expose_secret().to_owned()), Some(StatusType::Inactive))], "the same IAM key remains present and inactive");
        assert_eq!(keys(peer).await?, [(Some(peer_key.expose_secret().to_owned()), Some(StatusType::Active))]);
        assert_eq!(refusal(put(&share, owner, b"retired key write").await), (403, Some("InvalidAccessKeyId".to_owned())));
        assert_eq!(expiration().await?, [archived], "retirement leaves the independently configured lifecycle rule");
        assert_eq!(get(&admin, owner).await?.as_ref(), revised);
        assert_eq!(get(&other, peer).await?.as_ref(), shop);
        apply(&private).await?;
        assert_eq!(keys(owner).await?, before, "the original key is reactivated");
        assert_eq!(get(&share, owner).await?.as_ref(), revised);
        let restored = "restored.txt";
        let body = b"original credential";
        share.put_object().bucket(owner).key(restored).body(ByteStream::from_static(body)).send().await?;
        let written = admin.get_object().bucket(owner).key(restored).send().await?.body.collect().await?.into_bytes();
        assert_eq!(written.as_ref(), body);
        assert_eq!(routes(&[]).await.map_err(super::diagnostics)?, SharePlan::Routers(None));
        docker.api().stop_container(&case.project.container_name(&proxy), None).await?;
        let unseen = routes(&[]).await;
        assert_matches!(
            unseen.as_ref().err().map(|failures| failures.split_first()),
            Some((DriverError::Docker(DockerError::Engine(bollard::errors::Error::DockerResponseServerError { status_code: 409, .. })), [])),
            "the unchanged file cannot establish live route convergence when Traefik is stopped"
        );
        Ok::<_, Box<dyn Error>>(())
    }
    .await;
    let swept = cleanup.closed().await;
    outcome?;
    swept?;
    Ok(())
}
