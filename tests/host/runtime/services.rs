use core::error::Error;
use core::num::NonZero;
use core::{assert_matches, iter};
use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::ByteStream;
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use bollard::models::ExecConfig;
use futures::{StreamExt, TryStreamExt, stream};
use hyper::{Request, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use redis::aio::MultiplexedConnection;
use redis::{ConnectionAddr, ErrorKind, IntoConnectionInfo, RedisConnectionInfo, RedisError};
use rstest::rstest;
use secrecy::ExposeSecret;
use zirbana_deployment::error::DriverError;
use zirbana_deployment::execution::apply_containers;
use zirbana_deployment::shares::{SharePlan, ShareRequests, apply_shares, plan_shares};
use zirbana_docker::container::{Formed, PartLifetime, fronts, parts, published};
use zirbana_docker::endpoint::{Docker, observe_daemon};
use zirbana_docker::error::DockerError;
use zirbana_docker::project::{Label, Project, name, project};
use zirbana_docker::readiness::ready;
use zirbana_docker::rollout::{changed, observe_project};
use zirbana_document::catalog::seaweedfs::REGION;
use zirbana_document::catalog::{Member, Routing, ServiceMode, form, interface, ports};
use zirbana_document::category::Category;
use zirbana_document::names::Name;
use zirbana_document::secret::Generated;
use zirbana_image::acquisition::{Image, acquire, select_acquisitions};
use zirbana_shares::error::{Call, SharesError};
use zirbana_shares::redis::{Access, Change};
use zirbana_shares::seaweedfs::{Action, BucketPolicy};
use zirbana_shares::traefik::fronted;
use zirbana_state::error::StateError;
use zirbana_state::file::update;
use zirbana_state::record::{CredentialKind, CredentialRequest, Instance, ShareCredentials, assign_ports, draw_credentials, draw_secrets};

use crate::support::cleanup::Cleanup;
use crate::support::endpoint::local_docker;
use crate::support::unique;

struct Case<'case> {
    docker: &'case Docker,
    folder: &'case Path,
    project: Project,
    backend: Name,
    instance: Name,
    category: Category,
    member: Member,
}

