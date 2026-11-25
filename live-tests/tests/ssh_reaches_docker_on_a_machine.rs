//! Trial 06 of `docs/ARCHITECTURE.md` section 09 on a machine its owner holds and reaches over a tailnet alone, whose SSH server is Tailscale
//! SSH, since the machine's OpenSSH is masked, through the SSH driver of slice S3 of `docs/research/phase-07-plan.md`: one connection checks the
//! machine's host key, authenticates, runs a command with its exit status and both streams, writes a file through a command's standard input,
//! reaches Docker's API through `bollard`'s custom transport, and carries this computer's registry to the machine by a remote forward on port 0,
//! through which the machine's Docker pulls an image by its digest, moving each of its layers, and runs a container of it (slices S3 and S10,
//! decisions 186 and 395).
//!
//! Tailscale SSH at v1.104.7 refuses Docker's socket as a forwarded stream: it opens a `direct-streamlocal` channel only to a socket under the
//! user's home, `/tmp`, or `/run/user/<uid>` (`ssh/tailssh/fwdmonitor.go:64-90`), so the driver reaches Docker's API as the Docker CLI reaches a
//! daemon over SSH, by `docker system dial-stdio` on an exec channel of its own per request. It authenticates by its tailnet's policy alone,
//! admitting a client key it never saw as it admits no key at all (`ssh/tailssh/tailssh.go:586-626`). The two cases that show both open their
//! own `russh` connection, since the driver opens no socket channel and authenticates by key alone.
//!
//! The registry is `registry:3` on this computer's Docker as `zirbana-trial-06-registry`, published on `127.0.0.1`, holding Fedora 44's minimal
//! image for the machine's platform, pulled here from Quay and pushed there. On the machine the pull is named
//! `127.0.0.1:<port>/zirbana-trial-06/fedora-minimal@<digest>` and its container `zirbana-trial-06-run`, and the file case writes under
//! `/tmp/zirbana-trial-06-files`. Each case removes what a killed run left under those names before it starts and what it made before it
//! asserts, and removes no other object. A person runs it:
//! 1. Joins this computer to the machine's tailnet as an identity the tailnet policy's `ssh` rules accept for `root`
//! 2. Sets `ZIRBANA_TRIAL_MACHINE` to the machine's name on the tailnet, and `ZIRBANA_TRIAL_HOST_KEY` to its Ed25519 host key as
//!    `ssh-keyscan -t ed25519 <machine>` prints it after the name, or as `tailscale status --json` lists it among the peer's `sshHostKeys`
//! 3. Runs `cargo nextest run -P live -E 'test(/^ssh_reaches_docker_on_a_machine::/)'`

use core::net::SocketAddr;
use core::pin::pin;
use core::time::Duration;
use core::{assert_matches, future, iter};
use std::env::VarError;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, ListImagesOptions, LogsOptions, PushImageOptions, RemoveContainerOptions, RemoveImageOptions, TagImageOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use http_body_util::{BodyExt as _, Empty};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::header::{ACCEPT, HOST};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::client::{self, AuthResult};
use russh::keys::{Algorithm, HashAlg, PrivateKey, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelOpenFailure, Error as RusshError};
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;
use tokio::time::{self, Instant};
use zirbana_document::Ssh;
use zirbana_drivers::docker::{DriverError, daemon, dialed, reached};
use zirbana_drivers::ssh::{Machine, MachineError, Ran, connected, forwarded, ran, written};
use zirbana_types::{Host, Refusal};

use crate::support::socket;

/// The user decision 186 takes where `ssh({ host })` names none.
const USER: &str = "root";
/// The platform of the machine the case was written against, a Hostinger KVM whose `uname -m` answers `x86_64`.
const PLATFORM: &str = "linux/amd64";
const REGISTRY: &str = "zirbana-trial-06-registry";

