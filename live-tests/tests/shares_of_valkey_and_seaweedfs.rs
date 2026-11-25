//! Slice S8 of `docs/research/phase-06-plan.md`: the shares of a Valkey development part, a cache's and kept data's users, and of a SeaweedFS
//! development part, its buckets and their identities, each observed by its driver, planned, and carried out through the share procedure's
//! `match` over the member, hold what decisions 262, 278, 279, 281, 461, 484, 493, 544, and 545 state, and a second plan takes nothing, with
//! trials 33 and 34 of `docs/ARCHITECTURE.md` section 09 among the cases.
//!
//! Docker of this computer is the daemon of the `docker` program's current context, Colima's on a Mac. Each case's backend is
//! `zirbana-trial-front-06-s8-<case>` with its store in a temporary folder, and each removes every container, network, and volume under its
//! project's name before it starts and after it ends. Each part runs its member's image by its pin.

use core::error::Error;
use core::num::NonZero;
use core::slice;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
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
use zirbana_catalog::{Category, Machine, Member, machine, secrets};
use zirbana_drivers::docker::{Docker, DriverError, changed, daemon, observed, reached};
use zirbana_drivers::procedure::{Plan, ShareError, carried, planned};
use zirbana_executor::applied;
use zirbana_planner::docker::{HeldError, PartError, Project, network, part, project, published};
use zirbana_planner::share::{Acl, Call, Wanted};
use zirbana_store::{Asked, Holds, Instance, Part, StoreError, drawn, ported, shared, updated};
use zirbana_types::{Generated, Name, Os, Owner, Refusal};

/// What a case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Unstarted {
    #[error("apply failed: {0:?}")]
    Applied(NEVec<DriverError>),
    #[error("a wanted name is held outside the project: {0:?}")]
    Held(NEVec<HeldError>),
    #[error(transparent)]
    Part(#[from] PartError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Share(#[from] ShareError),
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

/// The socket of the daemon the `docker` program reaches.
async fn socket() -> io::Result<PathBuf> {
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).stderr(Stdio::inherit()).output().await?;
    let host = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    let host = host.trim_end();
    Ok(PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))
}

/// Removes every container, network, and volume under the project's name, each Docker no longer holds removed already.
async fn cleared(docker: &Docker, backend: &Name, volumes_too: bool) -> Result<(), Unstarted> {
    fn gone<T>(call: Result<T, bollard::errors::Error>) -> Result<(), bollard::errors::Error> {
        match call {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(error),
        }
    }
    let (held, networks, listed, volumes) = observed(docker, backend).await?;
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let named = held.iter().filter_map(|container| container.name.clone()).chain(listed.into_iter().flat_map(|listed| listed.names.into_iter().flatten()));
    for name in named {
        gone(docker.remove_container(name.trim_start_matches('/'), forced()).await)?;
    }
    if volumes_too {
        let project = network(&project(backend)).name;
        for name in networks.iter().filter_map(|bridge| bridge.name.as_deref()).filter(|name| *name == project) {
            gone(docker.remove_network(name).await)?;
        }
        for volume in volumes.iter().filter(|volume| volume.name.strip_prefix(project.as_str()).is_some_and(|rest| rest.starts_with('.'))) {
            gone(docker.remove_volume(&volume.name, None::<RemoveVolumeOptions>).await)?;
        }
    }
    Ok(())
}

/// One part of a case: its daemon, its backend and store folder, its instance, and the category and member it serves.
struct Case<'case> {
    docker: &'case Docker,
    folder: &'case Path,
    backend: Name,
    instance: Name,
    category: Category,
    member: Member,
}

