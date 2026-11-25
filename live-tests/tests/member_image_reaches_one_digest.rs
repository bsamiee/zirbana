//! Trial [38] of `docs/ARCHITECTURE.md` section 09 and slice S1 of `docs/research/phase-06-plan.md`: the catalog's PostgreSQL Dockerfile,
//! built through the driver's quiet `/build` on the pin's base under the pin's `SOURCE_DATE_EPOCH`, reaches the pin's manifest and config
//! digests of its platform from nothing, twice; the engine's pull of a part's image brings it by its routes in order, from the second registry
//! where the first is stopped, and by a build where no registry answers, and refuses a build that reaches another digest, naming both; a
//! container created by `sha256:<digest>` names it (decisions 482 and 508); and Docker's older image store, where an image's id is its config
//! digest, names a pulled image by the pin's config digest and finds none by its manifest's.
//!
//! The registries are `registry:3` containers named `zirbana-trial-image-<case>-<letter>`, published on `127.0.0.1`, and the older store is
//! Docker 29.10.0, the release `crates/drivers/src/docker/docker.pin` names, run with `--storage-driver=overlay2` as
//! `zirbana-trial-image-older-docker`. The index is made by `docker buildx imagetools create`, the release's merge (`research/phase-06-plan.md`
//! gap [04.1][13]). Each case removes what a killed run left under its names before it starts, and its containers with their volumes, its
//! network, and the image it built or pulled with every name it holds before it asserts. A build the case makes writes its time, and the index
//! case the sizes it read.
#![feature(deref_patterns)]

use core::future;
use core::pin::pin;
use core::time::Duration;
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::Path;