impl Case<'_> {
    async fn started(&self, asks: &[(&str, CredentialKind)]) -> Result<(Instance, zirbana_docker::container::Wanted), Box<dyn Error>> {
        const BOUND: NonZero<usize> = NonZero::new(2).unwrap();
        let Self { docker, folder, project, backend, instance, category, member } = self;
        let seen = observe_project(docker, project, BOUND).await.map_err(super::diagnostics)?;
        let (names, publishing) = (seen.volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&seen.containers));
        let front = matches!(interface(*category).routing, Routing::Proxied)
            .then(|| interface(Category::ReverseProxy).instance.ok_or_else(|| io::Error::other("the catalog has no reverse proxy instance")))
            .transpose()?
            .map(|(kind, member)| (zirbana_document::catalog::instance(kind), kind, member));
        let forms = iter::chain([(instance.clone(), *category, *member)], front)
            .map(|(instance, kind, member)| {
                let settings = form(kind, member).ok_or_else(|| io::Error::other(format!("the catalog gives {member} no {kind} machine form")))?;
                let volume = settings.volume().map(|_| name(project, &instance));
                Ok::<_, io::Error>((instance, kind, member, settings, volume))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (record, ()) = update(folder, backend, |record| {
            let requests =
                forms.iter().map(|(instance, _, _, settings, volume)| CredentialRequest { instance: instance.clone(), volume: volume.as_deref(), secrets: settings.secrets() }).collect::<Vec<_>>();
            let drawn = draw_secrets(record, &requests, &names, UnwrapErr(SysRng)).map_err(StateError::Lost)?;
            let ports = forms.iter().flat_map(|(instance, _, member, _, _)| ports(*member).iter().map(move |&port| (instance, port)));
            let (bound, _) = assign_ports(drawn, ports, &publishing, &BTreeSet::new())?;
            Ok((draw_credentials(bound, instance, asks.iter().copied(), UnwrapErr(SysRng)), ()))
        })
        .await?;
        let daemon = observe_daemon(docker).await?;
        let pinned = forms.iter().map(|(_, _, member, _, _)| Image::resolve(*member)).collect::<Vec<_>>();
        let formed = forms
            .into_iter()
            .zip(&pinned)
            .map(|((instance, category, member, settings, _), pin)| {
                let kept = record.instances.get(&instance).ok_or_else(|| io::Error::other(format!("the store kept no record of {instance}")))?;
                let services = settings.services(&instance, ServiceMode::Deployed, &kept.secrets).map_err(super::diagnostics)?;
                Ok::<_, io::Error>(Formed { instance, image: pin.selector(), category, member, services, ports: &kept.ports })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (flags, upload) = fronted(fronts(&formed)?.iter().map(|front| (&front.name, front.listen, front.upstream)))?;
        let machines = parts(project, formed, &[], &daemon, &flags, &upload, PartLifetime::Durable).map_err(super::diagnostics)?;
        let gated = machines.iter().flatten().find(|wanted| wanted.name == self.container()).cloned().ok_or_else(|| io::Error::other("the parts hold no container of the instance"))?;
        let steps = zirbana_docker::rollout::planned(project, &[], &machines, &seen)?;
        let applying = apply_containers::<_, _, DriverError>(
            async |pulled| acquire(docker, &pulled).await,
            async |change| Box::pin(changed(docker, change)).await,
            BOUND,
            select_acquisitions(&steps, &pinned),
            steps,
        );
        Box::pin(applying).await.map_err(super::diagnostics)?;
        Ok((record.instances.get(instance).cloned().ok_or_else(|| io::Error::other("the store kept no record of the instance"))?, gated))
    }

    async fn plan(&self, held: &Instance, wanted: &[&str]) -> Result<SharePlan, Box<dyn Error>> {
        let requested = match self.member {
            Member::Valkey | Member::Redis => ShareRequests::KeyValue(wanted.to_vec()),
            Member::Seaweedfs => ShareRequests::Seaweedfs(wanted.iter().map(|&name| (name, BucketPolicy::default())).collect()),
            member => return Err(SharesError::Unshared { member }.into()),
        };
        Ok(plan_shares(requested, self.docker, &self.project, &self.instance, held, NonZero::<usize>::MIN).await.map_err(super::diagnostics)?)
    }

    async fn made(&self, held: &Instance, wanted: &[&str]) -> Result<SharePlan, Box<dyn Error>> {
        let steps = self.plan(held, wanted).await?;
        apply_shares(self.docker, &self.project, &self.instance, held, &steps).await.map_err(super::diagnostics)?;
        Ok(steps)
    }

    fn container(&self) -> String { name(&self.project, &self.instance) }

    fn port(&self, held: &Instance) -> io::Result<u16> {
        let [port] = ports(self.member) else { return Err(io::Error::other(format!("{} must have one service listener", self.member))) };
        held.ports.get(port).map(|loopback| loopback.get()).ok_or_else(|| io::Error::other(format!("no port kept for {port}")))
    }

    async fn command(&self, words: &[&str], env: Option<Vec<String>>) -> Result<Vec<u8>, DockerError> {
        self.docker.output(&self.container(), ExecConfig { cmd: Some(words.iter().copied().map(str::to_owned).collect()), env, ..ExecConfig::default() }).await
    }
}

fn kept(held: &Instance, share: &str, word: Generated) -> io::Result<String> {
    let text = match (held.shares.get(share), word) {
        (Some(ShareCredentials::Login { password } | ShareCredentials::Migrated { password, .. }), Generated::Password) => Some(password),
        (Some(ShareCredentials::Key { id, .. }), Generated::AccessKeyId) => Some(id),
        (Some(ShareCredentials::Key { secret, .. }), Generated::SecretAccessKey) => Some(secret),
        _ => None,
    };
    text.map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other(format!("no secret {word} of {share}")))
}

async fn login(port: u16, user: &str, password: &str) -> Result<MultiplexedConnection, RedisError> {
    let info = ConnectionAddr::Tcp("127.0.0.1".to_owned(), port).into_connection_info()?;
    let client = redis::Client::open(info.set_redis_settings(RedisConnectionInfo::default().set_username(user).set_password(password)))?;
    client.get_multiplexed_async_connection().await
}

async fn logged(port: u16, user: &str, password: &str) -> Result<bool, RedisError> {
    match login(port, user, password).await {
        Ok(_) => Ok(true),
        Err(refused) if refused.kind() == ErrorKind::AuthenticationFailed => Ok(false),
        Err(failed) => Err(failed),
    }
}

fn users(set: &[&str], off: &[&str]) -> SharePlan {
    let changes = set.iter().map(|&user| Change { user: user.to_owned(), access: Access::Set }).chain(off.iter().map(|&user| Change { user: user.to_owned(), access: Access::Delete }));
    SharePlan::Users(changes.collect())
}

#[rstest]
#[case::redis(Member::Redis, "redis-cli", "REDISCLI_AUTH")]
#[case::valkey(Member::Valkey, "valkey-cli", "VALKEYCLI_AUTH")]
#[tokio::test]
async fn cache_grants_survive_a_failed_acl_save_and_retry(#[case] member: Member, #[case] program: &str, #[case] auth: &str) -> Result<(), Box<dyn Error>> {
    let (docker, folder) = (local_docker().await?, tempfile::tempdir()?);
    let backend = Name::try_new(unique("host-cache"))?;
    let project = project(&backend, &Name::try_new("local")?);
    let cleanup = Cleanup::labelled(&docker, Label::Project, project.to_string(), None);
    let case = Case { docker: &docker, folder: folder.path(), backend, project, instance: Name::try_new("cache")?, category: Category::Cache, member };
    let outcome = async {
        let [owner, peer] = ["portfolio_cache", "shop_cache"];
        let both = [owner, peer];
        let (held, gated) = case.started(&[(owner, CredentialKind::Login), (peer, CredentialKind::Login)]).await?;
        let port = case.port(&held)?;
        let password = kept(&held, owner, Generated::Password)?;
        let peer_password = kept(&held, peer, Generated::Password)?;
        let first = case.made(&held, &both).await?;
        assert_eq!(first, users(&both, &[]));
        assert_eq!(case.plan(&held, &both).await?, SharePlan::Users(Vec::new()));

        let own_key = format!("{owner}:a");
        let peer_key = format!("{peer}:a");
        let mut user = login(port, owner, &password).await?;
        let mut other = login(port, peer, &peer_password).await?;
        let make = |key: &str, value: &str| {
            let mut command = redis::cmd("SET");
            command.arg(key).arg(value);
            command
        };
        assert_eq!(make(&own_key, "kept").query_async::<String>(&mut user).await?, "OK");
        assert_eq!(make(&peer_key, "peer").query_async::<String>(&mut other).await?, "OK");
        assert_eq!(redis::cmd("PUBLISH").arg(format!("{owner}:events")).arg("notice").query_async::<u64>(&mut user).await?, 0);
        let replication = redis::cmd("INFO").arg("replication").query_async::<String>(&mut user).await?;
        assert!(replication.lines().any(|line| line == "role:master"), "the share may read replication information");
        let denied = [vec!["GET", &peer_key], vec!["SET", &peer_key, "changed"], vec!["PUBLISH", "shop_cache:events", "notice"], vec!["CONFIG", "GET", "appendonly"], vec!["FLUSHALL"]];
        let refused = stream::iter(denied)
            .then(async |words| {
                let (command, arguments) = words.split_first().ok_or_else(|| io::Error::other("empty command"))?;
                let mut connection = user.clone();
                let response = redis::cmd(command).arg(arguments).query_async::<redis::Value>(&mut connection).await;
                Ok::<_, io::Error>(response.err().and_then(|error| error.code().map(str::to_owned)))
            })
            .try_collect::<Vec<_>>()
            .await?;
        assert_eq!(refused, vec![Some("NOPERM".to_owned()); 5], "{member} refused cross-share and administrative operations");
        assert_eq!(redis::cmd("GET").arg(&peer_key).query_async::<String>(&mut other).await?, "peer", "a denied write or flush preserves the peer's data");

        let probe = [program, "-e", "ping"];
        assert_matches!(case.command(&probe, Some(vec![format!("{auth}=wrong")])).await, Err(DockerError::Exited { status: 1, .. }));
        assert_eq!(str::from_utf8(&case.command(&probe, None).await?)?.trim(), "PONG");
        let admin = held.secrets.get(&Generated::Password).ok_or_else(|| io::Error::other("the cache has no administrator credential"))?.expose_secret();
        let restart = async || {
            docker.restart_container(&case.container(), None).await?;
            ready(&docker, &gated).await.map_err(super::diagnostics)?;
            Ok::<_, Box<dyn Error>>(())
        };
        restart().await?;
        assert_eq!(case.plan(&held, &both).await?, SharePlan::Users(Vec::new()), "the native ACL file restores both grants after restart");
        assert!(logged(port, owner, &password).await?);
        let mut default = login(port, "default", admin).await?;
        assert_eq!(make(&own_key, "kept").query_async::<String>(&mut default).await?, "OK");
        let edited = "temporary-acl-password";
        assert_eq!(redis::cmd("ACL").arg("SETUSER").arg(owner).arg(format!(">{edited}")).query_async::<String>(&mut default).await?, "OK");
        assert!(logged(port, owner, edited).await?, "the handwritten password worked before repair");
        assert_eq!(case.made(&held, &both).await?, users(&[owner], &[]));
        assert_eq!((logged(port, owner, edited).await?, logged(port, owner, &password).await?), (false, true));

        assert_eq!(case.made(&held, &[peer]).await?, users(&[], &[owner]));
        assert!(!logged(port, owner, &password).await?);
        assert_eq!(case.made(&held, &both).await?, users(&[owner], &[]));
        let mut returned = login(port, owner, &password).await?;
        assert_eq!(redis::cmd("GET").arg(&own_key).query_async::<String>(&mut returned).await?, "kept", "retiring a user preserves its keyspace");

        let retiring = case.plan(&held, &[owner]).await?;
        assert_eq!(retiring, users(&[], &[peer]));
        case.command(&["chmod", "a-w", "/data"], None).await?;
        let unsaved = apply_shares(&docker, &case.project, &case.instance, &held, &retiring).await;
        case.command(&["chmod", "u+w", "/data"], None).await?;
        let failed = unsaved.as_ref().err().map(|failures| failures.split_first());
        assert_matches!(
            failed,
            Some((DriverError::Shares(SharesError::Redis { call: Call::Redis { user, command: "ACL SAVE" }, source }), []))
                if user == "default" && source.code() == Some("ERR"),
            "a retirement reports the native ACL SAVE failure",
        );
        assert!(!logged(port, peer, &peer_password).await?, "the in-memory retirement already took effect");
        let acl = case.command(&["cat", "/data/users.acl"], None).await?;
        let saved_peer = format!("user {peer} ");
        assert!(str::from_utf8(&acl)?.lines().any(|line| line.starts_with(&saved_peer)), "the failed save leaves the former peer access on disk");
        assert_eq!(case.made(&held, &[owner]).await?, SharePlan::Users(Vec::new()), "a retry saves the current ACL even when no further changes are needed");
        restart().await?;
        assert_eq!((logged(port, peer, &peer_password).await?, logged(port, owner, &password).await?), (false, true));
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
    let case = Case { docker: &docker, folder: folder.path(), backend, project, instance: Name::try_new("sessions")?, category: Category::KeyValue, member };
    let outcome = async {
        let user = "portfolio_sessions";
        let key = format!("{user}:lock");
        let requests = [(user, CredentialKind::Login)];
        let (held, gated) = case.started(&requests).await?;
        let port = case.port(&held)?;
        let password = kept(&held, user, Generated::Password)?;
        let container = case.container();
        assert_eq!(case.made(&held, &[user]).await?, users(&[user], &[]));
        let inspect = async || {
            let observed = docker.inspect_container(&container, None).await?;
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
        let mut writer = login(port, user, &password).await?;
        assert_eq!(redis::cmd("SET").arg(&key).arg("held").query_async::<String>(&mut writer).await?, "OK");
        assert_eq!(redis::cmd("WAITAOF").arg((1, 0, 5000)).query_async::<(u64, u64)>(&mut writer).await?, (1, 0), "{member} acknowledges the write on its local append-only file");
        drop(writer);
        docker.restart_container(&container, None).await?;
        ready(&docker, &gated).await.map_err(super::diagnostics)?;
        assert_eq!(inspect().await?, previous);
        let mut after = login(port, user, &password).await?;
        assert_eq!(redis::cmd("GET").arg(&key).query_async::<String>(&mut after).await?, "held");
        zirbana_docker::rollout::discarded(&docker, &container).await?;
        let (again, _) = case.started(&requests).await?;
        let replacement = inspect().await?;
        assert_ne!(replacement.0, previous.0);
        assert_eq!((case.port(&again)?, replacement.1), (port, previous.1), "recreating the instance retains its port and data volume");
        let mut restored = login(port, user, &password).await?;
        assert_eq!(redis::cmd("GET").arg(&key).query_async::<String>(&mut restored).await?, "held");
        assert_eq!(case.plan(&again, &[user]).await?, SharePlan::Users(Vec::new()), "the replacement restored the saved user without reconciliation");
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
    fn clients(endpoint: &str, id: &str, secret: &str) -> (aws_sdk_s3::Client, aws_sdk_iam::Client) {
        let shared = SdkConfig::builder()
            .http_client(aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https())
            .region(Region::from_static(REGION))
            .endpoint_url(endpoint)
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new(id, secret, None, None, env!("CARGO_PKG_NAME"))))
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .retry_config(RetryConfig::disabled())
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
    let case = Case { docker: &docker, folder: folder.path(), backend, project, instance: Name::try_new("seaweedfs")?, category: Category::ObjectStorage, member: Member::Seaweedfs };
    let outcome = async {
        let [owner, peer] = ["portfolio-files", "shop-files"];
        let declared = [owner, peer];
        let (held, _) = case.started(&declared.map(|bucket| (bucket, CredentialKind::Key))).await?;
        let endpoint = format!("http://127.0.0.1:{}", case.port(&held)?);
        let key = kept(&held, owner, Generated::AccessKeyId)?;
        let peer_key = kept(&held, peer, Generated::AccessKeyId)?;
        let (share, iam) = clients(&endpoint, &key, &kept(&held, owner, Generated::SecretAccessKey)?);
        let (other, _) = clients(&endpoint, &peer_key, &kept(&held, peer, Generated::SecretAccessKey)?);
        let word = |generated| held.secrets.get(&generated).map(ExposeSecret::expose_secret).ok_or_else(|| io::Error::other(format!("no {generated} kept")));
        let (admin, directory) = clients(&endpoint, word(Generated::AccessKeyId)?, word(Generated::SecretAccessKey)?);
        let unsigned = Client::builder(TokioExecutor::new()).build_http::<String>().request(Request::get(&endpoint).body(String::new())?).await?;
        assert_eq!(unsigned.status(), StatusCode::FORBIDDEN, "the gateway refuses an unsigned bucket listing");

        case.made(&held, &declared).await?;
        assert_eq!(case.plan(&held, &declared).await?, SharePlan::Buckets(Vec::new()), "each bucket and its user converge together");
        let keys = async |user: &str| {
            let listing = directory.list_access_keys().user_name(user).send().await?;
            Ok::<_, Box<dyn Error>>(listing.access_key_metadata().iter().map(|metadata| (metadata.access_key_id().map(str::to_owned), metadata.status().cloned())).collect::<Vec<_>>())
        };
        let before = keys(owner).await?;
        assert_eq!(before, [(Some(key.clone()), Some(StatusType::Active))]);

        let object = "a.txt";
        let expected = b"original portfolio contents";
        share.put_object().bucket(owner).key(object).body(ByteStream::from_static(expected)).send().await?;
        other.put_object().bucket(peer).key(object).body(ByteStream::from_static(b"independent shop contents")).send().await?;
        let own = share.get_object().bucket(owner).key(object).send().await?;
        assert_eq!(own.body.collect().await?.into_bytes().as_ref(), expected);
        let forbidden = (StatusCode::FORBIDDEN.as_u16(), Some("AccessDenied".to_owned()));
        assert_eq!(refusal(share.get_object().bucket(peer).key(object).send().await), forbidden, "a peer object's contents are outside this identity's grants");
        assert_eq!(refusal(share.put_object().bucket(peer).key(object).body(ByteStream::from_static(b"foreign write")).send().await), forbidden);
        assert_eq!(refusal(share.delete_bucket().bucket(owner).send().await), forbidden, "object access cannot delete the bucket");
        let forbidden_identity = refusal(iam.create_user().user_name("intruder").send().await);
        assert_matches!(forbidden_identity, (403, Some(code)) if matches!(code.as_str(), "AccessDenied" | "AccessDeniedException"));
        let peer_read = other.get_object().bucket(peer).key(object).send().await?;
        assert_eq!(peer_read.body.collect().await?.into_bytes().as_ref(), b"independent shop contents");

        let modify = |status| SharePlan::Buckets(vec![Action::UpdateAccessKey { user: owner.to_owned(), key: key.clone(), status }]);
        assert_eq!(case.made(&held, &[peer]).await?, modify(StatusType::Inactive));
        assert_eq!(keys(owner).await?, [(Some(key.clone()), Some(StatusType::Inactive))], "the same IAM key remains present and inactive");
        assert_eq!(keys(peer).await?, [(Some(peer_key), Some(StatusType::Active))]);
        assert_eq!(
            refusal(share.put_object().bucket(owner).key(object).body(ByteStream::from_static(b"retired key write")).send().await),
            (403, Some("InvalidAccessKeyId".to_owned())),
            "SeaweedFS rejects the inactive access key before authorizing the write"
        );
        let preserved = admin.get_object().bucket(owner).key(object).send().await?;
        assert_eq!(preserved.body.collect().await?.into_bytes().as_ref(), expected);
        assert_eq!(case.made(&held, &declared).await?, modify(StatusType::Active));
        assert_eq!(keys(owner).await?, before, "the original key is reactivated");
        let restored = share.get_object().bucket(owner).key(object).send().await?;
        assert_eq!(restored.body.collect().await?.into_bytes().as_ref(), expected);
        share.put_object().bucket(owner).key("restored.txt").body(ByteStream::from_static(b"original credential")).send().await?;
        Ok::<_, Box<dyn Error>>(())
    }
    .await;
    let swept = cleanup.closed().await;
    outcome?;
    swept?;
    Ok(())
}