impl Case<'_> {
    /// Starts the part as `up` does, its secrets and ports drawn and kept under the store's lock with each of `asks`'s secrets, and returns the
    /// record of its instance.
    async fn started(&self, asks: &[(&str, Holds)]) -> Result<Instance, Unstarted> {
        /// Changes of one step carried out at once.
        const BOUND: NonZero<usize> = NonZero::new(2).unwrap();
        /// The system Docker runs its guest on, or runs on.
        const SYSTEM: Os = cfg_select! {
            target_os = "macos" => Os::Macos,
            _ => Os::Linux,
        };
        let Self { docker, folder, backend, instance, category, member } = self;
        let (held, networks, listed, volumes) = observed(docker, backend).await?;
        let (names, publishing) = (volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&held));
        let read = secrets(*category, *member).ok_or_else(|| io::Error::other("the catalog gives this member no machine form"))?;
        let (owned, volume, (category, member)) = (instance.clone(), format!("zirbana.{backend}.local.{instance}"), (*category, *member));
        let asked = asks.iter().map(|(spelling, holds)| ((*spelling).to_owned(), *holds)).collect::<Vec<_>>();
        let record = updated(folder, backend, move |record| {
            let drawn = drawn(record, &[Part { instance: owned.clone(), volume: &volume, secrets: read }], &names, UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
            let secrets = drawn.instances.get(&owned).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other("the store drew no record of the instance"))?;
            let Machine { server, pooler } = machine(category, member, &owned, secrets).ok_or_else(|| io::Error::other("the store drew no secret the member reads"))?;
            let ports = [Some(server.port), pooler.map(|pooler| pooler.port)].into_iter().flatten().map(|port| (&owned, port.get())).collect::<Vec<_>>();
            let asking = asked.iter().map(|(spelling, holds)| Asked { spelling, holds: *holds }).collect::<Vec<_>>();
            Ok(shared(&ported(&drawn, ports, &publishing)?.0, &owned, &asking, UnwrapErr(SysRng)))
        })
        .await?;
        let kept = record.instances.get(instance).cloned().ok_or_else(|| io::Error::other("the store kept no record of the instance"))?;
        let formed = machine(category, member, instance, &kept.secrets).ok_or_else(|| io::Error::other("the store kept no secret the member reads"))?;
        let image = zirbana_planner::docker::image(member, &daemon(docker).await?)?;
        let part = part(&Project { name: &project(backend), session: &project(backend) }, instance, &image, formed, &kept.ports, &[], SYSTEM)?;
        let steps = zirbana_planner::docker::planned(&project(backend), &[], slice::from_ref(&part), &held, &networks, &listed, &volumes).map_err(Unstarted::Held)?;
        Box::pin(applied(async |change| Box::pin(changed(docker, change)).await, BOUND, steps)).await.map_err(Unstarted::Applied)?;
        Ok(kept)
    }

    /// The plan of the shares `wanted` over what the procedure observes of them and of every other share the record holds.
    async fn plan(&self, held: &Instance, wanted: &[&str]) -> Result<Plan, Unstarted> {
        let (owner, none) = (Owner::App { app: "app:portfolio".parse()?, key: "share".parse()? }, BTreeSet::new());
        let wanted = wanted.iter().map(|spelling| Wanted { owner: &owner, spelling, extensions: &none, folder: None, replicas: 1, work: &[], senders: &[] }).collect::<Vec<_>>();
        Ok(planned(self.member, held, &wanted).await?)
    }

    /// Plans the shares `wanted` and carries the plan out, returning it.
    async fn made(&self, held: &Instance, wanted: &[&str]) -> Result<Plan, Unstarted> {
        let plan = self.plan(held, wanted).await?;
        carried(held, &plan).await?;
        Ok(plan)
    }

    /// The name of the part's server container.
    fn container(&self) -> String { format!("zirbana.{}.local.{}", self.backend, self.instance) }
}

/// The loopback port the record keeps for container port `port`.
fn port_of(held: &Instance, port: u16) -> io::Result<u16> { held.ports.get(&port).copied().ok_or_else(|| io::Error::other(format!("no port kept for {port}"))) }

/// The secret `name` a share keeps in the record.
fn kept(held: &Instance, share: &str, name: &str) -> io::Result<String> {
    let text = held.shares.get(share).and_then(|kept| kept.secrets.get(name));
    text.map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other(format!("no secret {name} of {share}")))
}

/// A connection to `127.0.0.1:<port>` as `user` with `password`, tried each quarter second for 20 seconds while the port forward or the server
/// is not yet there.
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

/// The error code a command answers, or none where it succeeds.
async fn code(connection: &mut MultiplexedConnection, words: &[&str]) -> Result<Option<String>, RedisError> {
    let (name, arguments) = words.split_first().ok_or_else(|| RedisError::from(io::Error::other("no command")))?;
    match redis::cmd(name).arg(arguments).query_async::<redis::Value>(connection).await {
        Ok(_) => Ok(None),
        Err(refused) if refused.code().is_some() => Ok(refused.code().map(str::to_owned)),
        Err(failed) => Err(failed),
    }
}

