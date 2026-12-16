use core::error::Error;
use core::num::NonZero;
use core::{assert_matches, iter};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::{env, io};

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::operation::get_object::GetObjectOutput;
use aws_sdk_s3::primitives::{ByteStream, ByteStreamError};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use bollard::query_parameters::{RemoveContainerOptions, RemoveVolumeOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use hyper::{Request, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use redis::aio::MultiplexedConnection;
use redis::{ConnectionAddr, ErrorKind, IntoConnectionInfo as _, RedisConnectionInfo, RedisError};
use secrecy::ExposeSecret as _;
use tokio::process::Command;
use zirbana_deployment::{DriverError, applied, apply_shares, plan_shares};
use zirbana_docker::{Docker, DockerError, Formed, ProjectObservation, belongs, changed, fronts, local, network, observe_daemon, observe_project, parts, project, published, ready};
use zirbana_document::seaweedfs::REGION;
use zirbana_document::{Category, Generated, Member, Name, Owner, Refusal, Routing, SYSTEM, ServiceMode, form, interface};
use zirbana_image::{Image, ImageError, acquire, select_acquisitions};
use zirbana_plan::{EngineHome, Front};
use zirbana_shares::seaweedfs::Action;
use zirbana_shares::traefik::fronted;
use zirbana_shares::valkey::{Access, Acl};
use zirbana_shares::{Call, Procedure, SharesError, Steps, Wanted};
use zirbana_state::{CredentialKind, CredentialRequest, Instance, ShareCredentials, StateError, assign_ports, draw_credentials, draw_secrets, update};

use crate::endpoint::guested;

#[path = "support/endpoint.rs"]
mod endpoint;

#[derive(Debug, thiserror::Error)]
enum Unstarted {
    #[error("drivers failed: {0:?}")]
    Drivers(NEVec<DriverError>),
    #[error("Docker failed: {0:?}")]
    Dockers(NEVec<DockerError>),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Store(#[from] StateError),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Shares(#[from] SharesError),
    #[error(transparent)]
    Refusal(#[from] Refusal),
    #[error(transparent)]
    Valkey(#[from] RedisError),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error(transparent)]
    Http(#[from] hyper::http::Error),
    #[error(transparent)]
    Sent(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    S3(#[from] Box<aws_sdk_s3::Error>),
    #[error(transparent)]
    Iam(#[from] Box<aws_sdk_iam::Error>),
    #[error(transparent)]
    Stream(#[from] ByteStreamError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<NEVec<DriverError>> for Unstarted {
    fn from(value: NEVec<DriverError>) -> Self { Self::Drivers(value) }
}

impl From<NEVec<DockerError>> for Unstarted {
    fn from(value: NEVec<DockerError>) -> Self { Self::Dockers(value) }
}

async fn cleared(docker: &Docker, backend: &Name, volumes_too: bool) -> Result<(), Unstarted> {
    fn gone<T>(call: Result<T, bollard::errors::Error>) -> Result<(), bollard::errors::Error> {
        match call {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(error),
        }
    }
    let project = project(backend, &Name::try_new("local")?);
    let ProjectObservation { containers: held, networks, listed, volumes } = observe_project(docker, &project, NonZero::<usize>::MIN).await?;
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let named = held.iter().filter_map(|container| container.name.clone()).chain(listed.into_iter().flat_map(|listed| listed.names.into_iter().flatten()));
    stream::iter(named).then(async |name| gone(docker.remove_container(name.trim_start_matches('/'), forced()).await)).try_collect::<()>().await?;
    futures::future::OptionFuture::from(volumes_too.then(async || {
        let owned = project.clone();
        let project = network(&project).name;
        stream::iter(networks.iter().filter(|bridge| belongs(bridge.labels.as_ref(), &owned)).filter_map(|bridge| bridge.name.as_deref()))
            .then(async |name| gone(docker.remove_network(name).await))
            .try_collect::<()>()
            .await?;
        stream::iter(volumes.iter().filter(|volume| volume.name.strip_prefix(&project).is_some_and(|rest| rest.starts_with('.'))))
            .then(async |volume| gone(docker.remove_volume(&volume.name, None::<RemoveVolumeOptions>).await))
            .try_collect::<()>()
            .await?;
        Ok::<(), bollard::errors::Error>(())
    }))
    .await
    .transpose()?;
    Ok(())
}

struct Case<'case> {
    docker: &'case Docker,
    folder: &'case Path,
    backend: Name,
    instance: Name,
    category: Category,
    member: Member,
}

impl Case<'_> {
    async fn started(&self, asks: &[(&str, CredentialKind)]) -> Result<(Instance, zirbana_docker::Wanted), Unstarted> {
        const BOUND: NonZero<usize> = NonZero::new(2).unwrap();
        let Self { docker, folder, backend, instance, category, member } = self;
        let project = project(backend, &Name::try_new("local")?);
        let seen = observe_project(docker, &project, BOUND).await?;
        let (names, publishing) = (seen.volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&seen.containers));
        let (proxy, fronting) = interface(Category::ReverseProxy).instance;
        let proxied = matches!(interface(*category).routing, Routing::Proxied).then(|| (zirbana_document::instance(proxy), proxy, fronting));
        let wanting = iter::chain([(instance.clone(), *category, *member)], proxied).collect::<Vec<_>>();
        let forms = wanting.iter().map(|(name, kind, held)| Ok((name.clone(), form(*kind, *held).ok_or_else(|| io::Error::other(format!("the catalog gives {held} no machine form")))?)));
        let forms = forms.collect::<Result<Vec<_>, io::Error>>()?;
        let volumes = forms.iter().map(|(name, _)| format!("zirbana.{backend}.local.{name}")).collect::<Vec<_>>();
        let (owned, drawing, asked) = (instance.clone(), forms.clone(), asks.iter().map(|&(spelling, holds)| (spelling.to_owned(), holds)).collect::<Vec<_>>());
        let (record, ()) = update(folder, backend, move |record| {
            let requests =
                iter::zip(&drawing, &volumes).map(|((name, stated), volume)| CredentialRequest { instance: name.clone(), volume: stated.volume().map(|_| volume.as_str()), secrets: stated.secrets() });
            let drawn = draw_secrets(record, &requests.collect::<Vec<_>>(), &names, UnwrapErr(SysRng)).map_err(StateError::Lost)?;
            let units = drawing.iter().map(|(name, stated)| {
                let secrets = drawn.instances.get(name).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other(format!("the store drew no record of {name}")))?;
                let services = stated.services(name, ServiceMode::Deployed, secrets).map_err(|missing| io::Error::other(format!("the store drew no secret {name} reads: {missing:?}")))?;
                Ok::<_, io::Error>(services.into_iter().map(|unit| (name, unit.port)).collect::<Vec<_>>())
            });
            let ports = units.collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<Vec<_>>();
            let asking = asked.iter().map(|(spelling, holds)| (spelling.as_str(), *holds));
            Ok((draw_credentials(&assign_ports(&drawn, ports, &publishing, &BTreeSet::new())?.0, &owned, asking, UnwrapErr(SysRng)), ()))
        })
        .await?;
        let daemon = observe_daemon(docker).await?;
        let pinned = wanting.iter().map(|(_, _, held)| Image::resolve(*held)).collect::<Vec<_>>();
        let formed = iter::zip(&wanting, iter::zip(&forms, &pinned)).map(|((name, kind, held), ((_, stated), pin))| {
            let kept = record.instances.get(name).ok_or_else(|| io::Error::other(format!("the store kept no record of {name}")))?;
            let services = stated.services(name, ServiceMode::Deployed, &kept.secrets).map_err(|missing| io::Error::other(format!("the store kept no secret {name} reads: {missing:?}")))?;
            Ok::<_, io::Error>(Formed { instance: name.clone(), image: pin.selector(), category: *kind, member: *held, services, ports: &kept.ports })
        });
        let formed = formed.collect::<Result<Vec<_>, _>>()?;
        let routed = fronts(&formed)?;
        let (flags, upload) = fronted(&routed.iter().map(|(name, port)| Front { name, port: *port }).collect::<Vec<_>>())?;
        let machines = parts(&project, formed, &[], &daemon, &flags, &upload)?;
        let gated = machines.iter().flatten().find(|wanted| wanted.name == self.container()).cloned().ok_or_else(|| io::Error::other("the parts hold no container of the instance"))?;
        let steps = zirbana_docker::planned(&project, &[], &machines, &seen)?;
        let applying =
            applied::<_, _, DriverError>(async |pulled| acquire(docker, &pulled).await, async |change| Box::pin(changed(docker, change)).await, BOUND, select_acquisitions(&steps, &pinned), steps);
        Box::pin(applying).await?;
        Ok((record.instances.get(instance).cloned().ok_or_else(|| io::Error::other("the store kept no record of the instance"))?, gated))
    }

    async fn plan(&self, held: &Instance, wanted: &[&str]) -> Result<Steps, Unstarted> {
        let (owner, none) = (Owner::App { app: "app:portfolio".parse()?, key: "share".parse()? }, BTreeSet::new());
        let wanted = wanted.iter().map(|spelling| Wanted { owner: &owner, spelling, extensions: &none, folder: None, replicas: 1, work: &[], lock: false }).collect::<Vec<_>>();
        let local = project(&self.backend, &Name::try_new("local")?);
        Ok(plan_shares(&Procedure::try_from(self.member)?, self.docker, &local, &self.instance, held, &wanted, NonZero::<usize>::MIN).await?)
    }

    async fn made(&self, held: &Instance, wanted: &[&str]) -> Result<Steps, Unstarted> {
        let steps = self.plan(held, wanted).await?;
        apply_shares(self.docker, &project(&self.backend, &Name::try_new("local")?), &self.instance, held, &steps).await?;
        Ok(steps)
    }

    fn container(&self) -> String { format!("zirbana.{}.local.{}", self.backend, self.instance) }
}

fn port_of(held: &Instance, port: u16) -> io::Result<u16> {
    NonZero::new(port).and_then(|container| held.ports.get(&container)).map(|loopback| loopback.get()).ok_or_else(|| io::Error::other(format!("no port kept for {port}")))
}

fn kept(held: &Instance, share: &str, word: Generated) -> io::Result<String> {
    let text = match (held.shares.get(share), word) {
        (Some(ShareCredentials::Login { password } | ShareCredentials::Migrated { password, migrator: _ }), Generated::Password) => Some(password),
        (Some(ShareCredentials::Key { id, secret: _ }), Generated::AccessKeyId) => Some(id),
        (Some(ShareCredentials::Key { id: _, secret }), Generated::SecretAccessKey) => Some(secret),
        (
            Some(ShareCredentials::Login { password: _ } | ShareCredentials::Migrated { password: _, migrator: _ }),
            Generated::AccessKeyId | Generated::SecretAccessKey | Generated::KeyEncryptionKey,
        )
        | (Some(ShareCredentials::Key { id: _, secret: _ }), Generated::Password | Generated::KeyEncryptionKey)
        | (None, Generated::Password | Generated::AccessKeyId | Generated::SecretAccessKey | Generated::KeyEncryptionKey) => None,
    };
    text.map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other(format!("no secret {word} of {share}")))
}

async fn login(port: u16, user: &str, password: &str) -> Result<MultiplexedConnection, RedisError> {
    let info = ConnectionAddr::Tcp("127.0.0.1".to_owned(), port).into_connection_info()?;
    let client = redis::Client::open(info.set_redis_settings(RedisConnectionInfo::default().set_username(user).set_password(password)))?;
    client.get_multiplexed_async_connection().await
}

#[expect(clippy::disallowed_methods, reason = "The engine's guest lives under the user's home, which no argument of a test carries")]
async fn engine() -> Result<(Docker, PathBuf), Unstarted> {
    let socket = guested().await?;
    let home = env::home_dir().ok_or_else(|| io::Error::other("no home holds the engine's folder"))?;
    let docker = local(SYSTEM, EngineHome::User(&home)).await?.ok_or_else(|| io::Error::other(format!("no Docker answers at `{}`", socket.display())))?;
    Ok((docker, socket))
}

async fn code(connection: &mut MultiplexedConnection, words: &[&str]) -> Result<Option<String>, RedisError> {
    let (name, arguments) = words.split_first().ok_or_else(|| RedisError::from(io::Error::other("no command")))?;
    match redis::cmd(name).arg(arguments).query_async::<redis::Value>(connection).await {
        Ok(_) => Ok(None),
        Err(refused) if refused.code().is_some() => Ok(refused.code().map(str::to_owned)),
        Err(failed) => Err(failed),
    }
}

async fn logged(port: u16, user: &str, password: &str) -> Result<bool, RedisError> {
    match login(port, user, password).await {
        Ok(_) => Ok(true),
        Err(refused) if refused.kind() == ErrorKind::AuthenticationFailed => Ok(false),
        Err(failed) => Err(failed),
    }
}

fn users(set: &[&str], off: &[&str]) -> Steps {
    let changes = set.iter().map(|&user| Acl { user: user.to_owned(), access: Access::Set }).chain(off.iter().map(|&user| Acl { user: user.to_owned(), access: Access::Off }));
    Steps::Users(changes.collect())
}

#[tokio::test]
async fn cache_users_hold_their_prefix_are_retired_and_set_again_and_every_carry_saves_them() -> Result<(), Box<dyn Error>> {
    let (docker, socket) = engine().await?;
    let (folder, host) = (tempfile::Builder::new().prefix("zirbana-trial-front-06-s8-cache-").tempdir()?, format!("unix://{}", socket.display()));
    let backend = Name::try_new("zirbana-trial-front-06-s8-cache")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("valkey-cache")?, category: Category::Cache, member: Member::Valkey };
    cleared(&docker, &backend, true).await?;
    let outcome = async {
        let (held, gated) = case.started(&[("portfolio_cache", CredentialKind::Login), ("shop_cache", CredentialKind::Login)]).await?;
        let (port, password) = (port_of(&held, 6379)?, kept(&held, "portfolio_cache", Generated::Password)?);
        let first = case.made(&held, &["portfolio_cache", "shop_cache"]).await?;
        let second = case.plan(&held, &["portfolio_cache", "shop_cache"]).await?;
        let mut user = login(port, "portfolio_cache", &password).await?;
        let commands =
            [&["SET", "portfolio_cache:a", "kept"][..], &["PUBLISH", "portfolio_cache:c", "x"], &["INFO", "replication"], &["SET", "shop_cache:a", "x"], &["CONFIG", "GET", "*"], &["FLUSHALL"]];
        let reached =
            stream::unfold((commands.into_iter(), &mut user), async |(mut pending, connection)| Some((code(connection, pending.next()?).await, (pending, connection)))).try_collect::<Vec<_>>().await?;
        let probe = async |wrong: Option<&str>| {
            let wrong = wrong.map(|text| format!("VALKEYCLI_AUTH={text}"));
            let mut exec = Command::new("docker");
            exec.env("DOCKER_HOST", &host).arg("exec").args(wrong.iter().flat_map(|variable| ["-e", variable.as_str()])).args([case.container().as_str(), "valkey-cli", "-e", "ping"]);
            exec.stdout(Stdio::null()).stderr(Stdio::null()).status().await.map(|status| status.code())
        };
        let (bare, authed) = (probe(Some("not-the-default-password")).await?, probe(None).await?);
        let admin = held.secrets.get(&Generated::Password).map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other("no default password"))?;
        docker.restart_container(&case.container(), None).await?;
        ready(&docker, &gated).await.map_err(Unstarted::Dockers)?;
        let restarted = logged(port, "portfolio_cache", &password).await?;
        let after_restart = case.plan(&held, &["portfolio_cache", "shop_cache"]).await?;
        let mut default = login(port, "default", &admin).await?;
        code(&mut default, &["SET", "portfolio_cache:a", "kept"]).await?;
        code(&mut default, &["ACL", "SETUSER", "portfolio_cache", ">not-the-records"]).await?;
        let stale = case.made(&held, &["portfolio_cache", "shop_cache"]).await?;
        let hand = logged(port, "portfolio_cache", "not-the-records").await?;
        let retire = case.made(&held, &["shop_cache"]).await?;
        let retired = logged(port, "portfolio_cache", &password).await?;
        let value = redis::cmd("GET").arg("portfolio_cache:a").query_async::<Option<String>>(&mut default).await?;
        let back = case.made(&held, &["portfolio_cache", "shop_cache"]).await?;
        let returned = logged(port, "portfolio_cache", &password).await?;
        let shop = kept(&held, "shop_cache", Generated::Password)?;
        let writable =
            async |mode: &str| Command::new("docker").env("DOCKER_HOST", &host).args(["exec", case.container().as_str(), "chmod", mode, "/data"]).status().await.map(|status| status.success());
        let retiring = case.plan(&held, &["portfolio_cache"]).await?;
        let sealed = writable("a-w").await?;
        let unsaved = apply_shares(case.docker, &project(&case.backend, &Name::try_new("local")?), &case.instance, &held, &retiring).await;
        let opened = writable("u+w").await?;
        let again = case.made(&held, &["portfolio_cache"]).await?;
        docker.restart_container(&case.container(), None).await?;
        ready(&docker, &gated).await.map_err(Unstarted::Dockers)?;
        let reloaded = logged(port, "shop_cache", &shop).await?;
        let saved = (retiring, (sealed, opened), unsaved, again, reloaded);
        Ok::<_, Unstarted>((first, second, reached, (bare, authed), (restarted, after_restart), (stale, hand), (retire, retired, value, back, returned), saved))
    }
    .await;
    let swept = cleared(&docker, &backend, true).await;
    let (first, second, reached, probes, restart, hand, lifecycle, saved) = outcome?;
    swept?;
    assert_eq!((first, second), (users(&["portfolio_cache", "shop_cache"], &[]), Steps::Users(Vec::new())), "two users made and saved, then nothing");
    let refused = Some("NOPERM".to_owned());
    assert_eq!(reached, [None, None, None, refused.clone(), refused.clone(), refused], "its prefix, its channels, and `INFO`, and no other key, admin, or dangerous command");
    assert_eq!(probes, (Some(1), Some(0)), "`valkey-cli -e ping` exits 1 under a wrong password and 0 under the default user's");
    assert_eq!(restart, (true, Steps::Users(Vec::new())), "Docker's restart keeps each saved user");
    assert_eq!(hand, (users(&["portfolio_cache"], &[]), false), "a hand-added password is stale, and `reset` drops it");
    assert_eq!(
        lifecycle,
        (users(&[], &["portfolio_cache"]), false, Some("kept".to_owned()), users(&["portfolio_cache"], &[]), true),
        "retired with its keys kept, and asked again logging in with its record's password"
    );
    let (retiring, writable, unsaved, again, reloaded) = saved;
    assert_matches!(
        &unsaved,
        Err(failures) if matches!(failures.split_first(), (DriverError::Shares(SharesError::Valkey { call: Call::Valkey { user, command: "ACL SAVE" }, source: _ }), []) if user == "default"),
        "a retire whose `ACL SAVE` failed on an unwritable `/data` fails naming the save"
    );
    assert_eq!(
        (retiring, writable, again, reloaded),
        (users(&[], &["shop_cache"]), (true, true), Steps::Users(Vec::new()), false),
        "that retire plans nothing again, and the empty carry saves it, so a restart keeps `shop_cache` off"
    );
    Ok(())
}

#[tokio::test]
async fn kept_datas_user_and_keys_outlive_a_restart_and_a_recreate_of_their_own_instance() -> Result<(), Box<dyn Error>> {
    let ((docker, _), folder) = (engine().await?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s8-kv-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-front-06-s8-kv")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("valkey-kv")?, category: Category::KeyValue, member: Member::Valkey };
    cleared(&docker, &backend, true).await?;
    let outcome = async {
        let (held, gated) = case.started(&[("portfolio_sessions", CredentialKind::Login)]).await?;
        let (port, password) = (port_of(&held, 6379)?, kept(&held, "portfolio_sessions", Generated::Password)?);
        let first = case.made(&held, &["portfolio_sessions"]).await?;
        let mut user = login(port, "portfolio_sessions", &password).await?;
        code(&mut user, &["SET", "portfolio_sessions:lock", "held"]).await?;
        docker.restart_container(&case.container(), None).await?;
        ready(&docker, &gated).await.map_err(Unstarted::Dockers)?;
        let mut after = login(port, "portfolio_sessions", &password).await?;
        let restarted = redis::cmd("GET").arg("portfolio_sessions:lock").query_async::<Option<String>>(&mut after).await?;
        cleared(&docker, &backend, false).await?;
        let (again, _) = case.started(&[("portfolio_sessions", CredentialKind::Login)]).await?;
        let lost = logged(port_of(&again, 6379)?, "portfolio_sessions", &password).await?;
        let remade = case.made(&again, &["portfolio_sessions"]).await?;
        let mut remade_user = login(port_of(&again, 6379)?, "portfolio_sessions", &password).await?;
        let recreated = redis::cmd("GET").arg("portfolio_sessions:lock").query_async::<Option<String>>(&mut remade_user).await?;
        Ok::<_, Unstarted>((first, restarted, lost, remade, recreated))
    }
    .await;
    let swept = cleared(&docker, &backend, true).await;
    let (first, restarted, lost, remade, recreated) = outcome?;
    swept?;
    let made = users(&["portfolio_sessions"], &[]);
    assert_eq!((first, restarted), (made.clone(), Some("held".to_owned())), "a kept data's user and its key across its instance's restart");
    assert_eq!((lost, remade, recreated), (false, made, Some("held".to_owned())), "a recreate loses the saved user, which the next plan makes again over kept keys");
    Ok(())
}

#[tokio::test]
async fn bucket_shares_reach_their_own_bucket_alone_are_retired_and_enabled_again() -> Result<(), Box<dyn Error>> {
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
    fn status<O, E, F>(answer: Result<O, SdkError<E, HttpResponse>>, failed: impl FnOnce(SdkError<E, HttpResponse>) -> F) -> Result<(u16, Option<O>), F> {
        match answer {
            Ok(output) => Ok((200, Some(output))),
            Err(SdkError::ServiceError(context)) => Ok((context.raw().status().as_u16(), None)),
            Err(other) => Err(failed(other)),
        }
    }
    fn s3<E>(failure: SdkError<E, HttpResponse>) -> Box<aws_sdk_s3::Error>
    where aws_sdk_s3::Error: From<SdkError<E, HttpResponse>> {
        Box::new(aws_sdk_s3::Error::from(failure))
    }
    async fn text(answer: Option<GetObjectOutput>) -> Result<String, ByteStreamError> {
        match answer {
            Some(output) => Ok(String::from_utf8_lossy(&output.body.collect().await?.into_bytes()).into_owned()),
            None => Ok(String::new()),
        }
    }
    let ((docker, _), folder) = (engine().await?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s8-bucket-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-front-06-s8-bucket")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("seaweedfs")?, category: Category::ObjectStorage, member: Member::Seaweedfs };
    cleared(&docker, &backend, true).await?;
    let outcome = async {
        let (held, _) = case.started(&[("portfolio-files", CredentialKind::Key), ("shop-files", CredentialKind::Key)]).await?;
        let endpoint = format!("http://127.0.0.1:{}", port_of(&held, 8333)?);
        let id = kept(&held, "portfolio-files", Generated::AccessKeyId)?;
        let (share, iam) = clients(&endpoint, &id, &kept(&held, "portfolio-files", Generated::SecretAccessKey)?);
        let word = |generated| held.secrets.get(&generated).map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other(format!("no {generated} kept")));
        let (admin, _) = clients(&endpoint, &word(Generated::AccessKeyId)?, &word(Generated::SecretAccessKey)?);
        let put = async |bucket: &str, object: &str| status(share.put_object().bucket(bucket).key(object).body(ByteStream::from_static(b"kept")).send().await, s3).map(|(code, _)| code);
        let plain = Client::builder(TokioExecutor::new()).build_http::<String>();
        let unsigned = plain.request(Request::get(&endpoint).body(String::new())?).await?.status().as_u16();
        let first = case.made(&held, &["portfolio-files", "shop-files"]).await?;
        let second = case.plan(&held, &["portfolio-files", "shop-files"]).await?;
        let own = put("portfolio-files", "a.txt").await?;
        let read = status(share.get_object().bucket("portfolio-files").key("a.txt").send().await, s3)?;
        let read = (read.0, text(read.1).await?);
        let other = put("shop-files", "a.txt").await?;
        let deleted = status(share.delete_bucket().bucket("portfolio-files").send().await, s3)?.0;
        let created = status(iam.create_user().user_name("intruder").send().await, |failure| Box::new(aws_sdk_iam::Error::from(failure)))?.0;
        let retire = case.made(&held, &["shop-files"]).await?;
        let retired = put("portfolio-files", "b.txt").await?;
        let objects = status(admin.get_object().bucket("portfolio-files").key("a.txt").send().await, s3)?;
        let objects = (objects.0, text(objects.1).await?);
        let back = case.made(&held, &["portfolio-files", "shop-files"]).await?;
        let enabled = put("portfolio-files", "c.txt").await?;
        Ok::<_, Unstarted>((unsigned, first, second, (own, read, other, deleted, created), (retire, retired, objects, back, enabled), id))
    }
    .await;
    let swept = cleared(&docker, &backend, true).await;
    let (unsigned, first, second, reach, lifecycle, identifier) = outcome?;
    swept?;
    let shares = ["portfolio-files", "shop-files"].map(str::to_owned);
    let made = shares.iter().flat_map(|share| {
        [
            Action::CreateBucket { bucket: share.clone() },
            Action::CreateUser { user: share.clone() },
            Action::CreateAccessKey { user: share.clone() },
            Action::PutUserPolicy { user: share.clone(), policy: zirbana_shares::seaweedfs::policy(share, false) },
        ]
    });
    assert_eq!(unsigned, StatusCode::FORBIDDEN.as_u16(), "an unsigned request is refused");
    assert_eq!((first, second), (Steps::Buckets(made.collect()), Steps::Buckets(Vec::new())), "each bucket before its identity, then nothing");
    let (own, (read, body), other, deleted, created) = reach;
    let (allowed, denied) = (StatusCode::OK.as_u16(), StatusCode::FORBIDDEN.as_u16());
    assert_eq!((own, read, body.as_str(), other, deleted, created), (allowed, allowed, "kept", denied, denied, denied), "its own bucket's objects alone");
    let (retire, retired, (kept_status, kept_body), back, enabled) = lifecycle;
    let (user, key) = ("portfolio-files".to_owned(), identifier);
    let calls = (
        Steps::Buckets(vec![Action::UpdateAccessKey { user: user.clone(), key: key.clone(), status: StatusType::Inactive }]),
        Steps::Buckets(vec![Action::UpdateAccessKey { user, key, status: StatusType::Active }]),
    );
    assert_eq!((retire, back), calls, "its record's key retired, then enabled again");
    assert_eq!((retired, kept_status, kept_body.as_str(), enabled), (denied, allowed, "kept", allowed), "an inactive key refused, its objects kept, and enabled again");
    Ok(())
}