use bollard::Docker;
use bollard::errors::Error;
use bollard::exec::{CreateExecOptions, StartExecResults};
use bollard::models::{ContainerCreateBody, HostConfig, NetworkCreateRequest, PortBinding};
use bollard::query_parameters::{BuildImageOptions, CreateContainerOptions, CreateImageOptions, LogsOptions, PushImageOptions, RemoveContainerOptions, RemoveImageOptions, TagImageOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use nonempty_collections::{IntoNonEmptyIterator as _, NonEmptyIterator as _, nev};
use rstest::rstest;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_catalog::{Built, Digests, Member, Pin, pin};
use zirbana_drivers::docker::{DriverError, built, changed, daemon, digest, reached};
use zirbana_planner::docker::{Change, Daemon, Image, Route, Store, image};

/// The repository each local registry holds the image under.
const REPOSITORY: &str = "zirbana-trial-image-postgres";

/// The layers of an OCI image manifest, which a pull downloads.
#[derive(Debug, serde::Deserialize)]
struct Manifest {
    layers: Vec<Layer>,
}

/// One layer of a manifest, by its compressed size.
#[derive(Debug, serde::Deserialize)]
struct Layer {
    size: u64,
}

/// Docker of the `docker` program's current context through the engine's transport, which writes the `moby` exporter's options of decision 482
/// into each `/build` (open row 173).
async fn docker() -> Result<Docker, Error> {
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("docker context inspect ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let host = str::from_utf8(&output.stdout)?.trim_end();
    reached(Path::new(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))
}

/// The pin of the PostgreSQL member's image, which this repository builds.
fn built_pin() -> Result<Built, Error> {
    match pin(Member::Postgres).map_err(io::Error::other)? {
        Pin::Built(built) => Ok(built),
        Pin::Published(reference) => Err(io::Error::other(format!("PostgreSQL's pin names {reference}, which this repository does not build")).into()),
    }
}

/// The image of a PostgreSQL part on this Docker, as the planner names it, with the platform and store the driver read of it.
async fn part_image(docker: &Docker) -> Result<(Daemon, Image), Error> {
    let daemon = daemon(docker).await.map_err(io::Error::other)?;
    let image = image(Member::Postgres, &daemon).map_err(io::Error::other)?;
    Ok((daemon, image))
}

/// Builds the catalog's Dockerfile for `platform`, or the daemon's own where empty, on the pin's base under `epoch` as `tag`, from nothing, and
/// returns the id the build answered, as the driver reads it, with the time the build took written out. The base is pulled for that platform
/// first, since a build with no session resolves none.
async fn build(docker: &Docker, tag: &str, platform: &str, epoch: u64) -> Result<String, Error> {
    let Built { repositories: _, base, epoch: _, platforms: _, dockerfile } = built_pin()?;
    let pull = CreateImageOptions { from_image: Some(base.to_owned()), platform: platform.to_owned(), ..CreateImageOptions::default() };
    docker.create_image(Some(pull), None, None).try_collect::<Vec<_>>().await?;
    let began = Instant::now();
    let options = BuildImageOptions {
        t: Some(tag.to_owned()),
        platform: platform.to_owned(),
        nocache: true,
        buildargs: Some(HashMap::from([("BASE".to_owned(), base.to_owned()), ("SOURCE_DATE_EPOCH".to_owned(), epoch.to_string())])),
        ..BuildImageOptions::default()
    };
    let id = built(docker, options, dockerfile.to_owned()).await.map_err(io::Error::other)?;
    let named = if platform.is_empty() { "the daemon's platform" } else { platform };
    tokio::io::stdout().write_all(format!("{tag} for {named} under {epoch}: {id} in {:.1} s\n", began.elapsed().as_secs_f64()).as_bytes()).await?;
    Ok(id)
}

/// Removes the containers named `names` with their volumes, where they exist.
async fn removed(docker: &Docker, names: &[&str]) -> Result<(), Error> {
    for name in names {
        match docker.remove_container(name, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await {
            Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Removes the image `image` with every name it holds, where it exists.
async fn unpulled(docker: &Docker, image: &str) -> Result<(), Error> {
    match docker.remove_image(image, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await {
        Ok(_) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Starts `body` as the container `name`, waits until its log holds `said`, and returns the port it publishes for `port`, where it publishes one.
async fn started(docker: &Docker, name: &str, body: ContainerCreateBody, said: &[u8], port: Option<&str>) -> Result<Option<String>, Error> {
    docker.create_container(Some(CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() }), body).await?;
    docker.start_container(name, None).await?;
    let logs = docker.logs(name, Some(LogsOptions { follow: true, stdout: true, stderr: true, ..LogsOptions::default() }));
    let mut waiting = logs.try_skip_while(|line| future::ready(Ok(!line.as_ref().windows(said.len()).any(|window| window == said))));
    time::timeout(Duration::from_secs(60), waiting.try_next())
        .await
        .map_err(io::Error::from)??
        .ok_or_else(|| io::Error::other(format!("{name} ended before its log said {}", String::from_utf8_lossy(said))))?;
    let ports = docker.inspect_container(name, None).await?.network_settings.and_then(|settings| settings.ports).unwrap_or_default();
    Ok(port.and_then(|port| ports.get(port).cloned().flatten()).unwrap_or_default().into_iter().find_map(|published| published.host_port))
}

/// Starts `registry:3` as `name` on `network`, published on `127.0.0.1`, and returns the address this computer reaches it at once a connection
/// is taken there, since Lima forwards a published port to the Mac a moment after the container listens.
async fn registry(docker: &Docker, name: &str, network: &str) -> Result<String, Error> {
    /// `registry:3` by the digest Docker Hub served on 2026-11-24.
    const REGISTRY: &str = "registry@sha256:82f6ff4a7f982960c8aa51617fea3aabc485df6e55cce80d22deb1de36f1bc3c";
    let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: None };
    let host_config = HostConfig { network_mode: Some(network.to_owned()), port_bindings: Some([("5000/tcp".to_owned(), Some(vec![binding]))].into()), ..HostConfig::default() };
    let body = ContainerCreateBody { image: Some(REGISTRY.to_owned()), host_config: Some(host_config), ..ContainerCreateBody::default() };
    let port = started(docker, name, body, b"listening on [::]:5000", Some("5000/tcp")).await?.ok_or_else(|| io::Error::other(format!("{name} published no port")))?;
    let address = format!("127.0.0.1:{port}");
    let tries = stream::repeat(()).then(async |()| {
        time::sleep(Duration::from_millis(200)).await;
        TcpStream::connect(&address).await
    });
    let refused = |tried: &io::Result<TcpStream>| future::ready(matches!(tried, Err(refusal) if matches!(refusal.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset)));
    time::timeout(Duration::from_secs(30), pin!(tries.skip_while(refused)).next()).await.map_err(io::Error::from)?.ok_or_else(|| io::Error::other(format!("{address} took no connection")))??;
    Ok(address)
}

/// Tags the image `id` as `<address>/<REPOSITORY>:<tag>` and pushes it there.
async fn pushed(docker: &Docker, id: &str, address: &str, tag: &str) -> Result<(), Error> {
    let repository = format!("{address}/{REPOSITORY}");
    docker.tag_image(id, Some(TagImageOptions { repo: Some(repository.clone()), tag: Some(tag.to_owned()) })).await?;
    docker.push_image(&repository, Some(PushImageOptions { tag: Some(tag.to_owned()), ..PushImageOptions::default() }), None).try_collect::<Vec<_>>().await.map(drop)
}

#[rstest]
#[case::arm64("linux/arm64")]
#[case::amd64("linux/amd64")]
#[tokio::test]
async fn two_builds_from_nothing_reach_the_pins_digests_of_their_platform(#[case] platform: &str) -> Result<(), Error> {
    let (docker, pinned) = (docker().await?, built_pin()?);
    let tags = ["first", "second"].map(|build| format!("{REPOSITORY}:{}-{build}", platform.replace('/', "-")));
    let [first_tag, second_tag] = &tags;
    let outcome = async {
        let first = build(&docker, first_tag, platform, pinned.epoch).await?;
        let descriptor = docker.inspect_image(first_tag).await?.descriptor.ok_or_else(|| io::Error::other("the build's image has no descriptor"))?;
        let config = descriptor.annotations.and_then(|mut annotations| annotations.remove("config.digest"));
        let second = build(&docker, second_tag, platform, pinned.epoch).await?;
        Ok::<_, Error>((first, (descriptor.media_type, config), second))
    }
    .await;
    for tag in &tags {
        unpulled(&docker, tag).await?;
    }
    let (first, (media, config), second) = outcome?;
    let Digests { manifest, config: pinned_config } = pinned.platforms.get(platform).copied().ok_or_else(|| io::Error::other(format!("the pin names no image of {platform}")))?;
    assert_eq!(first, manifest, "decision 482: a build from nothing on the pin's base under its epoch reaches its manifest digest of {platform}");
    assert_eq!(second, first, "decision 482: a second build from nothing under the same inputs reaches the first build's digest");
    assert_eq!(
        (media.as_deref(), config.as_deref()),
        (Some("application/vnd.oci.image.manifest.v1+json"), Some(pinned_config)),
        "decision 482: one OCI manifest, whose config is the pin's config digest of {platform}"
    );
    Ok(())
}

#[tokio::test]
async fn with_no_registry_answering_the_parts_image_is_built_to_its_pin_and_created_by_its_digest() -> Result<(), Error> {
    const CREATED: &str = "zirbana-trial-image-built-created";
    let docker = docker().await?;
    let (daemon, wanted) = part_image(&docker).await?;
    removed(&docker, &[CREATED]).await?;
    unpulled(&docker, &wanted.name).await?;
    let outcome = async {
        // No image of this repository is published before phase [08]'s release, so GHCR answers `denied` and Docker Hub `not found`.
        Box::pin(changed(&docker, Change::Pull(wanted.clone()))).await.map_err(|failures| io::Error::other(failures.into_nonempty_iter().reduce(|_, last| last)))?;
        let held = docker.inspect_image(&wanted.name).await?.id;
        let body = ContainerCreateBody { image: Some(wanted.name.clone()), ..ContainerCreateBody::default() };
        docker.create_container(Some(CreateContainerOptions { name: Some(CREATED.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        let created = docker.inspect_container(CREATED, None).await?;
        Ok::<_, Error>((held, (created.config.and_then(|config| config.image), created.image)))
    }
    .await;
    let swept = removed(&docker, &[CREATED]).await;
    unpulled(&docker, &wanted.name).await?;
    let (held, created) = outcome?;
    swept?;
    let host = if cfg!(target_arch = "aarch64") { "linux/arm64" } else { "linux/amd64" };
    assert_eq!(
        daemon,
        Daemon { platform: host.to_owned(), store: Store::Containerd, loopback: true },
        "Colima's Docker 29 runs this computer's platform on the containerd image store, pulling plain HTTP from loopback"
    );
    assert_eq!(held, Some(wanted.digest.clone()), "decision 482: where neither repository answers, the build of the catalog's Dockerfile holds the image at its pinned digest");
    assert_eq!(created, (Some(wanted.name.clone()), Some(wanted.name)), "decisions 214 and 482: a container created by `sha256:<digest>` names that digest as its image");
    Ok(())
}

#[tokio::test]
async fn a_build_that_reaches_another_digest_is_refused_naming_both() -> Result<(), Error> {
    let docker = docker().await?;
    let (_, wanted) = part_image(&docker).await?;
    let Some(Route::Build { dockerfile, base, platform, epoch, tag }) = wanted.routes.iter().last().cloned() else {
        return Err(io::Error::other("the part's last route is no build").into());
    };
    // The same build one second later, which `rewrite-timestamp` writes into every file and the history.
    let later = Route::Build { dockerfile, base, platform, epoch: epoch + 1, tag };
    unpulled(&docker, &wanted.name).await?;
    let refused = Box::pin(changed(&docker, Change::Pull(Image { routes: nev![later], ..wanted.clone() }))).await;
    unpulled(&docker, tag).await?;
    let failures = refused.err().ok_or_else(|| io::Error::other("a build at another epoch passed"))?.into_iter().collect::<Vec<_>>();
    let [DriverError::Unreproduced { built, pinned }] = &failures else {
        return Err(io::Error::other(format!("decision 482: {} failures in place of one naming both digests", failures.len())).into());
    };
    assert_eq!((pinned, built == pinned), (&wanted.digest, false), "decision 482: the build at another epoch reaches another digest than the pinned one");
    assert_eq!(
        failures.first().map(ToString::to_string),
        Some(format!("the build reached {built}, where the catalog's pin names {}", wanted.digest)),
        "decision 482: the refusal names the built digest and the pinned one"
    );
    Ok(())
}

#[tokio::test]
async fn one_index_in_two_registries_is_pulled_from_the_second_where_the_first_is_stopped() -> Result<(), Error> {
    const NETWORK: &str = "zirbana-trial-image-index";
    const CREATED: &str = "zirbana-trial-image-index-created";
    let (docker, tag) = (docker().await?, format!("{REPOSITORY}:index"));
    let (first, second) = ("zirbana-trial-image-index-a", "zirbana-trial-image-index-b");
    removed(&docker, &[CREATED, first, second]).await?;
    match docker.remove_network(NETWORK).await {
        Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {}
        Err(error) => return Err(error),
    }
    let (_, wanted) = part_image(&docker).await?;
    unpulled(&docker, &wanted.name).await?;
    let id = build(&docker, &tag, "", built_pin()?.epoch).await?;
    let outcome = async {
        docker.create_network(NetworkCreateRequest { name: NETWORK.to_owned(), ..NetworkCreateRequest::default() }).await?;
        let (one, two) = (registry(&docker, first, NETWORK).await?, registry(&docker, second, NETWORK).await?);
        pushed(&docker, &id, &one, "built").await?;
        let merged = Command::new("docker")
            .args(["buildx", "imagetools", "create", "--tag", &format!("{one}/{REPOSITORY}:index"), "--tag", &format!("{two}/{REPOSITORY}:index"), &format!("{one}/{REPOSITORY}@{id}")])
            .output()
            .await?;
        merged.status.success().ok_or_else(|| io::Error::other(format!("imagetools create ended with {}: {}", merged.status, String::from_utf8_lossy(&merged.stderr))))?;
        let index = async |address: &str| digest(&docker, &format!("{address}/{REPOSITORY}:index")).await.map_err(io::Error::other);
        let indexes = (index(&one).await?, index(&two).await?);
        let raw = Command::new("docker").args(["buildx", "imagetools", "inspect", "--raw", &format!("{one}/{REPOSITORY}@{id}")]).output().await?;
        let Manifest { layers } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&raw.stdout)).map_err(io::Error::other)?;
        docker.stop_container(first, None).await?;
        unpulled(&docker, &id).await?;
        // The part's image with these two registries as its routes, the stopped one first and no build after them.
        let routes = nev![Route::Registry(format!("{one}/{REPOSITORY}@{id}")), Route::Registry(format!("{two}/{REPOSITORY}@{id}"))];
        Box::pin(changed(&docker, Change::Pull(Image { routes, ..wanted.clone() }))).await.map_err(|failures| io::Error::other(failures.into_nonempty_iter().reduce(|_, last| last)))?;
        let held = docker.inspect_image(&wanted.name).await?.repo_digests.unwrap_or_default();
        let compressed = layers.iter().map(|Layer { size }| size).sum::<u64>();
        tokio::io::stdout().write_all(format!("{id}: index {} in both, layers {compressed} bytes compressed\n", indexes.0).as_bytes()).await?;
        Ok::<_, Error>((indexes, held, two))
    }
    .await;
    let swept = removed(&docker, &[CREATED, first, second]).await;
    let unnetworked = docker.remove_network(NETWORK).await;
    unpulled(&docker, &id).await?;
    let ((index_one, index_two), held, two) = outcome?;
    swept?;
    unnetworked?;
    assert_eq!(index_two, index_one, "decision 482: one index, pushed unchanged to two registries, holds one digest in both");
    assert_eq!(id, wanted.digest, "decision 482: the image pushed is the pin's");
    assert_eq!(held, [format!("{two}/{REPOSITORY}@{id}")], "decision 482: the pull passes the stopped registry and holds the image from the second at the pin's digest");
    Ok(())
}

#[tokio::test]
async fn the_older_image_store_names_a_pulled_image_by_the_pins_config_digest_and_not_its_manifest_digest() -> Result<(), Error> {
    const NETWORK: &str = "zirbana-trial-image-older";
    const STORE: &str = "zirbana-trial-image-older-docker";
    const HELD: &str = "zirbana-trial-image-older-registry";
    /// `docker:29.10.0-dind` by the digest Docker Hub served on 2026-11-24.
    const OLDER: &str = "docker@sha256:4bbc7223f81db790097c6dea42fb93e05b8fead4f0431fbe6ccaba6e8473201c";
    let (docker, tag) = (docker().await?, format!("{REPOSITORY}:older"));
    // Runs `command` in the older store's container, and returns its exit code and what it wrote.
    let ran = async |command: &[&str]| {
        let options = CreateExecOptions { cmd: Some(command.to_vec()), attach_stdout: Some(true), attach_stderr: Some(true), ..CreateExecOptions::default() };
        let exec = docker.create_exec(STORE, options).await?;
        let said = match docker.start_exec(&exec.id, None).await? {
            StartExecResults::Attached { output, input: _ } => output.map_ok(|frame| String::from_utf8_lossy(&frame.into_bytes()).into_owned()).try_collect::<String>().await?,
            StartExecResults::Detached => String::new(),
        };
        Ok::<_, Error>((docker.inspect_exec(&exec.id).await?.exit_code, said))
    };
    removed(&docker, &[STORE, HELD]).await?;
    match docker.remove_network(NETWORK).await {
        Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {}
        Err(error) => return Err(error),
    }
    docker.create_image(Some(CreateImageOptions { from_image: Some(OLDER.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    let (_, wanted) = part_image(&docker).await?;
    let graph = image(Member::Postgres, &Daemon { store: Store::Graph, ..daemon(&docker).await.map_err(io::Error::other)? }).map_err(io::Error::other)?;
    let id = build(&docker, &tag, "", built_pin()?.epoch).await?;
    let outcome = async {
        docker.create_network(NetworkCreateRequest { name: NETWORK.to_owned(), ..NetworkCreateRequest::default() }).await?;
        pushed(&docker, &id, &registry(&docker, HELD, NETWORK).await?, "older").await?;
        let host_config = HostConfig { privileged: Some(true), network_mode: Some(NETWORK.to_owned()), ..HostConfig::default() };
        let arguments = ["--storage-driver=overlay2".to_owned(), format!("--insecure-registry={HELD}:5000")];
        let body = ContainerCreateBody {
            image: Some(OLDER.to_owned()),
            cmd: Some(arguments.to_vec()),
            env: Some(vec!["DOCKER_TLS_CERTDIR=".to_owned()]),
            host_config: Some(host_config),
            ..ContainerCreateBody::default()
        };
        started(&docker, STORE, body, b"API listen on /var/run/docker.sock", None).await?;
        let reference = format!("{HELD}:5000/{REPOSITORY}@{id}");
        let store = ran(&["docker", "info", "--format", "{{.Driver}} {{json .DriverStatus}}"]).await?;
        let pull = ran(&["docker", "pull", "--quiet", &reference]).await?;
        let named = ran(&["docker", "image", "inspect", "--format", "{{.Id}}", &reference]).await?;
        let by_manifest = ran(&["docker", "create", &id]).await?;
        let by_config = ran(&["docker", "create", &graph.name]).await?;
        Ok::<_, Error>((store, pull, named, by_manifest, by_config))
    }
    .await;
    let swept = removed(&docker, &[STORE, HELD]).await;
    let unnetworked = docker.remove_network(NETWORK).await;
    unpulled(&docker, &id).await?;
    let (store, pull, named, by_manifest, by_config) = outcome?;
    swept?;
    unnetworked?;
    assert_eq!((id.as_str(), wanted.name.as_str()), (wanted.digest.as_str(), id.as_str()), "the build reaches the pin, which the containerd store names the image by");
    assert_eq!(store.0, Some(0), "Docker 29.10.0 runs its older store: {}", store.1);
    assert!(store.1.starts_with("overlay2 ") && !store.1.contains("driver-type"), "Docker 29.10.0 under `--storage-driver=overlay2` holds images in the graph driver: {}", store.1);
    assert_eq!(pull.0, Some(0), "the older store pulls the platform manifest's digest from the registry: {}", pull.1);
    assert_eq!(named, (Some(0), format!("{}\n", graph.name)), "decision 482: the older store names the image it pulled by the pin's config digest, where the containerd store names it {id}");
    assert_eq!(by_manifest, (Some(1), format!("Error response from daemon: No such image: {id}\n")), "decision 482: the older store finds no image by `sha256:<platform manifest digest>`");
    assert_eq!(by_config.0, Some(0), "decision 482: the older store creates a container by the pin's `sha256:<config digest>`: {}", by_config.1);
    Ok(())
}