/// Whether a login passes, where `redis` reads Valkey's `WRONGPASS` as a failed authentication.
async fn logged(port: u16, user: &str, password: &str) -> Result<bool, RedisError> {
    match login(port, user, password).await {
        Ok(_) => Ok(true),
        Err(refused) if refused.kind() == ErrorKind::AuthenticationFailed => Ok(false),
        Err(failed) => Err(failed),
    }
}

/// A plan of these users' steps, each set or `off`, then `ACL SAVE`.
fn users(set: &[&str], off: &[&str]) -> Plan {
    let changes = set.iter().map(|user| Acl::Set { user: (*user).to_owned() }).chain(off.iter().map(|user| Acl::Off { user: (*user).to_owned() }));
    Plan::Users(changes.chain([Acl::Save]).collect())
}

#[tokio::test]
async fn cache_users_hold_their_prefix_are_saved_retired_and_set_again() -> Result<(), Box<dyn Error>> {
    let (docker, folder) = (reached(&socket().await?)?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s8-cache-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-front-06-s8-cache")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("valkey-cache")?, category: Category::Cache, member: Member::Valkey };
    cleared(&docker, &backend, true).await?;
    let outcome = async {
        let held = case.started(&[("portfolio_cache", Holds::Login), ("shop_cache", Holds::Login)]).await?;
        let (port, password) = (port_of(&held, 6379)?, kept(&held, "portfolio_cache", "portfolio_cache")?);
        let first = case.made(&held, &["portfolio_cache", "shop_cache"]).await?;
        let second = case.plan(&held, &["portfolio_cache", "shop_cache"]).await?;
        // The share's user reaches its prefix and its channels alone, and no admin or dangerous command (decision 279).
        let mut user = login(port, "portfolio_cache", &password).await?;
        let mut reached = Vec::new();
        for words in
            [&["SET", "portfolio_cache:a", "kept"][..], &["PUBLISH", "portfolio_cache:c", "x"], &["INFO", "replication"], &["SET", "shop_cache:a", "x"], &["CONFIG", "GET", "*"], &["FLUSHALL"]]
        {
            reached.push(code(&mut user, words).await?);
        }
        // Trial 33: the probe of decision 260 fails under a wrong password and passes under the container's own `VALKEYCLI_AUTH`.
        let probe = async |wrong: Option<&str>| {
            let wrong = wrong.map(|text| format!("VALKEYCLI_AUTH={text}"));
            let mut exec = Command::new("docker");
            exec.arg("exec").args(wrong.iter().flat_map(|variable| ["-e", variable.as_str()])).args([case.container().as_str(), "valkey-cli", "-e", "ping"]);
            exec.stdout(Stdio::null()).stderr(Stdio::null()).status().await.map(|status| status.code())
        };
        let (bare, authed) = (probe(Some("not-the-default-password")).await?, probe(None).await?);
        let admin = held.secrets.get(&Generated::Password).map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other("no default password"))?;
        // Docker's restart keeps each user `ACL SAVE` wrote (decision 262).
        docker.restart_container(&case.container(), None).await?;
        let restarted = logged(port, "portfolio_cache", &password).await?;
        let after_restart = case.plan(&held, &["portfolio_cache", "shop_cache"]).await?;
        // A password added by hand reads as stale, and setting the user again leaves its record's password alone (decision 279's `reset`).
        let mut default = login(port, "default", &admin).await?;
        // A cache keeps no key across Docker's restart (decision 263), so the key a retire keeps is written after it.
        code(&mut default, &["SET", "portfolio_cache:a", "kept"]).await?;
        code(&mut default, &["ACL", "SETUSER", "portfolio_cache", ">not-the-records"]).await?;
        let stale = case.made(&held, &["portfolio_cache", "shop_cache"]).await?;
        let hand = logged(port, "portfolio_cache", "not-the-records").await?;
        // Retired: its login refused and its keys kept (decision 278), then asked again (decision 461).
        let retire = case.made(&held, &["shop_cache"]).await?;
        let retired = logged(port, "portfolio_cache", &password).await?;
        let value = redis::cmd("GET").arg("portfolio_cache:a").query_async::<Option<String>>(&mut default).await?;
        let back = case.made(&held, &["portfolio_cache", "shop_cache"]).await?;
        let returned = logged(port, "portfolio_cache", &password).await?;
        Ok::<_, Unstarted>((first, second, reached, (bare, authed), (restarted, after_restart), (stale, hand), (retire, retired, value, back, returned)))
    }
    .await;
    // Each assertion follows the sweep, so a failing one leaves nothing of the case on Docker.
    let swept = cleared(&docker, &backend, true).await;
    let (first, second, reached, probes, restart, hand, lifecycle) = outcome?;
    swept?;
    assert_eq!((first, second), (users(&["portfolio_cache", "shop_cache"], &[]), Plan::Users(Vec::new())), "decisions 262 and 461: two users made and saved, then nothing");
    let refused = Some("NOPERM".to_owned());
    assert_eq!(reached, [None, None, None, refused.clone(), refused.clone(), refused], "decision 279: its prefix, its channels, and `INFO`, and no other key, admin, or dangerous command");
    assert_eq!(probes, (Some(1), Some(0)), "trial 33: `valkey-cli -e ping` exits 1 under a wrong password and 0 under the default user's");
    assert_eq!(restart, (true, Plan::Users(Vec::new())), "decision 262: Docker's restart keeps each saved user");
    assert_eq!(hand, (users(&["portfolio_cache"], &[]), false), "decision 279: a hand-added password is stale, and `reset` drops it");
    assert_eq!(
        lifecycle,
        (users(&[], &["portfolio_cache"]), false, Some("kept".to_owned()), users(&["portfolio_cache"], &[]), true),
        "decisions 278 and 461: retired with its keys kept, and asked again logging in with its record's password"
    );
    Ok(())
}

