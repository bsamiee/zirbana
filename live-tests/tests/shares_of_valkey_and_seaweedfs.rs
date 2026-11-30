use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, slice};
use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::process::Stdio;

use bollard::query_parameters::{RemoveContainerOptions, RemoveVolumeOptions};
use http_body_util::BodyExt as _;
use hyper::{Request, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use redis::aio::MultiplexedConnection;
use redis::{ConnectionAddr, ErrorKind, IntoConnectionInfo as _, RedisConnectionInfo, RedisError};
use rusty_s3::{Bucket, Credentials, Method, S3Action as _, UrlStyle, signing};
use secrecy::ExposeSecret as _;
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_document::seaweedfs::REGION;
use zirbana_document::{Category, Generated, Member, Name, Owner, Refusal, ServiceMode, form};
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::{Docker, changed, daemon, observed, reached};
use zirbana_drivers::share::{carried, planned};
use zirbana_executor::applied;
use zirbana_planner::PlannerError;
use zirbana_planner::docker::{Formed, Observed, network, parts, project, published};
use zirbana_shares::seaweedfs::{Action, Status};
use zirbana_shares::valkey::{Access, Acl};
use zirbana_shares::{Call, Procedure, SharesError, Steps, Wanted};
use zirbana_state::{CredentialKind, CredentialRequest, Instance, ShareCredentials, StateError, drawn, ported, shared, updated};

use crate::endpoint::guested;

#[path = "support/endpoint.rs"]
mod endpoint;

#[derive(Debug, thiserror::Error)]
enum Unstarted {
    #[error("drivers failed: {0:?}")]
    Drivers(NEVec<DriverError>),
    #[error("planning failed: {0:?}")]
    Plans(NEVec<PlannerError>),
    #[error(transparent)]
    Plan(#[from] PlannerError),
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
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Http(#[from] hyper::http::Error),
    #[error(transparent)]
    Sent(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<NEVec<DriverError>> for Unstarted {
    fn from(value: NEVec<DriverError>) -> Self { Self::Drivers(value) }
}

impl From<NEVec<PlannerError>> for Unstarted {
    fn from(value: NEVec<PlannerError>) -> Self { Self::Plans(value) }
}

async fn cleared(docker: &Docker, backend: &Name, volumes_too: bool) -> Result<(), Unstarted> {
    fn gone<T>(call: Result<T, bollard::errors::Error>) -> Result<(), bollard::errors::Error> {
        match call {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(error),
        }
    }
    let project = project(backend, &Name::try_new("local")?);
    let Observed { containers: held, networks, listed, volumes } = observed(docker, &project, NonZero::<usize>::MIN).await?;
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let named = held.iter().filter_map(|container| container.name.clone()).chain(listed.into_iter().flat_map(|listed| listed.names.into_iter().flatten()));
    for name in named {
        gone(docker.remove_container(name.trim_start_matches('/'), forced()).await)?;
    }
    if volumes_too {
        let project = network(&project).name;
        for name in networks.iter().filter_map(|bridge| bridge.name.as_deref()).filter(|name| *name == project) {
            gone(docker.remove_network(name).await)?;
        }
        for volume in volumes.iter().filter(|volume| volume.name.strip_prefix(project.as_str()).is_some_and(|rest| rest.starts_with('.'))) {
            gone(docker.remove_volume(&volume.name, None::<RemoveVolumeOptions>).await)?;
        }
    }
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
    async fn started(&self, asks: &[(&str, CredentialKind)]) -> Result<Instance, Unstarted> {
        const BOUND: NonZero<usize> = NonZero::new(2).unwrap();
        let Self { docker, folder, backend, instance, category, member } = self;
        let project = project(backend, &Name::try_new("local")?);
        let seen = observed(docker, &project, BOUND).await?;
        let (names, publishing) = (seen.volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&seen.containers));
        let stated = form(*category, *member).ok_or_else(|| io::Error::other("the catalog gives this member no machine form"))?;
        let (owned, volume, member) = (instance.clone(), format!("zirbana.{backend}.local.{instance}"), *member);
        let asked = asks.iter().map(|(spelling, holds)| ((*spelling).to_owned(), *holds)).collect::<Vec<_>>();
        let (record, ()) = updated(folder, backend, move |record| {
            let drawn =
                drawn(record, &[CredentialRequest { instance: owned.clone(), volume: Some(volume.as_str()), secrets: stated.secrets() }], &names, UnwrapErr(SysRng)).map_err(StateError::Lost)?;
            let secrets = drawn.instances.get(&owned).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other("the store drew no record of the instance"))?;
            let units = stated.services(&owned, ServiceMode::Deployed, secrets).map_err(|missing| io::Error::other(format!("the store drew no secret the member reads: {missing:?}")))?;
            let ports = units.iter().map(|unit| (&owned, unit.port)).collect::<Vec<_>>();
            let asking = asked.iter().map(|(spelling, holds)| (spelling.as_str(), *holds));
            Ok((shared(&ported(&drawn, ports, &publishing, &BTreeSet::new())?.0, &owned, asking, UnwrapErr(SysRng)), ()))
        })
        .await?;
        let kept = record.instances.get(instance).cloned().ok_or_else(|| io::Error::other("the store kept no record of the instance"))?;
        let formed = stated.services(instance, ServiceMode::Deployed, &kept.secrets).map_err(|missing| io::Error::other(format!("the store kept no secret the member reads: {missing:?}")))?;
        let part = parts(&project, vec![Formed { instance: instance.clone(), category: *category, member, services: formed, ports: &kept.ports }], &[], &daemon(docker).await?)?
            .into_iter()
            .next()
            .ok_or_else(|| io::Error::other("`parts` gave no machine of the one part"))?;
        let steps = zirbana_planner::docker::planned(&project, &[], slice::from_ref(&part), &seen)?;
        Box::pin(applied(async |change| Box::pin(changed(docker, change)).await, BOUND, steps)).await?;
        Ok(kept)
    }

    async fn plan(&self, held: &Instance, wanted: &[&str]) -> Result<Steps, Unstarted> {
        let (owner, none) = (Owner::App { app: "app:portfolio".parse()?, key: "share".parse()? }, BTreeSet::new());
        let wanted = wanted.iter().map(|spelling| Wanted { owner: &owner, spelling, extensions: &none, folder: None, replicas: 1, work: &[], lock: false }).collect::<Vec<_>>();
        let local = project(&self.backend, &Name::try_new("local")?);
        Ok(planned(&Procedure::try_from(self.member)?, self.docker, &local, &self.instance, held, &wanted, NonZero::<usize>::MIN).await?)
    }

    async fn made(&self, held: &Instance, wanted: &[&str]) -> Result<Steps, Unstarted> {
        let steps = self.plan(held, wanted).await?;
        carried(self.docker, &project(&self.backend, &Name::try_new("local")?), &self.instance, held, &steps).await?;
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
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match client.get_multiplexed_async_connection().await {
            Err(failed) if failed.is_io_error() && Instant::now() < deadline => time::sleep(Duration::from_millis(250)).await,
            reached => break reached,
        }
    }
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
    let changes = set.iter().map(|user| Acl { user: (*user).to_owned(), access: Access::Set }).chain(off.iter().map(|user| Acl { user: (*user).to_owned(), access: Access::Off }));
    Steps::Users(changes.collect())
}

#[tokio::test]
async fn cache_users_hold_their_prefix_are_retired_and_set_again_and_every_carry_saves_them() -> Result<(), Box<dyn Error>> {
    let socket = guested().await?;
    let (docker, folder, host) = (reached(&socket)?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s8-cache-").tempdir()?, format!("unix://{}", socket.display()));
    let backend = Name::try_new("zirbana-trial-front-06-s8-cache")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("valkey-cache")?, category: Category::Cache, member: Member::Valkey };
    cleared(&docker, &backend, true).await?;
    let outcome = async {
        let held = case.started(&[("portfolio_cache", CredentialKind::Login), ("shop_cache", CredentialKind::Login)]).await?;
        let (port, password) = (port_of(&held, 6379)?, kept(&held, "portfolio_cache", Generated::Password)?);
        let first = case.made(&held, &["portfolio_cache", "shop_cache"]).await?;
        let second = case.plan(&held, &["portfolio_cache", "shop_cache"]).await?;
        let mut user = login(port, "portfolio_cache", &password).await?;
        let mut reached = Vec::new();
        for words in
            [&["SET", "portfolio_cache:a", "kept"][..], &["PUBLISH", "portfolio_cache:c", "x"], &["INFO", "replication"], &["SET", "shop_cache:a", "x"], &["CONFIG", "GET", "*"], &["FLUSHALL"]]
        {
            reached.push(code(&mut user, words).await?);
        }
        let probe = async |wrong: Option<&str>| {
            let wrong = wrong.map(|text| format!("VALKEYCLI_AUTH={text}"));
            let mut exec = Command::new("docker");
            exec.env("DOCKER_HOST", &host).arg("exec").args(wrong.iter().flat_map(|variable| ["-e", variable.as_str()])).args([case.container().as_str(), "valkey-cli", "-e", "ping"]);
            exec.stdout(Stdio::null()).stderr(Stdio::null()).status().await.map(|status| status.code())
        };
        let (bare, authed) = (probe(Some("not-the-default-password")).await?, probe(None).await?);
        let admin = held.secrets.get(&Generated::Password).map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other("no default password"))?;
        docker.restart_container(&case.container(), None).await?;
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
        let unsaved = carried(case.docker, &project(&case.backend, &Name::try_new("local")?), &case.instance, &held, &retiring).await;
        let opened = writable("u+w").await?;
        let again = case.made(&held, &["portfolio_cache"]).await?;
        docker.restart_container(&case.container(), None).await?;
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
    let (docker, folder) = (reached(&guested().await?)?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s8-kv-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-front-06-s8-kv")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("valkey-kv")?, category: Category::KeyValue, member: Member::Valkey };
    cleared(&docker, &backend, true).await?;
    let outcome = async {
        let held = case.started(&[("portfolio_sessions", CredentialKind::Login)]).await?;
        let (port, password) = (port_of(&held, 6379)?, kept(&held, "portfolio_sessions", Generated::Password)?);
        let first = case.made(&held, &["portfolio_sessions"]).await?;
        let mut user = login(port, "portfolio_sessions", &password).await?;
        code(&mut user, &["SET", "portfolio_sessions:lock", "held"]).await?;
        docker.restart_container(&case.container(), None).await?;
        let mut after = login(port, "portfolio_sessions", &password).await?;
        let restarted = redis::cmd("GET").arg("portfolio_sessions:lock").query_async::<Option<String>>(&mut after).await?;
        cleared(&docker, &backend, false).await?;
        let again = case.started(&[("portfolio_sessions", CredentialKind::Login)]).await?;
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
    async fn sent(client: &Client<HttpConnector, String>, method: Method, url: &str, headers: &[(&str, &str)], body: &str) -> Result<(StatusCode, String), Unstarted> {
        let request = headers.iter().fold(Request::builder().method(method.to_str()).uri(url), |request, &(name, value)| request.header(name, value));
        let answer = client.request(request.body(body.to_owned())?).await?;
        let status = answer.status();
        Ok((status, String::from_utf8_lossy(&answer.into_body().collect().await?.to_bytes()).into_owned()))
    }
    const EXPIRES: Duration = Duration::from_secs(60);
    let (docker, folder) = (reached(&guested().await?)?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s8-bucket-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-front-06-s8-bucket")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("seaweedfs")?, category: Category::ObjectStorage, member: Member::Seaweedfs };
    cleared(&docker, &backend, true).await?;
    let outcome = async {
        let held = case.started(&[("portfolio-files", CredentialKind::Key), ("shop-files", CredentialKind::Key)]).await?;
        let endpoint = format!("http://127.0.0.1:{}/", port_of(&held, 8333)?).parse::<url::Url>().map_err(io::Error::other)?;
        let client = Client::builder(TokioExecutor::new()).build_http::<String>();
        let bucket = |name: &str| Bucket::new(endpoint.clone(), UrlStyle::Path, name.to_owned(), REGION).map_err(io::Error::other);
        let share = Credentials::new(kept(&held, "portfolio-files", Generated::AccessKeyId)?, kept(&held, "portfolio-files", Generated::SecretAccessKey)?);
        let put = async |name: &str, object: &str, key: &Credentials| sent(&client, Method::Put, bucket(name)?.put_object(Some(key), object).sign(EXPIRES).as_str(), &[], "kept").await;
        let unsigned = sent(&client, Method::Get, endpoint.as_str(), &[], "").await?.0;
        let first = case.made(&held, &["portfolio-files", "shop-files"]).await?;
        let second = case.plan(&held, &["portfolio-files", "shop-files"]).await?;
        let own = put("portfolio-files", "a.txt", &share).await?.0;
        let read = sent(&client, Method::Get, bucket("portfolio-files")?.get_object(Some(&share), "a.txt").sign(EXPIRES).as_str(), &[], "").await?;
        let other = put("shop-files", "a.txt", &share).await?.0;
        let deleted = sent(&client, Method::Delete, bucket("portfolio-files")?.delete_bucket(&share).sign(EXPIRES).as_str(), &[], "").await?.0;
        let form = [("content-type", "application/x-www-form-urlencoded")];
        let iam = |key: &Credentials| signing::sign(&jiff::Timestamp::now(), Method::Post, endpoint.clone(), key.key(), key.secret(), None, REGION, 60, [].into_iter(), form.into_iter());
        let created = sent(&client, Method::Post, iam(&share).as_str(), &form, "Action=CreateUser&Version=2010-05-08&UserName=intruder").await?.0;
        let retire = case.made(&held, &["shop-files"]).await?;
        let retired = put("portfolio-files", "b.txt", &share).await?.0;
        let admin = Credentials::new(
            held.secrets.get(&Generated::AccessKeyId).map_or_default(|text| text.expose_secret().to_owned()),
            held.secrets.get(&Generated::SecretAccessKey).map_or_default(|text| text.expose_secret().to_owned()),
        );
        let objects = sent(&client, Method::Get, bucket("portfolio-files")?.get_object(Some(&admin), "a.txt").sign(EXPIRES).as_str(), &[], "").await?;
        let back = case.made(&held, &["portfolio-files", "shop-files"]).await?;
        let enabled = put("portfolio-files", "c.txt", &share).await?.0;
        Ok::<_, Unstarted>((unsigned, first, second, (own, read, other, deleted, created), (retire, retired, objects, back, enabled), share.key().to_owned()))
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
    assert_eq!(unsigned, StatusCode::FORBIDDEN, "an unsigned request is refused");
    assert_eq!((first, second), (Steps::Buckets(made.collect()), Steps::Buckets(Vec::new())), "each bucket before its identity, then nothing");
    let (own, (read, body), other, deleted, created) = reach;
    let denied = StatusCode::FORBIDDEN;
    assert_eq!((own, read, body.as_str(), other, deleted, created), (StatusCode::OK, StatusCode::OK, "kept", denied, denied, denied), "its own bucket's objects alone");
    let (retire, retired, (kept_status, kept_body), back, enabled) = lifecycle;
    let (user, key) = ("portfolio-files".to_owned(), identifier);
    let calls = (
        Steps::Buckets(vec![Action::UpdateAccessKey { user: user.clone(), key: key.clone(), status: Status::Inactive }]),
        Steps::Buckets(vec![Action::UpdateAccessKey { user, key, status: Status::Active }]),
    );
    assert_eq!((retire, back), calls, "its record's key retired, then enabled again");
    assert_eq!((retired, kept_status, kept_body.as_str(), enabled), (denied, StatusCode::OK, "kept", StatusCode::OK), "an inactive key refused, its objects kept, and enabled again");
    Ok(())
}