/// What fails a case before it asserts.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Untried {
    #[error("`{name}` is unset or not Unicode")]
    Unset { name: &'static str, source: VarError },
    #[error("the machine refused `{USER}` by every method but {remaining:?}")]
    Refused { remaining: russh::MethodSet },
    #[error("`{REGISTRY}` published no port")]
    Unpublished,
    #[error(transparent)]
    Host(#[from] Refusal),
    #[error(transparent)]
    Key(#[from] russh::keys::ssh_key::Error),
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Ssh(#[from] RusshError),
    #[error(transparent)]
    Docker(#[from] Error),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Http(#[from] hyper::Error),
    #[error(transparent)]
    Json(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Elapsed(#[from] time::error::Elapsed),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The variable `name`, which the person running the case set.
#[expect(clippy::disallowed_methods, reason = "A machine reaches a trial through the variables its person set, which no argument of a test carries")]
fn variable(name: &'static str) -> Result<String, Untried> { std::env::var(name).map_err(|source| Untried::Unset { name, source }) }

/// The machine as an environment states it, reached as `root`.
fn ssh() -> Result<Ssh, Untried> { Ok(Ssh { host: Host::try_new(variable("ZIRBANA_TRIAL_MACHINE")?)?, user: None }) }

/// The machine's host key as its person stated it, with the comment a `.pub` file holds and the wire's key never does.
fn host_key() -> Result<PublicKey, Untried> {
    let mut key = PublicKey::from_openssh(&variable("ZIRBANA_TRIAL_HOST_KEY")?)?;
    key.set_comment("root@machine");
    Ok(key)
}

/// A new Ed25519 key, which no machine holds.
fn drawn() -> Result<PrivateKey, Untried> { Ok(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?) }

/// The driver's connection to the machine, by a key the store would hold, here one the machine never saw.
pub(crate) async fn machine() -> Result<Machine, Untried> { Ok(connected(&ssh()?, Arc::new(drawn()?), host_key()?).await?) }

/// Writes one measured line to the run's output.
async fn written_out(line: String) -> io::Result<()> { tokio::io::stdout().write_all(format!("{line}\n").as_bytes()).await }

/// A connection of `russh`'s own that takes any host key, for the two cases that read Tailscale SSH beside the driver.
struct Unchecked;

impl client::Handler for Unchecked {
    type Error = RusshError;

    fn check_server_key(&mut self, _server_public_key: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, Self::Error>> + Send { future::ready(Ok(true)) }
}

/// An unauthenticated connection of `russh`'s own to the machine.
async fn unchecked() -> Result<client::Handle<Unchecked>, Untried> {
    let connecting = client::connect(Arc::new(client::Config::default()), (variable("ZIRBANA_TRIAL_MACHINE")?, 22), Unchecked);
    Ok(time::timeout(Duration::from_secs(30), connecting).await??)
}

#[tokio::test]
async fn a_host_key_other_than_the_machines_is_refused_naming_both() -> Result<(), Untried> {
    let (other, machines) = (drawn()?.public_key().clone(), host_key()?);
    let refused = connected(&ssh()?, Arc::new(drawn()?), other.clone()).await.map(drop);
    let expected = (variable("ZIRBANA_TRIAL_MACHINE")?, other.fingerprint(HashAlg::Sha256), machines.fingerprint(HashAlg::Sha256));
    assert_matches!(
        &refused,
        Err(MachineError::HostKey { host, kept, presented }) if (host, &**kept, &**presented) == (&expected.0, &expected.1, &expected.2),
        "the connection ends at a host key the store does not keep, naming the kept {} and the presented {}",
        expected.1,
        expected.2
    );
    drop(machine().await?);
    Ok(())
}

#[tokio::test]
async fn tailscale_ssh_admits_a_key_it_never_saw_and_no_key_at_all() -> Result<(), Untried> {
    let started = Instant::now();
    drop(machine().await?);
    let by_key = started.elapsed();
    let none = unchecked().await?.authenticate_none(USER).await?;
    written_out(format!("a connection and a key's authentication took {by_key:?}")).await?;
    assert!(matches!(none, AuthResult::Success), "the tailnet's policy alone admits `{USER}`, so the method `none` succeeds, got {none:?}");
    Ok(())
}

#[tokio::test]
async fn a_command_answers_both_streams_and_its_exit_status() -> Result<(), Untried> {
    let machine = machine().await?;
    let started = Instant::now();
    let answered = ran(&machine, "read line; echo \"$line\"; echo err >&2; exit 7", &b"in\n"[..]).await?;
    written_out(format!("one exec channel took {:?}", started.elapsed())).await?;
    let expected = Ran { out: b"in\n".to_vec(), err: b"err\n".to_vec(), status: 7 };
    assert_eq!(answered, expected, "an exec channel carries its standard input in, and stdout, stderr, and the status out apart");
    Ok(())
}

#[tokio::test]
async fn a_file_lands_whole_at_its_mode_as_root_and_a_second_write_replaces_it() -> Result<(), Untried> {
    const FOLDER: &str = "/tmp/zirbana-trial-06-files";
    let (machine, path) = (machine().await?, format!("{FOLDER}/nested/unit.service"));
    let removed = async || ran(&machine, &format!("rm -rf {FOLDER}"), &b""[..]).await;
    removed().await?;
    let outcome = async {
        written(&machine, &path, 0o640, true, &b"[Unit]\nDescription=first\n"[..]).await?;
        written(&machine, &path, 0o640, true, &b"[Unit]\nDescription=second\n"[..]).await?;
        let read = ran(&machine, &format!("stat -c '%a %U' {path} {FOLDER}/nested; cat {path}; ls -A {FOLDER}/nested"), &b""[..]).await?;
        Ok::<_, Untried>(String::from_utf8(read.out).map_err(io::Error::other)?)
    }
    .await;
    removed().await?;
    assert_eq!(outcome?, "640 root\n755 root\n[Unit]\nDescription=second\nunit.service\n", "both root's, and the second write replaced the first, no staged file left");
    Ok(())
}

#[tokio::test]
async fn dockers_socket_is_refused_as_a_forwarded_stream_where_tmp_is_dialed() -> Result<(), Untried> {
    let mut handle = unchecked().await?;
    match handle.authenticate_none(USER).await? {
        AuthResult::Success => {}
        AuthResult::Failure { remaining_methods, partial_success: _ } => return Err(Untried::Refused { remaining: remaining_methods }),
    }
    let docker = handle.channel_open_direct_streamlocal("/var/run/docker.sock").await.map(drop);
    let tmp = handle.channel_open_direct_streamlocal("/tmp/zirbana-trial-06-absent.sock").await.map(drop);
    assert!(
        matches!(docker, Err(RusshError::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited))),
        "Tailscale SSH refuses a socket outside home, `/tmp`, and `/run/user/<uid>` as prohibited, got {docker:?}"
    );
    assert!(matches!(tmp, Err(RusshError::ChannelOpenFailure(ChannelOpenFailure::ConnectFailed))), "under `/tmp` the policy forwards, and the dial of an absent socket fails, got {tmp:?}");
    Ok(())
}

#[tokio::test]
async fn the_machines_docker_answers_the_driver_over_dial_stdio() -> Result<(), Untried> {
    let docker = dialed(&machine().await?)?;
    let started = Instant::now();
    let ping = docker.ping().await?;
    let pinged = started.elapsed();
    let reached = daemon(&docker).await?;
    written_out(format!("a ping over dial-stdio took {pinged:?}, the driver's read of the daemon found {:?}", reached.store)).await?;
    assert_eq!((ping.as_str(), reached.platform.as_str()), ("OK", PLATFORM), "Docker answers its ping and the driver reads the machine's platform");
    Ok(())
}

#[tokio::test]
async fn a_container_runs_from_an_image_its_machine_pulled_through_a_remote_forward() -> Result<(), Untried> {
    /// Fedora 44's minimal image for `PLATFORM`, one layer of 56,864,228 bytes, by the manifest digest Quay served on 2026-11-25.
    const DIGEST: &str = "sha256:72a77b551af570471cc98fa8527bb436719f70a52687cd5aebd505e9bf3137f5";
    /// `registry:3` by the digest Docker Hub served on 2026-11-24, as `member_image_reaches_one_digest` pins it.
    const REGISTRY_IMAGE: &str = "registry@sha256:82f6ff4a7f982960c8aa51617fea3aabc485df6e55cce80d22deb1de36f1bc3c";
    /// The layers of an image manifest, each by its size in bytes.
    #[derive(serde::Deserialize)]
    struct Manifest {
        layers: Vec<Layer>,
    }
    #[derive(serde::Deserialize)]
    struct Layer {
        size: u64,
    }
    const REPOSITORY: &str = "zirbana-trial-06/fedora-minimal";
    const RUN: &str = "zirbana-trial-06-run";
    /// Whether Docker holds what it answered of, its absence answered as 404.
    fn held<T>(answer: Result<T, Error>) -> Result<bool, Error> {
        match answer {
            Ok(_) => Ok(true),
            Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(false),
            Err(error) => Err(error),
        }
    }
    let source = format!("quay.io/fedora/fedora-minimal@{DIGEST}");
    let local = reached(&socket().await?)?;
    // Removes the container `RUN`, the registry, and each image whose name holds the trial's repository, on either Docker.
    let removed = async |docker: &Docker| -> Result<(), Error> {
        for container in [RUN, REGISTRY] {
            held(docker.remove_container(container, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await)?;
        }
        let images = docker.list_images(Some(ListImagesOptions { all: true, ..ListImagesOptions::default() })).await?;
        let ours = images.into_iter().filter(|image| iter::chain(&image.repo_tags, &image.repo_digests).any(|name| name.contains(&format!("/{REPOSITORY}"))));
        for image in ours {
            held(docker.remove_image(&image.id, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await)?;
        }
        Ok(())
    };
    removed(&local).await?;
    let kept = held(local.inspect_image(&source).await)?;
    let outcome = async {
        // The registry, published on `127.0.0.1`, is reached once a connection is taken there, since Lima forwards a published port to the Mac a
        // moment after the container listens.
        let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: None };
        let host_config = HostConfig { port_bindings: Some([("5000/tcp".to_owned(), Some(vec![binding]))].into()), ..HostConfig::default() };
        let served = ContainerCreateBody { image: Some(REGISTRY_IMAGE.to_owned()), host_config: Some(host_config), ..ContainerCreateBody::default() };
        local.create_container(Some(CreateContainerOptions { name: Some(REGISTRY.to_owned()), ..CreateContainerOptions::default() }), served).await?;
        local.start_container(REGISTRY, None).await?;
        let ports = local.inspect_container(REGISTRY, None).await?.network_settings.and_then(|settings| settings.ports).unwrap_or_default();
        let port = ports.get("5000/tcp").cloned().flatten().unwrap_or_default().into_iter().find_map(|published| published.host_port).ok_or(Untried::Unpublished)?;
        let address: SocketAddr = format!("127.0.0.1:{port}").parse().map_err(io::Error::other)?;
        let tries = stream::repeat(()).then(async |()| {
            time::sleep(Duration::from_millis(200)).await;
            TcpStream::connect(address).await
        });
        let refused = |tried: &io::Result<TcpStream>| future::ready(matches!(tried, Err(refusal) if matches!(refusal.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset)));
        time::timeout(Duration::from_secs(30), pin!(tries.skip_while(refused)).next()).await?.ok_or_else(|| io::Error::other(format!("{address} took no connection")))??;
        // The pull names one platform's manifest, which is the whole image, so the push names no platform.
        let pull = CreateImageOptions { from_image: Some(source.clone()), platform: PLATFORM.to_owned(), ..CreateImageOptions::default() };
        local.create_image(Some(pull), None, None).try_collect::<Vec<_>>().await?;
        let repository = format!("{address}/{REPOSITORY}");
        local.tag_image(&source, Some(TagImageOptions { repo: Some(repository.clone()), tag: Some("44".to_owned()) })).await?;
        local.push_image(&repository, Some(PushImageOptions { tag: Some("44".to_owned()), ..PushImageOptions::default() }), None).try_collect::<Vec<_>>().await?;
        // The bytes the pull moves are the layers the registry lists in its manifest.
        let (mut sender, connection) = http1::handshake::<_, Empty<Bytes>>(TokioIo::new(TcpStream::connect(address).await?)).await?;
        let reading = tokio::spawn(connection);
        let request = Request::get(format!("/v2/{REPOSITORY}/manifests/{DIGEST}"))
            .header(HOST, address.to_string())
            .header(ACCEPT, "application/vnd.oci.image.manifest.v1+json")
            .body(Empty::new())
            .map_err(io::Error::other)?;
        let answer = sender.send_request(request).await?;
        let status = answer.status();
        let manifest = answer.into_body().collect().await?.to_bytes();
        drop(sender);
        reading.await.map_err(io::Error::other)??;
        (status == StatusCode::OK).ok_or_else(|| io::Error::other(format!("the registry answered {status} for its manifest {DIGEST}")))?;
        let manifest: Manifest = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&manifest))?;
        let bytes: u64 = manifest.layers.iter().map(|layer| layer.size).sum();
        let machine = machine().await?;
        let forwarding = Instant::now();
        let bound = forwarded(&machine, 0, address).await?;
        let forward = forwarding.elapsed();
        let docker = dialed(&machine)?;
        removed(&docker).await?;
        let remote = async {
            let reference = format!("127.0.0.1:{bound}/{REPOSITORY}@{DIGEST}");
            let present = held(docker.inspect_image(&reference).await)?;
            let pulling = Instant::now();
            docker.create_image(Some(CreateImageOptions { from_image: Some(reference.clone()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
            let pulled = pulling.elapsed();
            let body = ContainerCreateBody { image: Some(reference), cmd: Some(vec!["cat".to_owned(), "/etc/fedora-release".to_owned()]), ..ContainerCreateBody::default() };
            docker.create_container(Some(CreateContainerOptions { name: Some(RUN.to_owned()), ..CreateContainerOptions::default() }), body).await?;
            docker.start_container(RUN, None).await?;
            let exit = docker.wait_container(RUN, None).try_collect::<Vec<_>>().await?.into_iter().map(|waited| waited.status_code).next_back();
            let logs = LogsOptions { stdout: true, ..LogsOptions::default() };
            let said = docker.logs(RUN, Some(logs)).map_ok(|output| output.into_bytes().to_vec()).try_concat().await?;
            Ok::<_, Untried>((present, pulled, exit, String::from_utf8(said).map_err(io::Error::other)?))
        }
        .await;
        removed(&docker).await?;
        let (present, pulled, exit, said) = remote?;
        written_out(format!("forward {forward:?} on port {bound}, a pull of {bytes} bytes {pulled:?}")).await?;
        Ok::<_, Untried>((present, exit, said))
    }
    .await;
    removed(&local).await?;
    if !kept {
        held(local.remove_image(&source, None::<RemoveImageOptions>, None).await)?;
    }
    let (present, exit, said) = outcome?;
    assert!(!present, "the machine held no image of the trial's repository before its pull, so the pull moved each layer through the forward");
    assert_eq!((exit, said.as_str()), (Some(0), "Fedora release 44 (Forty Four)\n"), "the container of the image pulled from this computer's loopback ran and exited 0");
    Ok(())
}