#[tokio::test]
async fn kept_datas_user_and_keys_outlive_a_restart_and_a_recreate_of_their_own_instance() -> Result<(), Box<dyn Error>> {
    let (docker, folder) = (reached(&socket().await?)?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s8-kv-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-front-06-s8-kv")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("valkey-kv")?, category: Category::KeyValue, member: Member::Valkey };
    cleared(&docker, &backend, true).await?;
    let outcome = async {
        let held = case.started(&[("portfolio_sessions", Holds::Login)]).await?;
        let (port, password) = (port_of(&held, 6379)?, kept(&held, "portfolio_sessions", "portfolio_sessions")?);
        let first = case.made(&held, &["portfolio_sessions"]).await?;
        let mut user = login(port, "portfolio_sessions", &password).await?;
        code(&mut user, &["SET", "portfolio_sessions:lock", "held"]).await?;
        docker.restart_container(&case.container(), None).await?;
        let mut after = login(port, "portfolio_sessions", &password).await?;
        let restarted = redis::cmd("GET").arg("portfolio_sessions:lock").query_async::<Option<String>>(&mut after).await?;
        // A recreate uploads the ACL file over the saved one, so the procedure makes the user again from the record (decision 493), and the
        // volume keeps its keys.
        cleared(&docker, &backend, false).await?;
        let again = case.started(&[("portfolio_sessions", Holds::Login)]).await?;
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
    assert_eq!((first, restarted), (made.clone(), Some("held".to_owned())), "decision 484: a kept data's user and its key across its instance's restart");
    assert_eq!((lost, remade, recreated), (false, made, Some("held".to_owned())), "decision 493: a recreate loses the saved user, which the next plan makes again over kept keys");
    Ok(())
}

#[tokio::test]
async fn bucket_shares_reach_their_own_bucket_alone_are_retired_and_enabled_again() -> Result<(), Box<dyn Error>> {
    /// What one presigned request answered.
    async fn sent(client: &Client<HttpConnector, String>, method: Method, url: &str, headers: &[(&str, &str)], body: &str) -> Result<(StatusCode, String), Unstarted> {
        let request = headers.iter().fold(Request::builder().method(method.to_str()).uri(url), |request, &(name, value)| request.header(name, value));
        let answer = client.request(request.body(body.to_owned())?).await?;
        let status = answer.status();
        Ok((status, String::from_utf8_lossy(&answer.into_body().collect().await?.to_bytes()).into_owned()))
    }
    /// How long a presigned call stays valid.
    const EXPIRES: Duration = Duration::from_secs(60);
    let (docker, folder) = (reached(&socket().await?)?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s8-bucket-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-front-06-s8-bucket")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("seaweedfs")?, category: Category::ObjectStorage, member: Member::Seaweedfs };
    cleared(&docker, &backend, true).await?;
    let outcome = async {
        let held = case.started(&[("portfolio-files", Holds::Key), ("shop-files", Holds::Key)]).await?;
        let endpoint = format!("http://127.0.0.1:{}/", port_of(&held, 8333)?).parse::<url::Url>().map_err(io::Error::other)?;
        let client = Client::builder(TokioExecutor::new()).build_http::<String>();
        let bucket = |name: &str| Bucket::new(endpoint.clone(), UrlStyle::Path, name.to_owned(), "us-east-1").map_err(io::Error::other);
        let share = Credentials::new(kept(&held, "portfolio-files", "access-key-id")?, kept(&held, "portfolio-files", "secret-access-key")?);
        let put = async |name: &str, object: &str, key: &Credentials| sent(&client, Method::Put, bucket(name)?.put_object(Some(key), object).sign(EXPIRES).as_str(), &[], "kept").await;
        // Trial 34: an unsigned request is refused before any share exists.
        let unsigned = sent(&client, Method::Get, endpoint.as_str(), &[], "").await?.0;
        let first = case.made(&held, &["portfolio-files", "shop-files"]).await?;
        let second = case.plan(&held, &["portfolio-files", "shop-files"]).await?;
        // The share's key writes, reads, and lists its own bucket, and is refused another bucket, deleting its own, and IAM (decision 281).
        let own = put("portfolio-files", "a.txt", &share).await?.0;
        let read = sent(&client, Method::Get, bucket("portfolio-files")?.get_object(Some(&share), "a.txt").sign(EXPIRES).as_str(), &[], "").await?;
        let other = put("shop-files", "a.txt", &share).await?.0;
        let deleted = sent(&client, Method::Delete, bucket("portfolio-files")?.delete_bucket(&share).sign(EXPIRES).as_str(), &[], "").await?.0;
        let form = [("content-type", "application/x-www-form-urlencoded")];
        let iam = |key: &Credentials| signing::sign(&jiff::Timestamp::now(), Method::Post, endpoint.clone(), key.key(), key.secret(), None, "us-east-1", 60, [].into_iter(), form.into_iter());
        let created = sent(&client, Method::Post, iam(&share).as_str(), &form, "Action=CreateUser&Version=2010-05-08&UserName=intruder").await?.0;
        // Retired: its key refused and its objects kept (decisions 278 and 545), then asked again and enabled.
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
        [Call::CreateBucket { bucket: share.clone() }, Call::CreateUser { user: share.clone() }, Call::CreateAccessKey { user: share.clone() }, Call::PutUserPolicy { user: share.clone() }]
    });
    assert_eq!(unsigned, StatusCode::FORBIDDEN, "trial 34: an unsigned request is refused");
    assert_eq!((first, second), (Plan::Buckets(made.collect()), Plan::Buckets(Vec::new())), "decisions 281 and 545: each bucket before its identity, then nothing");
    let (own, (read, body), other, deleted, created) = reach;
    let denied = StatusCode::FORBIDDEN;
    assert_eq!((own, read, body.as_str(), other, deleted, created), (StatusCode::OK, StatusCode::OK, "kept", denied, denied, denied), "decision 281: its own bucket's objects alone");
    let (retire, retired, (kept_status, kept_body), back, enabled) = lifecycle;
    let (user, key) = ("portfolio-files".to_owned(), identifier);
    let calls = (Plan::Buckets(vec![Call::Retire { user: user.clone(), key: key.clone() }]), Plan::Buckets(vec![Call::Enable { user, key }]));
    assert_eq!((retire, back), calls, "decision 545: its record's key retired, then enabled again");
    assert_eq!(
        (retired, kept_status, kept_body.as_str(), enabled),
        (denied, StatusCode::OK, "kept", StatusCode::OK),
        "decisions 278 and 545: an inactive key refused, its objects kept, and enabled again"
    );
    Ok(())
}
